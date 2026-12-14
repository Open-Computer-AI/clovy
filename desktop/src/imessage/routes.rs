//! The window's Apple Messages routes, answered by the core with Agent Hub's request rules
//! (shared with Dot), limits, status codes and texts: `/api/messages/<agent>[/attachments/<n>
//! [/open]]` for `instinct`, `fo` and `boardy`, `/api/target/<agent>`, and
//! `/api/system/full-disk-access`; and the three agents' part of `/api/status`.

use std::sync::Arc;

use http_body_util::{BodyExt, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{CONTENT_LENGTH, CONTENT_TYPE};
use hyper::{Method, Request, Response, StatusCode};
use serde_json::Value;

use super::service::{Imessage, ImessageError, AGENTS, NO_ATTACHMENTS};
use crate::core::Body;
use crate::dot::routes::{
    boxed, error_reply, full, read_body, refusal, reply, DotCore, Refusal, Reply,
};

const STATUS_LIMIT: usize = 8 << 20;
const NO_ROUTE: &str = "This inbox route does not exist.";
const HUB_DOWN: &str = "Clovy's local service is not responding.";
const FULL_DISK_ACCESS: &str = "/api/system/full-disk-access";

impl From<ImessageError> for Refusal {
    fn from(ImessageError { status, text }: ImessageError) -> Self {
        Refusal(status, text)
    }
}

/// Whether the core takes a request: the paths Agent Hub's iMessage routes were on, of the
/// methods it served (a HEAD is taken so `/api/messages/<agent>` gets its 404, not a body
/// error). Whatever is claimed and matches no route is Agent Hub's own 404, after the gate.
pub fn claims(method: &Method, path: &str) -> bool {
    if !matches!(*method, Method::GET | Method::POST | Method::HEAD) {
        return false;
    }
    if path == FULL_DISK_ACCESS {
        return true;
    }
    if let Some(rest) = path.strip_prefix("/api/target/") {
        return AGENTS.contains(&rest);
    }
    let Some(rest) = path.strip_prefix("/api/messages/") else {
        return false;
    };
    let agent = rest.split('/').next().unwrap_or("");
    AGENTS.contains(&agent) && (rest.len() == agent.len() || rest[agent.len()..].starts_with('/'))
}

/// What a claimed request asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Action {
    Messages(String),
    Send(String),
    Attachment(String, String),
    Open(String, String),
    Target(String),
    FullDiskAccess,
}

/// `[0-9]{1,12}`.
fn is_attachment(id: &str) -> bool {
    (1..=12).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

/// Agent Hub's route table. `mac` is whether Apple Messages is the transport: attachments
/// and linking exist only there (but for `fo`, which off macOS takes a contact and forgets
/// it). None is the 404 fall-through; a HEAD is never a send.
fn action(method: &Method, path: &str, mac: bool) -> Option<Action> {
    let (get, post) = (method == Method::GET, method == Method::POST);
    if path == FULL_DISK_ACCESS {
        return post.then_some(Action::FullDiskAccess);
    }
    if let Some(agent) = path.strip_prefix("/api/target/") {
        let served = AGENTS.contains(&agent) && (mac || agent == "fo");
        return (post && served).then(|| Action::Target(agent.into()));
    }
    let rest = path.strip_prefix("/api/messages/")?;
    let parts: Vec<&str> = rest.split('/').collect();
    match parts.as_slice() {
        [agent] if AGENTS.contains(agent) => {
            if get {
                Some(Action::Messages((*agent).into()))
            } else if post {
                Some(Action::Send((*agent).into()))
            } else {
                None
            }
        }
        [agent, "attachments", id] if mac && AGENTS.contains(agent) && is_attachment(id) => {
            get.then(|| Action::Attachment((*agent).into(), (*id).into()))
        }
        [agent, "attachments", id, "open"]
            if mac && AGENTS.contains(agent) && is_attachment(id) =>
        {
            post.then(|| Action::Open((*agent).into(), (*id).into()))
        }
        _ => None,
    }
}

/// A picture, with the headers Agent Hub's `respond` adds.
fn picture(kind: &'static str, image: Vec<u8>) -> Reply {
    let mut response = reply(200, &Value::Null);
    *response.body_mut() = http_body_util::Full::new(Bytes::from(image));
    response
        .headers_mut()
        .insert(CONTENT_TYPE, hyper::header::HeaderValue::from_static(kind));
    response
}

pub struct ImessageRoutes {
    imessage: Arc<Imessage>,
    dot: Arc<DotCore>,
}

impl ImessageRoutes {
    pub fn new(imessage: Arc<Imessage>, dot: Arc<DotCore>) -> Arc<Self> {
        Arc::new(Self { imessage, dot })
    }

    pub fn imessage(&self) -> &Arc<Imessage> {
        &self.imessage
    }

    pub async fn answer(&self, request: Request<Incoming>, public: u16, hub_port: u16) -> Reply {
        if let Err(refused) = self.dot.admit(&request, public, hub_port).await {
            return error_reply(refused);
        }
        match self.route(request).await {
            Ok(reply) => reply,
            Err(refused) => error_reply(refused),
        }
    }

    async fn route(&self, request: Request<Incoming>) -> Result<Reply, Refusal> {
        let path = request.uri().path().to_string();
        let Some(action) = action(request.method(), &path, self.imessage.is_mac()) else {
            return Err(refusal(404, NO_ROUTE));
        };
        let service = &self.imessage;
        let body = match action {
            Action::Messages(agent) => service.history(&agent).await?,
            Action::Send(agent) => {
                let multipart = request
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|t| t.to_str().ok())
                    .is_some_and(|t| t.to_lowercase().starts_with("multipart/form-data"));
                if multipart {
                    return Err(refusal(415, NO_ATTACHMENTS));
                }
                let body = read_body(request).await?;
                service
                    .send(&agent, body.get("text").unwrap_or(&Value::Null))
                    .await?
            }
            Action::Attachment(agent, id) => {
                let (kind, image) = service.attachment(&agent, &id).await?;
                return Ok(picture(kind, image));
            }
            Action::Open(agent, id) => {
                read_body(request).await?;
                service.open_attachment(&agent, &id).await?
            }
            Action::Target(agent) => {
                let body = read_body(request).await?;
                service
                    .link(&agent, body.get("contact").unwrap_or(&Value::Null))
                    .await?
            }
            Action::FullDiskAccess => {
                read_body(request).await?;
                service.open_full_disk_access().await?
            }
        };
        Ok(reply(200, &body))
    }

    /// Replaces the three agents' entries in Agent Hub's `/api/status` reply. Anything but a
    /// JSON 200 passes through. `force` is `?refresh=1`.
    pub async fn with_statuses(&self, response: Response<Body>, force: bool) -> Response<Body> {
        let json = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|t| t.to_str().ok())
            .is_some_and(|t| t.starts_with("application/json"));
        if response.status() != StatusCode::OK || !json {
            return response;
        }
        let (mut parts, body) = response.into_parts();
        let Ok(collected) = Limited::new(body, STATUS_LIMIT).collect().await else {
            return boxed(error_reply(refusal(502, HUB_DOWN)));
        };
        let raw = collected.to_bytes();
        let parsed: Option<Value> = serde_json::from_slice(&raw).ok();
        let Some(mut found) = parsed.filter(|v| v.get("statuses").is_some_and(Value::is_object))
        else {
            return Response::from_parts(parts, full(raw));
        };
        let ours = self.imessage.statuses(force).await;
        if let Some(statuses) = found.get_mut("statuses").and_then(Value::as_object_mut) {
            statuses.extend(ours);
        }
        parts.headers.remove(CONTENT_LENGTH);
        Response::from_parts(parts, full(Bytes::from(found.to_string())))
    }

    /// The ready agents, comma separated, for Agent Hub's bug report (may be empty).
    pub async fn ready_list(&self) -> String {
        self.imessage.ready_agents().await.join(",")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dot::accounts::{Ran, Run, System};
    use crate::imessage::service::{
        Config, Failure, Output, Programs, BAD_CONTACT, BAD_TEXT, BEEPER_DETAIL, BEEPER_LABEL,
        FULL_DISK_ACCESS as FDA_URL, SEND_SCRIPT,
    };
    use serde_json::json;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;

    const TOKEN: &str = "session-token-1234";
    const NEEDS_ACCESS: &str =
        "Allow Full Disk Access for the app that launched Clovy in System Settings, then check again.";
    const NOT_LINKED: &str = "Link the existing iMessage chat in Connections.";
    const NO_DIRECT: &str =
        "Open the existing direct chat in Messages and enter its exact phone number or email.";
    const NOT_IN_CHAT: &str = "That attachment is not in this chat.";
    const FILE_GONE: &str = "Messages no longer has that attachment on this Mac.";
    const NOT_A_PICTURE: &str = "That attachment is not a picture Clovy can show.";
    const TOO_LARGE: &str = "That attachment is too large for Clovy to preview.";
    const NOT_OPENED: &str = "macOS could not open that attachment.";
    const CONNECTOR: &str = "The connector could not complete this request. Check the conversation before retrying a send.";
    const JSON: &str = "application/json";

    // The claim and the route table.

    #[test]
    fn claims_only_the_paths_agent_hubs_imessage_routes_were_on() {
        for method in [Method::GET, Method::POST, Method::HEAD] {
            for path in [
                "/api/messages/instinct",
                "/api/messages/fo",
                "/api/messages/boardy",
                "/api/messages/fo/",
                "/api/messages/fo/attachments/12",
                "/api/messages/boardy/attachments/12/open",
                "/api/messages/fo/anything",
                "/api/target/instinct",
                "/api/target/fo",
                "/api/target/boardy",
                "/api/system/full-disk-access",
            ] {
                assert!(claims(&method, path), "{method} {path}");
            }
        }
        for method in [Method::PUT, Method::DELETE, Method::OPTIONS] {
            assert!(!claims(&method, "/api/messages/fo"));
        }
        for path in [
            "/api/messages",
            "/api/messages/",
            "/api/messages/fox",
            "/api/messages/fo-1234",
            "/api/messages/dot",
            "/api/messages/grok-1",
            "/api/messages/Fo",
            "/api/target/",
            "/api/target/dot",
            "/api/target/fo/x",
            "/api/system/microphone-access",
            "/api/system/full-disk-access/",
            "/api/status",
        ] {
            assert!(!claims(&Method::GET, path), "{path}");
        }
    }

    #[test]
    fn the_route_table_is_agent_hubs() {
        let (get, post, head) = (Method::GET, Method::POST, Method::HEAD);
        let fo = || String::from("fo");
        let id = || String::from("12");
        for mac in [true, false] {
            assert_eq!(
                action(&get, "/api/messages/fo", mac),
                Some(Action::Messages(fo()))
            );
            assert_eq!(
                action(&post, "/api/messages/boardy", mac),
                Some(Action::Send("boardy".into()))
            );
            assert_eq!(
                action(&post, FULL_DISK_ACCESS, mac),
                Some(Action::FullDiskAccess)
            );
            assert_eq!(
                action(&post, "/api/target/fo", mac),
                Some(Action::Target(fo()))
            );
            for (method, path) in [
                (&head, "/api/messages/fo"),
                (&get, FULL_DISK_ACCESS),
                (&get, "/api/target/fo"),
                (&post, "/api/messages/other"),
                (&post, "/api/messages/fo/"),
                (&post, "/api/messages/fo/foo"),
            ] {
                assert_eq!(action(method, path, mac), None, "{method} {path}");
            }
        }
        // Attachments and linking the other agents exist on macOS only.
        assert_eq!(
            action(&get, "/api/messages/fo/attachments/12", true),
            Some(Action::Attachment(fo(), id()))
        );
        assert_eq!(
            action(&post, "/api/messages/fo/attachments/12/open", true),
            Some(Action::Open(fo(), id()))
        );
        assert_eq!(
            action(&post, "/api/target/instinct", true),
            Some(Action::Target("instinct".into()))
        );
        assert_eq!(action(&get, "/api/messages/fo/attachments/12", false), None);
        assert_eq!(
            action(&post, "/api/messages/fo/attachments/12/open", false),
            None
        );
        assert_eq!(action(&post, "/api/target/instinct", false), None);
        assert_eq!(action(&post, "/api/target/boardy", false), None);
        for (method, path) in [
            (&post, "/api/messages/fo/attachments/12"),
            (&get, "/api/messages/fo/attachments/12/open"),
            (&get, "/api/messages/fo/attachments/abc"),
            (&get, "/api/messages/fo/attachments/1234567890123"),
            (&get, "/api/messages/fo/attachments/"),
            (&get, "/api/messages/fo/attachments"),
            (&get, "/api/messages/fo/attachments/12/"),
            (&head, "/api/messages/fo/attachments/12"),
        ] {
            assert_eq!(action(method, path, true), None, "{method} {path}");
        }
    }

    // A stand-in Agent Hub and the child programs.

    type Seen = Arc<Mutex<Vec<(String, Vec<(String, String)>)>>>;

    /// Gives the session cookie, a status list, and `{"from":"hub"}` for the rest; logs each
    /// request line with its headers.
    fn hub() -> (u16, Seen) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Seen = Arc::default();
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let log = log.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut first = String::new();
                    reader.read_line(&mut first).unwrap();
                    let mut headers = Vec::new();
                    let mut length = 0;
                    loop {
                        let mut line = String::new();
                        reader.read_line(&mut line).unwrap();
                        if line == "\r\n" || line.is_empty() {
                            break;
                        }
                        if let Some((name, value)) = line.trim_end().split_once(':') {
                            let (name, value) = (name.to_ascii_lowercase(), value.trim());
                            if name == "content-length" {
                                length = value.parse().unwrap_or(0);
                            }
                            headers.push((name, value.to_string()));
                        }
                    }
                    let mut body = vec![0; length];
                    let _ = reader.read_exact(&mut body);
                    let first = first.trim().to_string();
                    log.lock().unwrap().push((first.clone(), headers));
                    let extra = if first.starts_with("GET /api/session ") {
                        format!("Set-Cookie: inbox_session={TOKEN}; HttpOnly; Path=/\r\n")
                    } else {
                        String::new()
                    };
                    let body = if first.starts_with("GET /api/status") {
                        json!({"statuses": {
                            "instinct": {"label": BEEPER_LABEL, "detail": BEEPER_DETAIL, "ready": false},
                            "slack": {"label": "Connected", "detail": "", "ready": true}},
                            "beeper": "unauthorized"})
                        .to_string()
                    } else {
                        r#"{"from":"hub"}"#.to_string()
                    };
                    let mut stream = stream;
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        (port, seen)
    }

    #[derive(Clone, Debug)]
    struct Call {
        program: String,
        args: Vec<String>,
        stdin: Option<String>,
        timeout: Duration,
    }

    type Attempt = Box<dyn Fn() -> Result<Output, Failure> + Send + Sync>;

    type Handler = Box<dyn Fn(&Call) -> Result<Output, Failure> + Send + Sync>;

    /// osascript, sips and open, answering as a test says and remembering each call.
    struct Fake {
        calls: Mutex<Vec<Call>>,
        handler: Mutex<Handler>,
    }

    fn done(code: i32, stderr: &str) -> Result<Output, Failure> {
        Ok(Output {
            code: Some(code),
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        })
    }

    impl Fake {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                handler: Mutex::new(Box::new(|_| done(0, ""))),
            })
        }

        fn answer(
            &self,
            handler: impl Fn(&Call) -> Result<Output, Failure> + Send + Sync + 'static,
        ) {
            *self.handler.lock().unwrap() = Box::new(handler);
        }

        fn calls(&self) -> Vec<Call> {
            self.calls.lock().unwrap().clone()
        }

        fn programs(&self, program: &str) -> Vec<Call> {
            self.calls()
                .into_iter()
                .filter(|c| c.program == program)
                .collect()
        }
    }

    impl Programs for Fake {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            stdin: Option<&str>,
            timeout: Duration,
        ) -> Result<Output, Failure> {
            let call = Call {
                program: program.into(),
                args: args.iter().map(|a| a.to_string()).collect(),
                stdin: stdin.map(String::from),
                timeout,
            };
            self.calls.lock().unwrap().push(call.clone());
            (self.handler.lock().unwrap())(&call)
        }
    }

    /// The real `sqlite3`, counting how often it runs.
    struct Counting(AtomicUsize);

    impl Run for Counting {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            stdin: Option<&str>,
            timeout: Duration,
        ) -> std::io::Result<Ran> {
            self.0.fetch_add(1, Ordering::SeqCst);
            System.run(program, args, stdin, timeout)
        }
    }

    // A home folder with Messages' files, the core over it and a window's requests.

    struct World {
        home: PathBuf,
        database: PathBuf,
        attachments: PathBuf,
        support: PathBuf,
        fake: Arc<Fake>,
        sqlite: Arc<Counting>,
        port: u16,
        hub: Seen,
        http: reqwest::Client,
        rt: tokio::runtime::Runtime,
    }

    impl Drop for World {
        fn drop(&mut self) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                for dir in [&self.support, &self.attachments] {
                    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
                }
            }
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// Home with `Library/Messages/Attachments` and a support folder. `mac` picks the
    /// transport; `on` whether the core has the iMessage service at all.
    fn world_with(mac: bool, on: bool, ttl: Duration) -> World {
        let home = std::env::temp_dir().join(format!(
            "clovy-imessage-routes-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let messages = home.join("Library/Messages");
        let attachments = messages.join("Attachments");
        let support = home.join("Support");
        std::fs::create_dir_all(&attachments).unwrap();
        std::fs::create_dir_all(&support).unwrap();
        let home = std::fs::canonicalize(&home).unwrap();
        let (messages, attachments, support) = (
            home.join("Library/Messages"),
            home.join("Library/Messages/Attachments"),
            home.join("Support"),
        );
        let fake = Fake::new();
        let sqlite = Arc::new(Counting(AtomicUsize::new(0)));
        let mut config = Config::live(&home, support.clone(), mac);
        config.ttl = ttl;
        let service = Imessage::new(config, sqlite.clone(), fake.clone());
        let (hub_port, hub) = hub();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dot_world = crate::dot::service::testing::world(false, |_| None);
        let dot = DotCore::new(dot_world.service.clone(), Vec::new(), None);
        let routes = on.then(|| ImessageRoutes::new(service, dot.clone()));
        let slack = crate::slack::routes::idle(&dot);
        crate::core::start_with(listener, hub_port, dot, None, None, routes, slack).unwrap();
        World {
            database: messages.join("chat.db"),
            home,
            attachments,
            support,
            fake,
            sqlite,
            port,
            hub,
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            rt: runtime(),
        }
    }

    fn world(mac: bool) -> World {
        world_with(mac, true, Duration::from_secs(12))
    }

    struct Reply2 {
        status: u16,
        kind: String,
        headers: hyper::HeaderMap,
        body: Vec<u8>,
    }

    impl Reply2 {
        fn json(&self) -> Value {
            serde_json::from_slice(&self.body).unwrap_or(Value::Null)
        }

        fn error(&self) -> String {
            self.json()["error"].as_str().unwrap_or("").to_string()
        }
    }

    impl World {
        fn url(&self, path: &str) -> String {
            format!("http://127.0.0.1:{}{path}", self.port)
        }

        fn origin(&self) -> String {
            format!("http://127.0.0.1:{}", self.port)
        }

        fn send(&self, request: reqwest::RequestBuilder) -> Reply2 {
            self.rt.block_on(async {
                let response = request.send().await.unwrap();
                let status = response.status().as_u16();
                let headers = response.headers().clone();
                let kind = headers
                    .get("content-type")
                    .and_then(|k| k.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let body = response.bytes().await.unwrap().to_vec();
                Reply2 {
                    status,
                    kind,
                    headers,
                    body,
                }
            })
        }

        fn get(&self, path: &str) -> Reply2 {
            self.send(
                self.http
                    .get(self.url(path))
                    .header("cookie", format!("inbox_session={TOKEN}")),
            )
        }

        fn head(&self, path: &str) -> Reply2 {
            self.send(
                self.http
                    .head(self.url(path))
                    .header("cookie", format!("inbox_session={TOKEN}"))
                    .header("origin", self.origin()),
            )
        }

        fn post(&self, path: &str, kind: &str, body: &str) -> Reply2 {
            self.send(
                self.http
                    .post(self.url(path))
                    .header("cookie", format!("inbox_session={TOKEN}"))
                    .header("origin", self.origin())
                    .header("content-type", kind)
                    .body(body.to_string()),
            )
        }

        fn post_json(&self, path: &str, body: Value) -> Reply2 {
            self.post(path, JSON, &body.to_string())
        }

        fn say(&self, agent: &str, text: &str) -> Reply2 {
            self.post_json(&format!("/api/messages/{agent}"), json!({"text": text}))
        }

        fn link(&self, agent: &str, contact: &str) -> Reply2 {
            self.post_json(&format!("/api/target/{agent}"), json!({"contact": contact}))
        }

        fn hub_saw(&self, line: &str) -> bool {
            self.hub
                .lock()
                .unwrap()
                .iter()
                .any(|(seen, _)| seen.starts_with(line))
        }

        fn status(&self, refresh: bool) -> Value {
            let path = if refresh {
                "/api/status?refresh=1"
            } else {
                "/api/status"
            };
            self.get(path).json()
        }

        fn sqlite_runs(&self) -> usize {
            self.sqlite.0.load(Ordering::SeqCst)
        }
    }

    // Off macOS: Agent Hub's Beeper answers, word for word.

    #[test]
    fn off_macos_the_three_agents_say_connect_beeper_and_nothing_else_changes() {
        let w = world(false);
        let found = w.status(false);
        let beeper = json!({"label": "Connect Beeper",
                            "detail": "Open Connections to authorize Beeper Desktop.", "ready": false});
        for agent in ["instinct", "fo", "boardy"] {
            assert_eq!(found["statuses"][agent], beeper, "{agent}");
        }
        assert_eq!(
            found["statuses"]["slack"],
            json!({"label": "Connected", "detail": "", "ready": true})
        );
        assert_eq!(found["beeper"], "unauthorized");
        // History and sending: the Beeper connection error, after the text check.
        for agent in ["instinct", "fo", "boardy"] {
            let read = w.get(&format!("/api/messages/{agent}"));
            assert_eq!(
                (read.status, read.error()),
                (409, "Open Connections to authorize Beeper Desktop.".into())
            );
            let sent = w.say(agent, " hello ");
            assert_eq!(
                (sent.status, sent.error()),
                (409, "Open Connections to authorize Beeper Desktop.".into())
            );
        }
        let empty = w.say("fo", "  ");
        assert_eq!((empty.status, empty.error()), (400, BAD_TEXT.into()));
        // Attachments and the other agents' links do not exist; Fo's contact is taken.
        assert_eq!(w.get("/api/messages/fo/attachments/1").status, 404);
        assert_eq!(
            w.post_json("/api/messages/fo/attachments/1/open", json!({}))
                .status,
            404
        );
        for agent in ["instinct", "boardy"] {
            let linked = w.link(agent, "+15555550123");
            assert_eq!((linked.status, linked.error()), (404, NO_ROUTE.into()));
        }
        assert_eq!(w.link("fo", "(555) 555-0123").status, 400);
        let saved = w.link("fo", "+1 (555) 555-0123");
        assert_eq!((saved.status, saved.json()), (200, json!({"saved": true})));
        let access = w.post_json("/api/system/full-disk-access", json!({}));
        assert_eq!(
            (access.status, access.error()),
            (
                400,
                "Full Disk Access settings are only available on macOS.".into()
            )
        );
        let no_body = w.post("/api/system/full-disk-access", "text/plain", "");
        assert_eq!(
            (no_body.status, no_body.error()),
            (400, "Send a small JSON object.".into())
        );
        assert!(w.fake.calls().is_empty());
        assert_eq!(w.sqlite_runs(), 0);
    }

    // The request rules.

    #[test]
    fn every_route_meets_agent_hubs_host_session_and_origin_rules() {
        let w = world(false);
        let plain = |request: reqwest::RequestBuilder| w.send(request);
        for path in [
            "/api/messages/fo",
            "/api/messages/fo/attachments/1",
            "/api/target/fo",
            "/api/system/full-disk-access",
        ] {
            // No cookie, and a cookie that is not the session.
            let bare = plain(w.http.get(w.url(path)));
            assert_eq!(
                (bare.status, bare.error()),
                (403, "Open Clovy to start a local session.".into()),
                "{path}"
            );
            let wrong = plain(
                w.http
                    .get(w.url(path))
                    .header("cookie", "inbox_session=nope"),
            );
            assert_eq!(wrong.status, 403, "{path}");
            // A host that is not the loopback one.
            let host = plain(
                w.http
                    .get(w.url(path))
                    .header("host", "evil.example")
                    .header("cookie", format!("inbox_session={TOKEN}")),
            );
            assert_eq!(
                (host.status, host.error()),
                (403, "Open the inbox using its loopback URL.".into()),
                "{path}"
            );
            // A write from another origin, or with none.
            for origin in [Some("http://evil.example"), None] {
                let mut request = w
                    .http
                    .post(w.url(path))
                    .header("cookie", format!("inbox_session={TOKEN}"))
                    .header("content-type", JSON)
                    .body("{}");
                if let Some(origin) = origin {
                    request = request.header("origin", origin);
                }
                let refused = plain(request);
                assert_eq!(
                    (refused.status, refused.error()),
                    (403, "Send requests must come from Clovy.".into()),
                    "{path} {origin:?}"
                );
            }
        }
        assert!(w.fake.calls().is_empty());
    }

    #[test]
    fn a_body_is_a_small_json_object_and_a_multipart_send_is_refused() {
        let w = world(false);
        for (kind, body, text) in [
            ("text/plain", "{}", "Send a small JSON object."),
            (JSON, "", "Send a small JSON object."),
            (JSON, "{", "The JSON request is invalid."),
            (JSON, "[]", "Send a JSON object."),
        ] {
            for path in [
                "/api/messages/fo",
                "/api/target/fo",
                "/api/system/full-disk-access",
            ] {
                let bad = w.post(path, kind, body);
                assert_eq!(
                    (bad.status, bad.error()),
                    (400, text.into()),
                    "{path} {body}"
                );
            }
        }
        let big = json!({"text": "x".repeat(70_000)}).to_string();
        assert_eq!(w.post("/api/messages/fo", JSON, &big).status, 400);
        for kind in ["multipart/form-data; boundary=x", "Multipart/Form-Data"] {
            let refused = w.post("/api/messages/fo", kind, "--x--");
            assert_eq!(
                (refused.status, refused.error()),
                (
                    415,
                    "This connection does not support sending attachments.".into()
                )
            );
        }
        // A HEAD on a message route is a 404, not a send (D8).
        assert_eq!(w.head("/api/messages/fo").status, 404);
        // What is not a route is Agent Hub's own 404.
        let missing = w.get("/api/messages/fo/foo");
        assert_eq!((missing.status, missing.error()), (404, NO_ROUTE.into()));
        // Other agents' message routes still reach Agent Hub.
        assert_eq!(w.get("/api/messages/fo-1234").status, 200);
        assert!(w.hub_saw("GET /api/messages/fo-1234"));
    }

    #[test]
    fn the_core_names_ready_agents_to_the_bug_report_and_no_request_can_forge_it() {
        let forged = "instinct,fo,boardy";
        let ask = |w: &World| {
            w.send(
                w.http
                    .get(w.url("/api/report-bug/details"))
                    .header("cookie", format!("inbox_session={TOKEN}"))
                    .header("x-clovy-messages-ready", forged),
            );
            let seen = w.hub.lock().unwrap();
            let (_, headers) = seen
                .iter()
                .find(|(line, _)| line.starts_with("GET /api/report-bug/details"))
                .unwrap()
                .clone();
            headers
                .into_iter()
                .find(|(name, _)| name == "x-clovy-messages-ready")
                .map(|(_, value)| value)
        };
        // No Apple Messages service: nothing is set, and the forged header does not get through.
        assert_eq!(ask(&world_with(false, false, STATUS_TTL)), None);
        // With the service, nothing ready (off macOS): the header is there and empty.
        assert_eq!(ask(&world(false)), Some(String::new()));
    }

    const STATUS_TTL: Duration = Duration::from_secs(12);

    // On macOS, over a Messages database built the way Agent Hub's tests build one.

    const FIXTURE: &str = "
        CREATE TABLE chat (guid TEXT, style INTEGER, service_name TEXT);
        CREATE TABLE handle (id TEXT);
        CREATE TABLE chat_handle_join (chat_id INTEGER, handle_id INTEGER);
        CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
        CREATE TABLE message (guid TEXT, text TEXT, attributedBody BLOB, date INTEGER,
            is_from_me INTEGER, cache_has_attachments INTEGER, service TEXT,
            associated_message_type INTEGER, item_type INTEGER);
        CREATE TABLE attachment (filename TEXT, mime_type TEXT, transfer_name TEXT,
            total_bytes INTEGER, uti TEXT, hide_attachment INTEGER);
        CREATE TABLE message_attachment_join (message_id INTEGER, attachment_id INTEGER);
        INSERT INTO chat VALUES ('fo-chat',45,'iMessage'), ('private',45,'iMessage'),
            ('sms',45,'SMS'), ('group',43,'iMessage');
        INSERT INTO handle VALUES ('+15555550123'), ('+15555550124');
        INSERT INTO chat_handle_join VALUES (1,1), (2,2), (3,1), (4,1), (4,2);
        INSERT INTO message VALUES ('test','Recent Fo message',NULL,1000000000,1,0,'iMessage',0,0),
            ('unrelated','Unrelated message',NULL,2000000000,0,0,'iMessage',0,0);
        INSERT INTO chat_message_join VALUES (1,1), (2,2);
    ";

    impl World {
        /// A Messages database and (as `fo`) its link, ready to use.
        fn macos(&self) {
            self.sql(FIXTURE);
        }

        fn sql(&self, script: &str) {
            let mut child = std::process::Command::new("/usr/bin/sqlite3")
                .arg(&self.database)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(script.as_bytes())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        /// Links Fo through the route, as the window does.
        fn linked_fo(&self) {
            self.macos();
            assert_eq!(self.link("fo", "+15555550123").status, 200);
        }

        /// A file in Messages' attachments folder; its canonical path.
        fn put(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.attachments.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        }

        /// An attachment row joined to message `message`; its id.
        fn attach(&self, message: i64, filename: &str, mime: &str, name: &str) -> i64 {
            self.sql(&format!(
                "INSERT INTO attachment VALUES ('{filename}','{mime}','{name}',10,'public.data',0);
                 INSERT INTO message_attachment_join VALUES ({message}, last_insert_rowid());"
            ));
            let out = std::process::Command::new("/usr/bin/sqlite3")
                .arg(&self.database)
                .arg("SELECT max(ROWID) FROM attachment")
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
        }

        fn cache(&self) -> PathBuf {
            self.support.join("attachment-cache")
        }
    }

    fn png(extra: usize) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.resize(bytes.len() + extra, 7);
        bytes
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn statuses_are_checked_kept_twelve_seconds_and_cleared_by_a_link() {
        let w = world(true);
        w.macos();
        let unlinked = json!({"label": "Needs setup", "detail": NOT_LINKED, "ready": false,
                              "canLink": true});
        let found = w.status(false);
        assert_eq!(found["statuses"]["instinct"], unlinked);
        assert_eq!(found["statuses"]["fo"], unlinked);
        assert_eq!(found["statuses"]["boardy"], unlinked);
        // Agent Hub's other entries and its Beeper state stay.
        assert_eq!(found["statuses"]["slack"]["ready"], true);
        assert_eq!(found["beeper"], "unauthorized");
        // Kept: no more database runs until the cache is bypassed or cleared.
        let runs = w.sqlite_runs();
        assert!(runs >= 1);
        w.status(false);
        w.status(false);
        assert_eq!(w.sqlite_runs(), runs);
        w.status(true);
        assert_eq!(w.sqlite_runs(), runs + 1);
        // Linking clears it: Fo is connected on the very next read.
        let saved = w.link("fo", " +1 (555) 555-0123 ");
        assert_eq!((saved.status, saved.json()), (200, json!({"saved": true})));
        let found = w.status(false);
        assert_eq!(
            found["statuses"]["fo"],
            json!({"label": "Connected", "detail": "Syncing from Apple Messages on this Mac.",
                   "ready": true})
        );
        assert_eq!(found["statuses"]["instinct"], unlinked);
        // A file changed behind the core's back shows only after a check again.
        std::fs::write(w.support.join("imessage.json"), "{not json").unwrap();
        assert_eq!(w.status(false)["statuses"]["fo"]["ready"], true);
        let found = w.status(true);
        assert_eq!(
            found["statuses"]["fo"],
            json!({"label": "Needs setup", "detail": "Clovy could not read its linked Messages chats.",
                   "ready": false, "canLink": false})
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_status_cache_older_than_its_lifetime_is_checked_again() {
        let w = world_with(true, true, Duration::from_millis(1));
        w.macos();
        w.status(false);
        let runs = w.sqlite_runs();
        std::thread::sleep(Duration::from_millis(20));
        w.status(false);
        assert_eq!(w.sqlite_runs(), runs + 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_bug_report_header_lists_the_ready_agents() {
        let w = world(true);
        w.linked_fo();
        w.send(
            w.http
                .get(w.url("/api/report-bug/details"))
                .header("cookie", format!("inbox_session={TOKEN}")),
        );
        let seen = w.hub.lock().unwrap();
        let (_, headers) = seen
            .iter()
            .find(|(line, _)| line.starts_with("GET /api/report-bug/details"))
            .unwrap();
        let value = headers
            .iter()
            .find(|(name, _)| name == "x-clovy-messages-ready")
            .map(|(_, value)| value.as_str());
        assert_eq!(value, Some("fo"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn without_full_disk_access_every_agent_needs_access_and_nothing_is_sent() {
        let w = world(true);
        w.linked_fo();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&w.database, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&w.database).is_ok() {
            return; // running as root: nothing can be refused
        }
        let access = json!({"label": "Needs setup", "detail": NEEDS_ACCESS, "ready": false,
                            "canLink": false, "needsAccess": true});
        let found = w.status(true);
        for agent in ["instinct", "fo", "boardy"] {
            assert_eq!(found["statuses"][agent], access, "{agent}");
        }
        let read = w.get("/api/messages/fo");
        assert_eq!((read.status, read.error()), (409, NEEDS_ACCESS.into()));
        let sent = w.say("fo", "hello");
        assert_eq!((sent.status, sent.error()), (409, NEEDS_ACCESS.into()));
        let linked = w.link("boardy", "+15555550124");
        assert_eq!((linked.status, linked.error()), (409, NEEDS_ACCESS.into()));
        let picture = w.get("/api/messages/fo/attachments/1");
        assert_eq!(picture.status, 409);
        assert!(w.fake.calls().is_empty());
        // Allowed again: connected, with nothing else to do.
        std::fs::set_permissions(&w.database, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(w.status(true)["statuses"]["fo"]["ready"], true);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_missing_messages_history_is_not_found_for_all_three() {
        let w = world(true);
        let found = w.status(false);
        for agent in ["instinct", "fo", "boardy"] {
            assert_eq!(
                found["statuses"][agent],
                json!({"label": "Needs setup", "ready": false, "canLink": false,
                       "detail": "Messages history was not found on this Mac. Open Messages once and check again."}),
                "{agent}"
            );
        }
        let read = w.get("/api/messages/fo");
        assert_eq!(read.status, 409);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn history_comes_from_the_linked_chat_only() {
        let w = world(true);
        w.linked_fo();
        let read = w.get("/api/messages/fo");
        assert_eq!(read.status, 200);
        assert_eq!(
            read.json(),
            json!([{"id": "test", "text": "Recent Fo message", "self": true,
                    "timestamp": "2001-01-01T00:00:01+00:00"}])
        );
        assert!(read.kind.starts_with("application/json"));
        for (name, value) in [
            ("cache-control", "no-store"),
            ("referrer-policy", "no-referrer"),
            ("x-content-type-options", "nosniff"),
        ] {
            assert_eq!(read.headers[name], value);
        }
        // Another agent that is not linked.
        let unlinked = w.get("/api/messages/instinct");
        assert_eq!(
            (unlinked.status, unlinked.error()),
            (409, NOT_LINKED.into())
        );
        // The newest 100 only, oldest first.
        let rows: Vec<String> = (0..120)
            .map(|i| {
                format!(
                    "('m{i}','Text {i}',NULL,{},0,0,'iMessage',0,0)",
                    2_000_000_000 + i
                )
            })
            .collect();
        w.sql(&format!(
            "INSERT INTO message VALUES {};
             INSERT INTO chat_message_join SELECT 1, ROWID FROM message WHERE guid LIKE 'm%';",
            rows.join(",")
        ));
        let read = w.get("/api/messages/fo").json();
        let ids: Vec<&str> = read
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids.len(), 100);
        assert_eq!((ids[0], ids[99]), ("m20", "m119"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_send_runs_osascript_with_the_exact_script_argv_and_timeout() {
        let w = world(true);
        w.linked_fo();
        // Text is checked before anything runs: stripped length 1..=10,000, a string.
        for (body, ok) in [
            (json!({"text": ""}), false),
            (json!({"text": "  \n\t "}), false),
            (json!({"text": 5}), false),
            (json!({"text": null}), false),
            (json!({}), false),
            (json!({"text": "x".repeat(10_001)}), false),
            (json!({"text": format!("  {}  ", "x".repeat(10_000))}), true),
        ] {
            let sent = w.post_json("/api/messages/fo", body.clone());
            if ok {
                assert_eq!(sent.status, 200, "{body}");
            } else {
                assert_eq!(
                    (sent.status, sent.error()),
                    (400, BAD_TEXT.into()),
                    "{body}"
                );
            }
        }
        assert_eq!(w.fake.calls().len(), 1);
        w.fake.calls.lock().unwrap().clear();
        let sent = w.say("fo", "  Hello there  ");
        assert_eq!((sent.status, sent.json()), (200, json!({"queued": false})));
        let calls = w.fake.calls();
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert_eq!(call.program, "/usr/bin/osascript");
        assert_eq!(call.args, vec!["-", "Hello there", "fo-chat"]);
        assert_eq!(call.stdin.as_deref(), Some(SEND_SCRIPT));
        assert_eq!(call.timeout, Duration::from_secs(30));
        assert!(SEND_SCRIPT.starts_with("on run arguments\n"));
        assert!(SEND_SCRIPT.ends_with("end run"));
        for line in [
            "do shell script \"/usr/bin/open -g -j -b com.apple.MobileSMS\"",
            "tell application id \"com.apple.MobileSMS\" to send (item 1 of arguments) to chat id (item 2 of arguments)",
        ] {
            assert!(SEND_SCRIPT.contains(line), "{line}");
        }
        // A text with quotes and a newline travels as an argument, not inside the script.
        w.say("fo", "say \"hi\"\n'; do shell script \"x\"");
        let last = w.fake.calls().pop().unwrap();
        assert_eq!(last.args[1], "say \"hi\"\n'; do shell script \"x\"");
        assert_eq!(last.stdin.as_deref(), Some(SEND_SCRIPT));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_nul_an_unlinked_agent_and_an_ambiguous_chat_never_reach_osascript() {
        let w = world(true);
        w.linked_fo();
        let nul = w.say("fo", "a\u{0}b");
        assert_eq!(
            (nul.status, nul.error()),
            (
                409,
                "Messages cannot send text containing NUL bytes.".into()
            )
        );
        let unlinked = w.say("boardy", "hi");
        assert_eq!(
            (unlinked.status, unlinked.error()),
            (409, NOT_LINKED.into())
        );
        // A second direct chat for the same handle: the link no longer picks one chat.
        w.sql(
            "INSERT INTO chat VALUES ('fo-duplicate',45,'iMessage');
             INSERT INTO chat_handle_join VALUES (5,1);",
        );
        let ambiguous = w.say("fo", "hi");
        assert_eq!(
            (ambiguous.status, ambiguous.error()),
            (409, NO_DIRECT.into())
        );
        assert!(w.fake.calls().is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn each_agent_sends_to_its_own_direct_chat() {
        let w = world(true);
        w.macos();
        assert_eq!(w.link("fo", "+15555550123").status, 200);
        assert_eq!(w.link("boardy", "+1 555-555-0124").status, 200);
        w.say("fo", "to fo");
        w.say("boardy", "to boardy");
        let guids: Vec<(String, String)> = w
            .fake
            .calls()
            .iter()
            .map(|c| (c.args[1].clone(), c.args[2].clone()))
            .collect();
        assert_eq!(
            guids,
            vec![
                ("to fo".into(), "fo-chat".into()),
                ("to boardy".into(), "private".into())
            ]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn osascript_failures_say_what_went_wrong() {
        let w = world(true);
        w.linked_fo();
        let cases: Vec<(Attempt, &str)> = vec![
            (
                Box::new(|| Err(Failure::TimedOut)),
                "Messages did not confirm the send. Check the chat before retrying.",
            ),
            (
                Box::new(|| Err(Failure::Spawn(std::io::Error::other("no osascript")))),
                "Messages could not be reached on this Mac.",
            ),
            (
                Box::new(|| done(1, "execution error: Not authorized to send Apple events to Messages. (-1743)")),
                "Allow the launcher to control Messages in System Settings \u{2192} Privacy & Security \u{2192} Automation.",
            ),
            (
                Box::new(|| done(1, "execution error: something else (-1728)")),
                "Messages did not confirm the send. Check your Apple account and chat before retrying.",
            ),
            (
                Box::new(|| {
                    Ok(Output {
                        code: None,
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                    })
                }),
                "Messages did not confirm the send. Check your Apple account and chat before retrying.",
            ),
        ];
        for (answer, text) in cases {
            w.fake.answer(move |_| answer());
            let failed = w.say("fo", "hi");
            assert_eq!(
                (failed.status, failed.error()),
                (409, text.into()),
                "{text}"
            );
        }
        w.fake.answer(|_| done(0, ""));
        assert_eq!(w.say("fo", "hi").status, 200);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn linking_checks_the_contact_the_chat_and_the_other_agent() {
        let w = world(true);
        w.macos();
        for contact in [
            json!(5),
            json!(null),
            json!(""),
            json!("not a number"),
            json!("+0555555012"),
            json!("+1555"),
            json!("15555550123x"),
            json!("a@b"),
            json!("two words@example.com"),
        ] {
            let bad = w.post_json("/api/target/fo", json!({"contact": contact}));
            assert_eq!(
                (bad.status, bad.error()),
                (400, BAD_CONTACT.into()),
                "{contact}"
            );
        }
        assert_eq!(w.post_json("/api/target/fo", json!({})).status, 400);
        assert!(!w.support.join("imessage.json").exists());
        // A handle with no direct chat.
        let none = w.link("fo", "+15555559999");
        assert_eq!((none.status, none.error()), (409, NO_DIRECT.into()));
        // A first link, then another agent asking for the same chat.
        assert_eq!(w.link("fo", "+15555550123").status, 200);
        let taken = w.link("instinct", "+15555550123");
        assert_eq!(
            (taken.status, taken.error()),
            (
                409,
                "This iMessage chat is already linked to the other agent.".into()
            )
        );
        let saved: Value =
            serde_json::from_slice(&std::fs::read(w.support.join("imessage.json")).unwrap())
                .unwrap();
        assert_eq!(
            saved,
            json!({"fo": {"contact": "+15555550123", "guid": "fo-chat"}})
        );
        // An email handle is matched case-insensitively and kept lower case.
        w.sql(
            "INSERT INTO handle VALUES ('boardy@example.com');
             INSERT INTO chat VALUES ('boardy-chat',45,'iMessage');
             INSERT INTO chat_handle_join VALUES (5,3);",
        );
        assert_eq!(w.link("boardy", "  Boardy@Example.COM ").status, 200);
        let saved: Value =
            serde_json::from_slice(&std::fs::read(w.support.join("imessage.json")).unwrap())
                .unwrap();
        assert_eq!(saved["boardy"]["contact"], "boardy@example.com");
        // Linking again to its own chat is allowed.
        assert_eq!(w.link("fo", "+15555550123").status, 200);
    }

    #[cfg(all(target_os = "macos", unix))]
    #[test]
    fn a_links_file_the_disk_refuses_is_the_connector_error() {
        use std::os::unix::fs::PermissionsExt;
        let w = world(true);
        w.macos();
        std::fs::set_permissions(&w.support, std::fs::Permissions::from_mode(0o500)).unwrap();
        if std::fs::File::create(w.support.join("probe")).is_ok() {
            return; // running as root
        }
        let failed = w.link("fo", "+15555550123");
        assert_eq!((failed.status, failed.error()), (502, CONNECTOR.into()));
        std::fs::set_permissions(&w.support, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!w.support.join("imessage.json").exists());
        assert_eq!(w.link("fo", "+15555550123").status, 200);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_full_disk_access_button_opens_that_pane_and_ignores_a_failure() {
        let w = world(true);
        let opened = w.post_json("/api/system/full-disk-access", json!({}));
        assert_eq!((opened.status, opened.json()), (200, json!({"ok": true})));
        let calls = w.fake.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].program, "/usr/bin/open");
        assert_eq!(
            calls[0].args,
            vec!["x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles"]
        );
        assert_eq!(calls[0].args[0], FDA_URL);
        assert_eq!(calls[0].timeout, Duration::from_secs(10));
        w.fake.answer(|_| Err(Failure::TimedOut));
        assert_eq!(
            w.post_json("/api/system/full-disk-access", json!({}))
                .json(),
            json!({"ok": true})
        );
        // Only a POST.
        assert_eq!(w.get("/api/system/full-disk-access").status, 404);
    }

    // Pictures and files.

    /// A fake `sips` that writes `bytes` where `--out` says.
    fn sips_writes(fake: &Fake, bytes: Vec<u8>) {
        fake.answer(move |call| {
            if call.program == "/usr/bin/sips" {
                let out = call.args.iter().position(|a| a == "--out").unwrap();
                std::fs::write(&call.args[out + 1], &bytes).unwrap();
            }
            done(0, "")
        });
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn web_pictures_are_served_as_they_are() {
        let w = world(true);
        w.linked_fo();
        let files: [(&str, Vec<u8>, &str); 4] = [
            ("a.png", png(20), "image/png"),
            ("b.jpg", b"\xff\xd8\xff\xe0 jpeg".to_vec(), "image/jpeg"),
            ("c.gif", b"GIF89a and more".to_vec(), "image/gif"),
            (
                "d.webp",
                b"RIFF\x01\x02\x03\x04WEBPVP8 ".to_vec(),
                "image/webp",
            ),
        ];
        for (name, bytes, kind) in files {
            let path = w.put(name, &bytes);
            let id = w.attach(1, path.to_str().unwrap(), kind, name);
            let got = w.get(&format!("/api/messages/fo/attachments/{id}"));
            assert_eq!(got.status, 200, "{name}");
            assert_eq!(got.kind, kind, "{name}");
            assert_eq!(got.body, bytes, "{name}");
            for (header, value) in [
                ("cache-control", "no-store"),
                ("referrer-policy", "no-referrer"),
                ("x-content-type-options", "nosniff"),
            ] {
                assert_eq!(got.headers[header], value);
            }
        }
        // Exactly 4 MiB is still served as it is.
        let path = w.put("exact.png", &png(4 * 1024 * 1024 - 8));
        let id = w.attach(1, path.to_str().unwrap(), "image/png", "exact.png");
        let got = w.get(&format!("/api/messages/fo/attachments/{id}"));
        assert_eq!((got.status, got.body.len()), (200, 4 * 1024 * 1024));
        assert!(w.fake.calls().is_empty());
        // A leading `~` is the home folder, and the file is found.
        let path = w.put("home.png", &png(3));
        assert!(path.starts_with(&w.home));
        let id = w.attach(
            1,
            "~/Library/Messages/Attachments/home.png",
            "image/png",
            "h.png",
        );
        assert_eq!(
            w.get(&format!("/api/messages/fo/attachments/{id}")).status,
            200
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn other_pictures_and_large_ones_become_a_cached_jpeg() {
        let w = world(true);
        w.linked_fo();
        sips_writes(&w.fake, b"\xff\xd8\xff converted".to_vec());
        let heic = w.put("photo.heic", b"\x00\x00\x00\x18ftypheic not web");
        let id = w.attach(1, heic.to_str().unwrap(), "image/heic", "photo.heic");
        let got = w.get(&format!("/api/messages/fo/attachments/{id}"));
        assert_eq!((got.status, got.kind.as_str()), (200, "image/jpeg"));
        assert_eq!(got.body, b"\xff\xd8\xff converted");
        let calls = w.fake.programs("/usr/bin/sips");
        assert_eq!(calls.len(), 1);
        let args = &calls[0].args;
        assert_eq!(
            args[..6],
            ["-s", "format", "jpeg", "-Z", "1600", heic.to_str().unwrap()]
        );
        assert_eq!(args[6], "--out");
        assert_eq!(calls[0].timeout, Duration::from_secs(20));
        // The temporary file is in the cache folder, hidden, and was renamed away.
        let temporary = Path::new(&args[7]);
        assert_eq!(temporary.parent().unwrap(), w.cache());
        assert!(temporary
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(&format!(".{id}-")));
        assert!(!temporary.exists());
        let kept: Vec<String> = std::fs::read_dir(w.cache())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(kept.len(), 1, "{kept:?}");
        let meta = std::fs::metadata(&heic).unwrap();
        let seconds = meta
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert_eq!(kept[0], format!("{id}-{seconds}-{}.jpg", meta.len()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&w.cache()), 0o700);
            assert_eq!(mode(&w.cache().join(&kept[0])), 0o600);
        }
        // Asked again, it comes from the cache.
        let again = w.get(&format!("/api/messages/fo/attachments/{id}"));
        assert_eq!(again.body, got.body);
        assert_eq!(w.fake.programs("/usr/bin/sips").len(), 1);
        // A PNG over 4 MiB is converted too.
        let big = w.put("big.png", &png(4 * 1024 * 1024 - 7));
        let id = w.attach(1, big.to_str().unwrap(), "image/png", "big.png");
        let got = w.get(&format!("/api/messages/fo/attachments/{id}"));
        assert_eq!((got.status, got.kind.as_str()), (200, "image/jpeg"));
        assert_eq!(w.fake.programs("/usr/bin/sips").len(), 2);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_picture_sips_cannot_make_or_makes_too_large_is_refused_and_leaves_nothing() {
        let w = world(true);
        w.linked_fo();
        let file = w.put("scan.tiff", b"II*\x00 not web");
        let id = w.attach(1, file.to_str().unwrap(), "image/tiff", "scan.tiff");
        let url = format!("/api/messages/fo/attachments/{id}");
        let leftovers = || std::fs::read_dir(w.cache()).map(|d| d.count()).unwrap_or(0);
        for failure in [
            || done(1, "Error: not an image"),
            || Err(Failure::TimedOut),
            || Err(Failure::Spawn(std::io::Error::other("no sips"))),
        ] {
            w.fake.answer(move |_| failure());
            let got = w.get(&url);
            assert_eq!((got.status, got.error()), (409, NOT_A_PICTURE.into()));
            assert_eq!(leftovers(), 0);
        }
        // sips "succeeds" but its output file cannot be renamed into place: it is a failure.
        w.fake.answer(|call| {
            let out = call.args.iter().position(|a| a == "--out").unwrap();
            std::fs::remove_file(&call.args[out + 1]).unwrap();
            done(0, "")
        });
        assert_eq!(w.get(&url).status, 409);
        assert_eq!(leftovers(), 0);
        // More than 10 MiB out is too large (and is the answer each time it is asked).
        sips_writes(&w.fake, vec![1; 10 * 1024 * 1024 + 1]);
        for _ in 0..2 {
            let got = w.get(&url);
            assert_eq!((got.status, got.error()), (409, TOO_LARGE.into()));
        }
        // Exactly 10 MiB is fine.
        let file = w.put("scan2.tiff", b"II*\x00 other");
        let id = w.attach(1, file.to_str().unwrap(), "image/tiff", "scan2.tiff");
        sips_writes(&w.fake, vec![1; 10 * 1024 * 1024]);
        assert_eq!(
            w.get(&format!("/api/messages/fo/attachments/{id}"))
                .body
                .len(),
            10 * 1024 * 1024
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_preview_cache_keeps_the_newest_128_files_and_never_touches_dot_files() {
        let w = world(true);
        w.linked_fo();
        std::fs::create_dir_all(w.cache()).unwrap();
        for i in 0..130u64 {
            let path = w.cache().join(format!("old-{i}.jpg"));
            let file = std::fs::File::create(&path).unwrap();
            file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000_000 + i))
                .unwrap();
        }
        std::fs::write(w.cache().join(".in-progress.jpg"), b"x").unwrap();
        sips_writes(&w.fake, b"\xff\xd8\xff new".to_vec());
        let file = w.put("new.heic", b"heic bytes");
        let id = w.attach(1, file.to_str().unwrap(), "image/heic", "new.heic");
        assert_eq!(
            w.get(&format!("/api/messages/fo/attachments/{id}")).status,
            200
        );
        let mut names: Vec<String> = std::fs::read_dir(w.cache())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert!(names.contains(&".in-progress.jpg".to_string()));
        let visible: Vec<&String> = names.iter().filter(|n| !n.starts_with('.')).collect();
        assert_eq!(visible.len(), 128, "{visible:?}");
        // The two oldest went, the newest (the one just made) stayed.
        assert!(!names.contains(&"old-0.jpg".to_string()));
        assert!(!names.contains(&"old-2.jpg".to_string()));
        assert!(names.contains(&"old-3.jpg".to_string()));
        assert!(names.iter().any(|n| n.starts_with(&format!("{id}-"))));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_attachment_must_be_this_chats_and_inside_messages_attachments() {
        let w = world(true);
        w.linked_fo();
        let outside = w.home.join("outside.png");
        std::fs::write(&outside, png(10)).unwrap();
        std::fs::create_dir(w.attachments.join("folder.png")).unwrap();
        std::os::unix::fs::symlink(&outside, w.attachments.join("link.png")).unwrap();
        let inside = w.put("fine.png", &png(10));
        let q = |name: &str| format!("{}/{name}", w.attachments.display());
        let rows = [
            ("outside", outside.display().to_string()),
            ("dotdot", q("../../../outside.png")),
            ("symlink", q("link.png")),
            ("directory", q("folder.png")),
            ("missing", q("nothing.png")),
            ("the folder itself", w.attachments.display().to_string()),
            ("relative", "outside.png".to_string()),
        ];
        let mut ids = Vec::new();
        for (_, filename) in &rows {
            ids.push(w.attach(1, filename, "image/png", "x.png"));
        }
        for ((what, _), id) in rows.iter().zip(&ids) {
            for (method, path) in [
                ("GET", format!("/api/messages/fo/attachments/{id}")),
                ("POST", format!("/api/messages/fo/attachments/{id}/open")),
            ] {
                let got = if method == "GET" {
                    w.get(&path)
                } else {
                    w.post_json(&path, json!({}))
                };
                assert_eq!(
                    (got.status, got.error()),
                    (409, FILE_GONE.into()),
                    "{what} {method}"
                );
            }
        }
        // An attachment of another chat, one that does not exist, and a row without a file.
        let foreign = w.attach(2, &inside.display().to_string(), "image/png", "x.png");
        let empty = w.attach(1, "", "image/png", "empty.png");
        for id in [foreign, empty, 999] {
            let got = w.get(&format!("/api/messages/fo/attachments/{id}"));
            assert_eq!((got.status, got.error()), (409, NOT_IN_CHAT.into()), "{id}");
        }
        // Another agent's link cannot reach it either.
        let other = w.get(&format!("/api/messages/instinct/attachments/{foreign}"));
        assert_eq!((other.status, other.error()), (409, NOT_LINKED.into()));
        // Ids that are not 1 to 12 digits are not a route at all.
        for id in ["abc", "1234567890123", "-1", "1.0", ""] {
            let got = w.get(&format!("/api/messages/fo/attachments/{id}"));
            assert_eq!((got.status, got.error()), (404, NO_ROUTE.into()), "{id}");
        }
        assert!(w.fake.calls().is_empty());
        // The one good file still works.
        let ok = w.attach(1, &inside.display().to_string(), "image/png", "fine.png");
        assert_eq!(
            w.get(&format!("/api/messages/fo/attachments/{ok}")).status,
            200
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_file_opens_in_its_app_only_when_its_kind_is_listed_else_it_is_shown_in_finder() {
        let w = world(true);
        w.linked_fo();
        let cases = [
            ("deck.pdf", true),
            ("SLIDES.PDF", true),
            ("photo.HEIC", true),
            ("run.sh", false),
            ("tool.app", false),
            ("archive.tar.gz", false),
            ("noextension", false),
            (".pdf", false),
            ("trailing.", false),
        ];
        for (name, openable) in cases {
            let path = w.put(name, b"data");
            let id = w.attach(1, path.to_str().unwrap(), "application/octet-stream", name);
            let opened = w.post_json(
                &format!("/api/messages/fo/attachments/{id}/open"),
                json!({}),
            );
            assert_eq!(
                (opened.status, opened.json()),
                (200, json!({"opened": openable})),
                "{name}"
            );
            let call = w.fake.calls().pop().unwrap();
            assert_eq!(call.program, "/usr/bin/open");
            let expected: Vec<String> = if openable {
                vec![path.to_str().unwrap().into()]
            } else {
                vec!["-R".into(), path.to_str().unwrap().into()]
            };
            assert_eq!(call.args, expected, "{name}");
            assert_eq!(call.timeout, Duration::from_secs(10));
        }
        // A failure, a timeout and a missing program are the same refusal.
        let path = w.put("again.pdf", b"data");
        let id = w.attach(1, path.to_str().unwrap(), "application/pdf", "again.pdf");
        let url = format!("/api/messages/fo/attachments/{id}/open");
        for failure in [
            || done(1, ""),
            || Err(Failure::TimedOut),
            || Err(Failure::Spawn(std::io::Error::other("no open"))),
        ] {
            w.fake.answer(move |_| failure());
            let failed = w.post_json(&url, json!({}));
            assert_eq!((failed.status, failed.error()), (409, NOT_OPENED.into()));
        }
        // The body is required, the method must be POST, and a plain attachment URL is a GET.
        assert_eq!(w.post(&url, "text/plain", "x").status, 400);
        assert_eq!(w.get(&url).status, 404);
        let plain = format!("/api/messages/fo/attachments/{id}");
        assert_eq!(w.post_json(&plain, json!({})).status, 404);
    }
}
