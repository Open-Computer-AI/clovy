//! What Agent Hub still answered, in its order: methods other than `GET`, `HEAD` and
//! `POST` (501); the loopback Host (403); `/api/session` with the session cookie; the
//! window's own files; then the session cookie and, for a write, the `Origin` (Dot's
//! `admit`); then the bug report, its preview, the Microphone settings opener and the idle
//! `/api/events`; then the 404. `/api/status` keeps its base here and its merges in the core.

use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use http_body_util::{channel::Channel, BodyExt};
use hyper::body::{Bytes, Incoming};
use hyper::header::HeaderValue;
use hyper::{Method, Request, Response};
use serde_json::{json, Value};

use super::files::{self, Dist, CONNECTOR};
use super::report::{self, Counts, System};
use crate::dot::accounts::Run;
use crate::dot::routes::{
    boxed, error_reply, query_value, read_body, refusal, reply, DotCore, Refusal, Reply,
};

type Body = crate::core::Body;

const NO_ROUTE: &str = "This inbox route does not exist.";
const DESCRIBE: &str = "Describe what happened.";
const PICK_AGENT: &str = "Pick an agent from the list.";
const ONLY_MACOS: &str = "Microphone privacy settings are only available on macOS.";
pub const MICROPHONE_ACCESS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone";
/// The most of a report's text that goes into the link, in characters.
const TEXT_LIMIT: usize = 20_000;
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// How often `/api/events` says it is still there.
const KEEPALIVE: Duration = Duration::from_secs(15);

/// Agent Hub's remaining routes, served by the core.
pub struct Base {
    dot: Arc<DotCore>,
    dist: Option<Arc<Dist>>,
    run: Arc<dyn Run>,
    /// The log a report reads its errors from.
    log: Option<PathBuf>,
    /// `$HOME`, which a report's log lines do not show.
    home: Option<String>,
    mac: bool,
    system: OnceLock<System>,
}

impl Base {
    pub fn new(
        dot: Arc<DotCore>,
        dist: Option<PathBuf>,
        run: Arc<dyn Run>,
        log: Option<PathBuf>,
        home: Option<String>,
        mac: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            dot,
            dist: dist.and_then(|dist| Dist::new(&dist)).map(Arc::new),
            run,
            log,
            home,
            mac,
            system: OnceLock::new(),
        })
    }

    /// The app's: `dist/` when packaged, the real programs, `clovy.log` and `$HOME`.
    pub fn live(dot: Arc<DotCore>, dist: Option<PathBuf>) -> Arc<Self> {
        let home = std::env::var("HOME").ok().filter(|home| !home.is_empty());
        Self::new(
            dot,
            dist,
            Arc::new(crate::dot::accounts::System),
            super::log::path(),
            home,
            cfg!(target_os = "macos"),
        )
    }

    /// Answers a request no other route owner claimed. `counts` says what is ready, for a
    /// report, and is asked only once the request passed the gate.
    pub async fn answer<F, Fut>(
        &self,
        request: Request<Incoming>,
        public: u16,
        counts: F,
    ) -> Response<Body>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Counts>,
    {
        let method = request.method().clone();
        if !matches!(method, Method::GET | Method::HEAD | Method::POST) {
            return boxed(error_reply(refusal(501, NO_ROUTE)));
        }
        if let Err(refused) = crate::dot::routes::loopback_host(&request, public) {
            return boxed(error_reply(refused));
        }
        let read = method != Method::POST;
        let path = request.uri().path().to_string();
        if read && path == "/api/session" {
            return boxed(self.session());
        }
        if let Some(dist) = self.dist.as_ref().filter(|_| read && files::applies(&path)) {
            if let Some(found) = self.file(dist, &path, public).await {
                return boxed(found);
            }
        }
        if let Err(refused) = self.dot.admit(&request, public).await {
            return boxed(error_reply(refused));
        }
        let reply = match (method, path.as_str()) {
            (Method::GET, "/api/report-bug/details") => {
                let query = request.uri().query().map(String::from);
                let version = query_value(query.as_deref(), "version");
                let commit = query_value(query.as_deref(), "commit");
                let counts = counts().await;
                let found = self.details(counts, version, commit).await;
                reply(200, &found.to_json())
            }
            (Method::POST, "/api/report-bug") => self.report(request, counts).await,
            (Method::POST, "/api/system/microphone-access") => self.microphone(request).await,
            (Method::GET, "/api/events") => return events(request.uri().query()),
            _ => error_reply(refusal(404, NO_ROUTE)),
        };
        boxed(reply)
    }

    /// `GET|HEAD /api/session`: `{"service":"agent-hub"}` (the window checks it) and the
    /// session cookie.
    fn session(&self) -> Reply {
        let mut response = reply(200, &Value::Null);
        *response.body_mut() =
            http_body_util::Full::new(Bytes::from_static(br#"{"service":"agent-hub"}"#));
        if let Some(cookie) = files::session_cookie(self.dot.session()) {
            response.headers_mut().insert("set-cookie", cookie);
        }
        response
    }

    async fn file(&self, dist: &Arc<Dist>, path: &str, public: u16) -> Option<Reply> {
        let (dist, path) = (dist.clone(), path.to_string());
        let session = self.dot.session().to_string();
        // Files are read whole (at most 20 MiB), off the request threads.
        tokio::task::spawn_blocking(move || dist.answer(&path, public, &session))
            .await
            .ok()
            .flatten()
    }

    /// The machine's name, asked once.
    async fn system(&self) -> System {
        if let Some(system) = self.system.get() {
            return system.clone();
        }
        let (run, mac) = (self.run.clone(), self.mac);
        let found = tokio::task::spawn_blocking(move || report::system(&*run, mac))
            .await
            .unwrap_or_else(|_| System {
                os: String::new(),
                arch: report::arch(mac),
            });
        self.system.get_or_init(|| found).clone()
    }

    async fn details(&self, counts: Counts, version: String, commit: String) -> report::Details {
        let system = self.system().await;
        let (log, home) = (self.log.clone(), self.home.clone());
        tokio::task::spawn_blocking(move || {
            report::details(
                &counts,
                log.as_deref(),
                home.as_deref(),
                &version,
                &commit,
                &system,
            )
        })
        .await
        .unwrap_or_else(|_| report::Details {
            version: "unknown".into(),
            commit: "unknown".into(),
            os: String::new(),
            arch: String::new(),
            agents: Vec::new(),
            errors: Vec::new(),
        })
    }

    /// `POST /api/report-bug {text, agent, details, version, commit}`: opens the new-issue
    /// link in the browser. A `url` or `repo` in the request is ignored: the repository is
    /// fixed.
    async fn report<F, Fut>(&self, request: Request<Incoming>, counts: F) -> Reply
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Counts>,
    {
        let body = match read_body(request).await {
            Ok(body) => body,
            Err(refused) => return error_reply(refused),
        };
        let text = match body.get("text") {
            Some(Value::String(text)) if !report::py_strip(text).is_empty() => text.clone(),
            _ => return error_reply(refusal(400, DESCRIBE)),
        };
        let agent = match body.get("agent") {
            None => "",
            Some(Value::String(agent)) if report::AGENTS.contains(&agent.as_str()) => agent,
            Some(_) => return error_reply(refusal(400, PICK_AGENT)),
        }
        .to_string();
        let info = if body.get("details") == Some(&Value::Bool(true)) {
            // Anything but a string is `unknown` (D11).
            let id = |key: &str| {
                body.get(key)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            };
            let counts = counts().await;
            Some(self.details(counts, id("version"), id("commit")).await)
        } else {
            None
        };
        let text: String = text.chars().take(TEXT_LIMIT).collect();
        let url = report::issue_url(&text, &agent, info.as_ref());
        match self.open(url).await {
            Ok(()) => reply(200, &json!({"opened": true})),
            Err(refused) => error_reply(refused),
        }
    }

    /// `POST /api/system/microphone-access {}`: opens that pane of System Settings.
    async fn microphone(&self, request: Request<Incoming>) -> Reply {
        if let Err(refused) = read_body(request).await {
            return error_reply(refused);
        }
        if !self.mac {
            return error_reply(refusal(400, ONLY_MACOS));
        }
        match self.open(MICROPHONE_ACCESS.into()).await {
            Ok(()) => reply(200, &json!({"ok": true})),
            Err(refused) => error_reply(refused),
        }
    }

    /// Opens `url` with `/usr/bin/open` on macOS, else `xdg-open`. Its exit status is
    /// ignored, and so is outlasting the 10 s wait: `xdg-open` stays until a browser it
    /// had to start closes, the page already open. When it cannot start the reply is
    /// Agent Hub's 502.
    async fn open(&self, url: String) -> Result<(), Refusal> {
        let (run, mac) = (self.run.clone(), self.mac);
        let opener = if mac { "/usr/bin/open" } else { "xdg-open" };
        let ran = tokio::task::spawn_blocking(move || {
            run.run(opener, &[url.as_str()], None, OPEN_TIMEOUT)
        })
        .await;
        match ran {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::TimedOut => Ok(()),
            _ => Err(refusal(502, CONNECTOR)),
        }
    }
}

/// `/api/status`'s base, which the core's route owners add their entries to. `beeper`
/// stays: the window reads it.
pub fn status_base() -> Response<Body> {
    boxed(reply(
        200,
        &json!({"statuses": {}, "beeper": "unauthorized"}),
    ))
}

/// Python's `max(0, int(after))`, 0 for anything that is not a whole number.
fn after(query: Option<&str>) -> u64 {
    let raw = query_value(query, "after");
    let raw = report::py_strip(&raw);
    if raw.starts_with('-') {
        return 0;
    }
    let unsigned = raw.strip_prefix('+').unwrap_or(raw);
    // Digits, with single underscores between them.
    let shaped = unsigned.bytes().all(|b| b.is_ascii_digit() || b == b'_')
        && !unsigned.starts_with('_')
        && !unsigned.ends_with('_')
        && !unsigned.contains("__");
    let digits: String = unsigned.chars().filter(|&c| c != '_').collect();
    if !shaped || digits.is_empty() {
        return 0;
    }
    digits.parse().unwrap_or(u64::MAX)
}

/// `GET /api/events`: Agent Hub's event stream, which nothing publishes on: `connected`,
/// then a keepalive every 15 s until the window goes. The core's own events are on
/// `/api/core/events`.
fn events(query: Option<&str>) -> Response<Body> {
    let seq = after(query);
    let (mut sender, body) = Channel::<Bytes>::new(2);
    tokio::spawn(async move {
        let connected = format!("event: connected\ndata: {{\"seq\": {seq}}}\n\n");
        if sender.send_data(Bytes::from(connected)).await.is_err() {
            return;
        }
        loop {
            tokio::time::sleep(KEEPALIVE).await;
            let keepalive = Bytes::from_static(b": keepalive\n\n");
            if sender.send_data(keepalive).await.is_err() {
                return;
            }
        }
    });
    let mut response = Response::new(body.map_err(|never| match never {}).boxed());
    let headers = response.headers_mut();
    for (name, value) in [
        ("content-type", "text/event-stream; charset=utf-8"),
        ("cache-control", "no-cache, no-store"),
        ("connection", "keep-alive"),
        ("x-accel-buffering", "no"),
        ("x-content-type-options", "nosniff"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

/// The base routes with no `dist/`, a machine that runs nothing, and no log, for tests of
/// the rest of the core.
#[cfg(test)]
pub fn idle(dot: &Arc<DotCore>) -> Arc<Base> {
    struct Nothing;
    impl Run for Nothing {
        fn run(
            &self,
            _: &str,
            _: &[&str],
            _: Option<&str>,
            _: Duration,
        ) -> std::io::Result<crate::dot::accounts::Ran> {
            Err(std::io::ErrorKind::NotFound.into())
        }
    }
    Base::new(dot.clone(), None, Arc::new(Nothing), None, None, false)
}

#[cfg(test)]
mod tests {
    //! Agent Hub's `test_inbox_server.py`, and the rest of its plumbing, through the core's
    //! own server.
    use super::*;
    use crate::dot::accounts::Ran;
    use crate::dot::service::testing::{self, World};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::Path;
    use std::sync::Mutex;

    const TOKEN: &str = "base-session-token";
    const FRONTEND: &str = "http://127.0.0.1:1421";
    const HOME: &str = "/Users/tester";

    /// The programs a report or the Microphone opener runs: the machine's name is answered,
    /// and `open` works unless told to fail.
    #[derive(Default)]
    struct Machine {
        ran: Mutex<Vec<(String, Vec<String>)>>,
        open_fails: std::sync::atomic::AtomicBool,
        /// `xdg-open` waits for a browser it had to start, so it can outlast the wait.
        open_outlasts_wait: std::sync::atomic::AtomicBool,
    }

    impl Run for Machine {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            _: Option<&str>,
            _: Duration,
        ) -> std::io::Result<Ran> {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            self.ran.lock().unwrap().push((program.into(), args));
            let stdout: &[u8] = match program {
                "/usr/bin/sw_vers" => b"15.1\n",
                "uname" => b"Linux 6.1\n",
                _ if self.open_fails.load(std::sync::atomic::Ordering::SeqCst) => {
                    return Err(std::io::ErrorKind::NotFound.into())
                }
                _ if self
                    .open_outlasts_wait
                    .load(std::sync::atomic::Ordering::SeqCst) =>
                {
                    return Err(std::io::ErrorKind::TimedOut.into())
                }
                // An opener's exit status is not read.
                _ => {
                    return Ok(Ran {
                        code: Some(1),
                        stdout: Vec::new(),
                    })
                }
            };
            Ok(Ran {
                code: Some(0),
                stdout: stdout.to_vec(),
            })
        }
    }

    impl Machine {
        fn opened(&self) -> Vec<(String, Vec<String>)> {
            let ran = self.ran.lock().unwrap();
            ran.iter()
                .filter(|(program, _)| program == "/usr/bin/open" || program == "xdg-open")
                .cloned()
                .collect()
        }
    }

    struct Served {
        port: u16,
        machine: Arc<Machine>,
        folder: PathBuf,
        _world: World,
        http: reqwest::Client,
        rt: tokio::runtime::Runtime,
    }

    impl Drop for Served {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    struct Got {
        status: u16,
        headers: reqwest::header::HeaderMap,
        body: Vec<u8>,
    }

    impl Got {
        fn json(&self) -> Value {
            serde_json::from_slice(&self.body).unwrap_or(Value::Null)
        }

        fn error(&self) -> (u16, String) {
            let text = self.json()["error"].as_str().unwrap_or("").to_string();
            (self.status, text)
        }

        fn header(&self, name: &str) -> String {
            self.headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string()
        }
    }

    /// The core with no other route owner but Dot (with no account), `dist/` holding an
    /// index when `with_dist`, and a log with one error line under the test home.
    fn serve(with_dist: bool, mac: bool) -> Served {
        let folder = std::env::temp_dir().join(format!(
            "clovy-base-{}",
            crate::dot::accounts::random_hex(8)
        ));
        let dist = folder.join("dist");
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(
            dist.join("index.html"),
            r#"<!doctype html><div id="root"></div>"#,
        )
        .unwrap();
        std::fs::write(dist.join("app.js"), "console.log(1)").unwrap();
        let log = folder.join(super::super::log::FILE);
        std::fs::write(
            &log,
            format!("info fine\n2026-12-14 10:00:00 UTC Error dot: {HOME}/Library/x failed\n"),
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let world = testing::world(false, |_| None);
        let dot = DotCore::new(
            world.service.clone(),
            vec![FRONTEND.into()],
            None,
            TOKEN.into(),
        );
        let machine = Arc::new(Machine::default());
        let base = Base::new(
            dot.clone(),
            with_dist.then_some(dist),
            machine.clone(),
            Some(log),
            Some(HOME.into()),
            mac,
        );
        let slack = crate::slack::routes::idle(&dot);
        crate::core::start_with(listener, dot, None, None, None, slack, base).unwrap();
        Served {
            port,
            machine,
            folder,
            _world: world,
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            rt: testing::runtime(),
        }
    }

    impl Served {
        fn url(&self, path: &str) -> String {
            format!("http://127.0.0.1:{}{path}", self.port)
        }

        fn origin(&self) -> String {
            format!("http://127.0.0.1:{}", self.port)
        }

        fn send(&self, request: reqwest::RequestBuilder) -> Got {
            self.rt.block_on(async {
                let response = request.send().await.unwrap();
                Got {
                    status: response.status().as_u16(),
                    headers: response.headers().clone(),
                    body: response.bytes().await.unwrap().to_vec(),
                }
            })
        }

        fn get(&self, path: &str) -> Got {
            self.send(
                self.http
                    .get(self.url(path))
                    .header("cookie", format!("inbox_session={TOKEN}")),
            )
        }

        fn post_from(&self, path: &str, origin: &str, body: Value) -> Got {
            self.send(
                self.http
                    .post(self.url(path))
                    .header("cookie", format!("inbox_session={TOKEN}"))
                    .header("origin", origin)
                    .header("content-type", "application/json")
                    .body(body.to_string()),
            )
        }

        fn post(&self, path: &str, body: Value) -> Got {
            self.post_from(path, &self.origin(), body)
        }

        /// A request written by hand, for what a client library will not send.
        fn raw(&self, request: &str) -> String {
            let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream.write_all(request.as_bytes()).unwrap();
            let mut reply = String::new();
            let _ = stream.read_to_string(&mut reply);
            reply
        }
    }

    #[test]
    fn the_built_window_is_served_from_the_static_dir() {
        // The 0.2.6 regression: every packaged build serves `dist/`, and `/` is its index.
        let on = serve(true, true);
        let index = on.send(on.http.get(on.url("/")));
        assert_eq!(index.status, 200);
        assert!(String::from_utf8_lossy(&index.body).contains(r#"id="root""#));
        assert!(index.header("content-type").contains("utf-8"));
        let csp = index.header("content-security-policy");
        assert!(
            csp.contains(&format!("frame-src 'self' http://localhost:{};", on.port)),
            "{csp}"
        );
        assert_eq!(csp, files::index_csp(on.port));
        // The index carries the session, as Agent Hub's did.
        assert_eq!(
            index.header("set-cookie"),
            format!("inbox_session={TOKEN}; HttpOnly; SameSite=Lax; Path=/")
        );
        let head = on.send(on.http.head(on.url("/")));
        assert_eq!((head.status, head.body.len()), (200, 0));
        let script = on.send(on.http.get(on.url("/app.js")));
        assert_eq!(
            (script.status, script.body.as_slice()),
            (200, &b"console.log(1)"[..])
        );
        // A file outside `dist/` is not one of its files: the gate, then the 404.
        let escape = on.send(on.http.get(on.url("/../clovy.log")));
        assert_ne!(escape.status, 200);
        let missing = on.send(on.http.get(on.url("/missing.js")));
        assert_eq!(
            missing.error(),
            (403, "Open Clovy to start a local session.".into())
        );
        assert_eq!(on.get("/missing.js").error(), (404, NO_ROUTE.into()));
    }

    #[test]
    fn only_the_windows_loopback_address_is_answered() {
        let on = serve(true, true);
        let session =
            |host: &str| on.send(on.http.get(on.url("/api/session")).header("host", host));
        assert_eq!(session(&format!("127.0.0.1:{}", on.port)).status, 200);
        // Agent Hub's private address is gone with it, and `localhost` was never allowed.
        for host in [
            format!("127.0.0.1:{}", on.port + 1),
            format!("localhost:{}", on.port),
            "127.0.0.1".to_string(),
            "evil.example".to_string(),
        ] {
            let refused = session(&host);
            assert_eq!(
                refused.error(),
                (403, "Open the inbox using its loopback URL.".into()),
                "{host}"
            );
            assert!(refused.header("set-cookie").is_empty(), "{host}");
        }
        // The host check comes before the window's files.
        let index = on.send(on.http.get(on.url("/")).header("host", "localhost:1"));
        assert_eq!(index.status, 403);
        // No Host at all.
        let bare = on.raw("GET /api/session HTTP/1.0\r\n\r\n");
        assert!(
            bare.starts_with("HTTP/1.0 403") || bare.starts_with("HTTP/1.1 403"),
            "{bare}"
        );
        assert!(!bare.to_ascii_lowercase().contains("set-cookie"), "{bare}");
    }

    #[test]
    fn the_session_route_gives_the_cores_own_token() {
        let on = serve(false, true);
        for method in [reqwest::Method::GET, reqwest::Method::HEAD] {
            let got = on.send(on.http.request(method.clone(), on.url("/api/session")));
            assert_eq!(got.status, 200, "{method}");
            let cookie = got.header("set-cookie");
            assert_eq!(
                cookie,
                format!("inbox_session={TOKEN}; HttpOnly; SameSite=Lax; Path=/")
            );
            if method == reqwest::Method::GET {
                assert_eq!(got.body, br#"{"service":"agent-hub"}"#);
            }
        }
        // A query does not change the path; a POST is not the session route.
        assert_eq!(on.send(on.http.get(on.url("/api/session?x=1"))).status, 200);
        let posted = on.send(on.http.post(on.url("/api/session")));
        assert_eq!(
            posted.error(),
            (403, "Open Clovy to start a local session.".into())
        );
        // The token works for every other route, and a wrong one for none.
        assert_eq!(on.get("/api/status").status, 200);
        let wrong = on.send(
            on.http
                .get(on.url("/api/status"))
                .header("cookie", "inbox_session=base-session-tokem"),
        );
        assert_eq!(wrong.status, 403);
        let longer = on.send(
            on.http
                .get(on.url("/api/status"))
                .header("cookie", format!("inbox_session={TOKEN}x")),
        );
        assert_eq!(longer.status, 403);
    }

    #[test]
    fn the_second_frontend_needs_its_exact_origin_to_open_microphone_settings() {
        let on = serve(false, true);
        let path = "/api/system/microphone-access";
        let refused = on.post_from(path, "http://127.0.0.1:1422", json!({}));
        assert_eq!(
            refused.error(),
            (403, "Send requests must come from Clovy.".into())
        );
        let none = on.send(
            on.http
                .post(on.url(path))
                .header("cookie", format!("inbox_session={TOKEN}"))
                .header("content-type", "application/json")
                .body("{}"),
        );
        assert_eq!(none.status, 403);
        assert!(on.machine.opened().is_empty());
        let opened = on.post_from(path, FRONTEND, json!({}));
        assert_eq!((opened.status, opened.json()), (200, json!({"ok": true})));
        assert_eq!(
            on.machine.opened(),
            vec![(
                "/usr/bin/open".to_string(),
                vec![MICROPHONE_ACCESS.to_string()]
            )]
        );
        // The window's own origin works too.
        assert_eq!(on.post(path, json!({})).status, 200);
        assert_eq!(on.machine.opened().len(), 2);
        // An opener that cannot start is Agent Hub's 502.
        on.machine
            .open_fails
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(on.post(path, json!({})).error(), (502, CONNECTOR.into()));
    }

    #[test]
    fn microphone_settings_are_macos_only() {
        let on = serve(false, false);
        let got = on.post("/api/system/microphone-access", json!({}));
        assert_eq!(got.error(), (400, ONLY_MACOS.into()));
        assert!(on.machine.opened().is_empty());
    }

    #[test]
    fn removed_routes_are_the_404_and_status_keeps_its_base_shape() {
        let on = serve(true, true);
        for (method, path) in [
            ("GET", "/api/messages/instinct"),
            ("POST", "/api/messages/fo"),
            ("GET", "/api/messages/boardy/attachments/1"),
            ("POST", "/api/messages/boardy/attachments/1/open"),
            ("POST", "/api/target/fo"),
            ("POST", "/api/system/full-disk-access"),
            ("GET", "/oauth/callback"),
            ("GET", "/connect/beeper"),
            ("POST", "/api/disconnect/beeper"),
            // D3: Agent Hub's health and bridge list go with it.
            ("GET", "/api/health"),
            ("GET", "/api/bridges"),
            // D1: the old static table is not served.
            ("GET", "/orb.js"),
            ("GET", "/vendor/thinking-orbs/engine.js"),
        ] {
            let got = if method == "GET" {
                on.get(path)
            } else {
                on.post(path, json!({}))
            };
            assert_eq!(
                (got.status, got.json()),
                (404, json!({"error": NO_ROUTE})),
                "{method} {path}"
            );
        }
        // With no Dot account, the base alone.
        let status = on.get("/api/status?refresh=1");
        assert_eq!(status.status, 200);
        let body = status.json();
        assert_eq!(body["beeper"], json!("unauthorized"));
        assert!(body["statuses"]
            .as_object()
            .unwrap()
            .keys()
            .all(|key| key.starts_with("dot")));
        let base = on.rt.block_on(async {
            let bytes = status_base()
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        });
        assert_eq!(base, json!({"statuses": {}, "beeper": "unauthorized"}));
        assert_eq!(on.send(on.http.get(on.url("/api/status"))).status, 403);
    }

    #[test]
    fn other_methods_are_agent_hubs_501() {
        let on = serve(true, true);
        for method in ["PUT", "DELETE", "PATCH", "OPTIONS"] {
            let got = on.send(
                on.http
                    .request(method.parse().unwrap(), on.url("/api/session"))
                    .header("host", "evil.example"),
            );
            assert_eq!(got.error(), (501, NO_ROUTE.into()), "{method}");
        }
    }

    #[test]
    fn events_is_an_idle_stream_that_says_it_connected() {
        let on = serve(false, true);
        let first = |query: &str| {
            on.rt.block_on(async {
                let mut response = on
                    .http
                    .get(on.url(&format!("/api/events{query}")))
                    .header("cookie", format!("inbox_session={TOKEN}"))
                    .send()
                    .await
                    .unwrap();
                let headers = response.headers().clone();
                let chunk = response.chunk().await.unwrap().unwrap();
                (response.status().as_u16(), headers, chunk)
            })
        };
        let (status, headers, chunk) = first("");
        assert_eq!(status, 200);
        assert_eq!(&chunk[..], b"event: connected\ndata: {\"seq\": 0}\n\n");
        for (name, value) in [
            ("content-type", "text/event-stream; charset=utf-8"),
            ("cache-control", "no-cache, no-store"),
            ("x-accel-buffering", "no"),
            ("x-content-type-options", "nosniff"),
        ] {
            assert_eq!(headers[name], value, "{name}");
        }
        assert_eq!(
            &first("?after=7").2[..],
            b"event: connected\ndata: {\"seq\": 7}\n\n"
        );
        assert_eq!(
            &first("?after=-3").2[..],
            b"event: connected\ndata: {\"seq\": 0}\n\n"
        );
        // The stream is the session's, like every route after the window's files.
        let refused = on.send(on.http.get(on.url("/api/events")));
        assert_eq!(refused.status, 403);
    }

    #[test]
    fn after_is_read_as_pythons_int() {
        for (query, seq) in [
            (None, 0),
            (Some("after=12"), 12),
            (Some("after=+12"), 12),
            (Some("after=%2012%20"), 12),
            (Some("after=1_000"), 1000),
            (Some("after=_1"), 0),
            (Some("after=1__0"), 0),
            (Some("after=1_"), 0),
            (Some("after=-5"), 0),
            (Some("after=1.5"), 0),
            (Some("after=x"), 0),
            (Some("after="), 0),
            (Some("after=99999999999999999999999"), u64::MAX),
        ] {
            assert_eq!(after(query), seq, "{query:?}");
        }
    }

    #[test]
    fn a_report_needs_a_description_and_a_known_agent() {
        let on = serve(false, true);
        for (body, refused) in [
            (json!({}), (400, DESCRIBE.to_string())),
            (json!({"text": "   "}), (400, DESCRIBE.into())),
            (json!({"text": 5}), (400, DESCRIBE.into())),
            (
                json!({"text": "x", "agent": "nobody"}),
                (400, PICK_AGENT.into()),
            ),
            (json!({"text": "x", "agent": 1}), (400, PICK_AGENT.into())),
            (
                json!({"text": "x", "agent": null}),
                (400, PICK_AGENT.into()),
            ),
        ] {
            assert_eq!(
                on.post("/api/report-bug", body.clone()).error(),
                refused,
                "{body}"
            );
        }
        assert!(on.machine.opened().is_empty());
        let no_origin = on.send(
            on.http
                .post(on.url("/api/report-bug"))
                .header("cookie", format!("inbox_session={TOKEN}"))
                .header("content-type", "application/json")
                .body(r#"{"text": "x"}"#),
        );
        assert_eq!(no_origin.status, 403);
        assert!(on.machine.opened().is_empty());
    }

    #[test]
    fn a_report_opens_the_fixed_repositorys_new_issue_link() {
        let on = serve(false, true);
        let got = on.post(
            "/api/report-bug",
            json!({"text": "It broke", "agent": "Dot", "url": "https://evil.example/",
                   "repo": "someone/else"}),
        );
        assert_eq!((got.status, got.json()), (200, json!({"opened": true})));
        let opened = on.machine.opened();
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].0, "/usr/bin/open");
        assert_eq!(
            opened[0].1,
            vec![report::issue_url("It broke", "Dot", None)]
        );
        assert!(
            opened[0].1[0].starts_with(&format!("https://github.com/{}/issues/new?", report::REPO))
        );
        // With details: the same details the preview shows, from the core's own counts.
        let preview = on.get("/api/report-bug/details?version=0.2.9&commit=abc1234");
        assert_eq!(preview.status, 200);
        let shown = preview.json();
        let strings = |key: &str| -> Vec<String> {
            shown[key]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect()
        };
        let details = report::Details {
            version: shown["version"].as_str().unwrap().into(),
            commit: shown["commit"].as_str().unwrap().into(),
            os: shown["os"].as_str().unwrap().into(),
            arch: shown["arch"].as_str().unwrap().into(),
            agents: strings("agents"),
            errors: strings("errors"),
        };
        on.post(
            "/api/report-bug",
            json!({"text": "It broke", "details": true, "version": "0.2.9", "commit": "abc1234"}),
        );
        assert_eq!(
            on.machine.opened()[1].1,
            vec![report::issue_url("It broke", "", Some(&details))]
        );
        // D11: a version that is not a string is unknown.
        on.post(
            "/api/report-bug",
            json!({"text": "It broke", "details": true, "version": 3, "commit": ["x"]}),
        );
        let unknown = report::Details {
            version: "unknown".into(),
            commit: "unknown".into(),
            ..details.clone()
        };
        assert_eq!(
            on.machine.opened()[2].1,
            vec![report::issue_url("It broke", "", Some(&unknown))]
        );
        // An opener still running when the wait ends has opened the page: a browser it
        // had to start keeps it waiting.
        on.machine
            .open_outlasts_wait
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let slow = on.post("/api/report-bug", json!({"text": "It broke"}));
        assert_eq!(slow.status, 200);
        // An opener that cannot start is Agent Hub's 502.
        on.machine
            .open_fails
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let failed = on.post("/api/report-bug", json!({"text": "It broke"}));
        assert_eq!(failed.error(), (502, CONNECTOR.into()));
    }

    #[test]
    fn the_details_preview_names_the_machine_and_scrubs_the_log() {
        let on = serve(false, true);
        // Behind the session: nothing is run or read without it.
        let refused = on.send(on.http.get(on.url("/api/report-bug/details")));
        assert_eq!(refused.status, 403);
        assert!(on.machine.ran.lock().unwrap().is_empty());
        let got = on.get("/api/report-bug/details?version=0.2.9&commit=bad%20id");
        assert_eq!(got.status, 200);
        let errors = report::recent_errors(&on.folder.join("clovy.log"), Some(HOME));
        assert_eq!(errors.len(), 1);
        assert!(!errors[0].contains(HOME), "{errors:?}");
        assert_eq!(
            got.json(),
            json!({"version": "0.2.9", "commit": "unknown", "os": "macOS 15.1",
                   "arch": report::arch(true), "agents": got.json()["agents"].clone(),
                   "errors": errors})
        );
        // The machine's name is asked once a launch.
        on.get("/api/report-bug/details");
        let asked = on
            .machine
            .ran
            .lock()
            .unwrap()
            .iter()
            .filter(|(program, _)| program == "/usr/bin/sw_vers")
            .count();
        assert_eq!(asked, 1);
        let off_mac = serve(false, false);
        assert_eq!(
            off_mac.get("/api/report-bug/details").json()["os"],
            "Linux 6.1"
        );
    }

    #[test]
    fn nothing_here_needs_a_file_that_is_not_there() {
        // A missing `dist/` serves nothing; the routes still answer.
        let on = serve(false, true);
        let missing = Path::new(&on.folder).join("nowhere");
        assert!(Dist::new(&missing)
            .and_then(|dist| dist.find("/"))
            .is_none());
        assert_eq!(on.get("/").error(), (404, NO_ROUTE.into()));
    }
}
