//! The window's Slack routes, `/api/slack/*`, answered by the core with Agent Hub's request
//! rules (shared with Dot), limits, status codes and texts. Agent Hub's `SlackDirect` served
//! these routes before; the core is now the only Slack path.
//!
//! Every path under `/api/slack/` goes through the gate and the cursor check first, as it
//! did in Agent Hub, and what matches no route is Agent Hub's own 404.

use std::sync::Arc;

use hyper::body::Incoming;
use hyper::{Method, Request};
use serde_json::Value;

use super::service::Slack;
use super::wire::{self, SlackError};
use crate::dot::routes::{error_reply, read_body, refusal, reply, DotCore, Refusal, Reply};

const PREFIX: &str = "/api/slack/";
const NO_ROUTE: &str = "This inbox route does not exist.";

/// Whether the core takes a request: any `/api/slack/` path of the methods Agent Hub
/// serves (a HEAD is taken so it gets the same gate, cursor check and 404).
pub fn claims(method: &Method, path: &str) -> bool {
    path.starts_with(PREFIX) && matches!(*method, Method::GET | Method::POST | Method::HEAD)
}

impl From<SlackError> for Refusal {
    fn from(SlackError { status, text }: SlackError) -> Self {
        Refusal(status, text)
    }
}

/// What a request under `/api/slack/` asks for, once its path is read.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Action {
    Status,
    Connect,
    Threads,
    Updates,
    Thread(String),
    Composer(String),
    /// `POST /api/slack/threads/<root>`.
    Send(String),
}

/// Agent Hub's route table: which action a method and the path after `/api/slack/` mean.
/// None is the 404 fall-through. A HEAD on a thread is not a send here (Agent Hub took it
/// as one, without the Origin check).
fn action(method: &Method, path: &str) -> Option<Action> {
    let (get, post) = (method == Method::GET, method == Method::POST);
    match path {
        "status" if get => return Some(Action::Status),
        "connect" if post => return Some(Action::Connect),
        "threads" if get => return Some(Action::Threads),
        "updates" if get => return Some(Action::Updates),
        _ => {}
    }
    let root = path.strip_prefix("threads/")?;
    if let Some(root) = root.strip_suffix("/composer") {
        if get && wire::is_ts(root) {
            return Some(Action::Composer(root.into()));
        }
    }
    if !wire::is_ts(root) {
        return None;
    }
    if get {
        Some(Action::Thread(root.into()))
    } else if post {
        Some(Action::Send(root.into()))
    } else {
        None
    }
}

/// `parse_qs(query).get(name, [default])[0]`.
fn first(query: Option<&str>, name: &str, default: &str) -> String {
    wire::query_values(query.unwrap_or(""), name)
        .into_iter()
        .next()
        .unwrap_or_else(|| default.into())
}

pub struct SlackRoutes {
    slack: Arc<Slack>,
    dot: Arc<DotCore>,
}

impl SlackRoutes {
    pub fn new(slack: Arc<Slack>, dot: Arc<DotCore>) -> Arc<Self> {
        Arc::new(Self { slack, dot })
    }

    pub async fn answer(&self, request: Request<Incoming>, public: u16, hub_port: u16) -> Reply {
        if let Err(refused) = self.dot.admit(&request, public, hub_port).await {
            return error_reply(refused);
        }
        match self.route(request).await {
            Ok(Some(body)) => reply(200, &body),
            Ok(None) => error_reply(refusal(404, NO_ROUTE)),
            Err(refused) => error_reply(refused),
        }
    }

    async fn route(&self, request: Request<Incoming>) -> Result<Option<Value>, Refusal> {
        let query = request.uri().query().map(String::from);
        let query = query.as_deref();
        let cursor = first(query, "cursor", "");
        if !wire::is_cursor(&cursor) {
            return Err(refusal(400, wire::BAD_CURSOR));
        }
        let path = request.uri().path().strip_prefix(PREFIX).unwrap_or("");
        let Some(action) = action(request.method(), path) else {
            return Ok(None);
        };
        let slack = &self.slack;
        let body = match action {
            Action::Status => {
                let mut status = slack.status().await;
                status["manifest"] = wire::manifest();
                status
            }
            Action::Connect => {
                let body = read_body(request).await?;
                slack.connect(&body).await?
            }
            Action::Threads => slack.threads(&cursor).await?,
            Action::Updates => {
                let after = first(query, "after", "0");
                if !wire::is_revision(&after) {
                    return Err(refusal(400, wire::BAD_REVISION));
                }
                // At most 16 digits: it always fits.
                slack.updates(after.parse().unwrap_or(0)).await
            }
            Action::Thread(root) => {
                let after = first(query, "afterTs", "");
                if !after.is_empty() && !wire::is_ts(&after) {
                    return Err(refusal(400, wire::BAD_TS));
                }
                slack.thread(&root, &cursor, &after).await?
            }
            Action::Composer(root) => slack.composer(&root).await?,
            Action::Send(root) => {
                let body = read_body(request).await?;
                slack
                    .send(&root, body.get("text").unwrap_or(&Value::Null))
                    .await?
            }
        };
        Ok(Some(body))
    }
}

/// Slack's routes over a fake Slack with no connection, for tests of the rest of the core.
#[cfg(test)]
pub fn idle(dot: &Arc<DotCore>) -> Arc<SlackRoutes> {
    let world =
        crate::slack::service::testing::world(None, std::time::Duration::from_secs(1), |_| {
            crate::dot::fake::Reply::json(200, serde_json::json!({"ok": false}))
        });
    SlackRoutes::new(world.slack.clone(), dot.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dot::fake::{Reply as Fakereply, Seen};
    use crate::slack::service::testing::*;
    use serde_json::json;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::Mutex;
    use std::time::Duration;

    const TOKEN: &str = "session-token-1234";
    const ROOT: &str = "1769767200.000001";

    #[test]
    fn claims_every_slack_path_of_the_methods_agent_hub_serves() {
        for method in [Method::GET, Method::POST, Method::HEAD] {
            for path in [
                "/api/slack/status",
                "/api/slack/",
                "/api/slack/anything/else",
                "/api/slack/threads/1.000000/composer",
            ] {
                assert!(claims(&method, path), "{method} {path}");
            }
        }
        assert!(!claims(&Method::PUT, "/api/slack/status"));
        assert!(!claims(&Method::DELETE, "/api/slack/status"));
        for path in ["/api/slack", "/api/slackx/status", "/api/status"] {
            assert!(!claims(&Method::GET, path), "{path}");
        }
    }

    #[test]
    fn the_route_table_is_agent_hubs() {
        let (get, post, head) = (Method::GET, Method::POST, Method::HEAD);
        assert_eq!(action(&get, "status"), Some(Action::Status));
        assert_eq!(action(&post, "connect"), Some(Action::Connect));
        assert_eq!(action(&get, "threads"), Some(Action::Threads));
        assert_eq!(action(&get, "updates"), Some(Action::Updates));
        assert_eq!(action(&get, "threads/1.00000"), None);
        assert_eq!(action(&get, "threads/1.000000x"), None);
        assert_eq!(
            action(&get, &format!("threads/{ROOT}")),
            Some(Action::Thread(ROOT.into()))
        );
        assert_eq!(
            action(&post, &format!("threads/{ROOT}")),
            Some(Action::Send(ROOT.into()))
        );
        assert_eq!(
            action(&get, &format!("threads/{ROOT}/composer")),
            Some(Action::Composer(ROOT.into()))
        );
        for (method, path) in [
            (&post, "status"),
            (&get, "connect"),
            (&post, "threads"),
            (&post, "updates"),
            (&post, &format!("threads/{ROOT}/composer")),
            (&get, &format!("threads/{ROOT}/composer/")),
            (&get, &format!("threads/{ROOT}/")),
            (&get, "threads/"),
            (&get, "thread/x"),
            (&get, ""),
            // The quirk not copied: Agent Hub sent a HEAD on a thread.
            (&head, &format!("threads/{ROOT}")),
            (&head, "status"),
        ] {
            assert_eq!(action(method, path), None, "{method} {path}");
        }
    }

    type Log = Arc<Mutex<Vec<String>>>;

    /// A stand-in Agent Hub: gives the session cookie and logs every request line.
    fn hub() -> (u16, Log) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Log = Arc::default();
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let log = log.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut first = String::new();
                    reader.read_line(&mut first).unwrap();
                    let mut length = 0;
                    loop {
                        let mut line = String::new();
                        reader.read_line(&mut line).unwrap();
                        if line == "\r\n" || line.is_empty() {
                            break;
                        }
                        if let Some(value) =
                            line.to_ascii_lowercase().strip_prefix("content-length:")
                        {
                            length = value.trim().parse().unwrap_or(0);
                        }
                    }
                    let mut body = vec![0; length];
                    let _ = reader.read_exact(&mut body);
                    log.lock().unwrap().push(first.trim().to_string());
                    let extra = if first.starts_with("GET /api/session ") {
                        format!("Set-Cookie: inbox_session={TOKEN}; HttpOnly; Path=/\r\n")
                    } else {
                        String::new()
                    };
                    let body = r#"{"from":"hub"}"#;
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

    struct Served {
        port: u16,
        hub: Log,
        world: World,
        http: reqwest::Client,
    }

    fn serve(world: World) -> Served {
        let (hub_port, hub) = hub();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dot_world = crate::dot::service::testing::world(false, |_| None);
        let dot = DotCore::new(dot_world.service.clone(), Vec::new(), None);
        let routes = SlackRoutes::new(world.slack.clone(), dot.clone());
        crate::core::start_with(listener, hub_port, dot, None, None, None, routes).unwrap();
        Served {
            port,
            hub,
            world,
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
        }
    }

    impl Served {
        fn url(&self, path: &str) -> String {
            format!("http://127.0.0.1:{}{path}", self.port)
        }

        fn origin(&self) -> String {
            format!("http://127.0.0.1:{}", self.port)
        }

        async fn got(&self, request: reqwest::RequestBuilder) -> (u16, Value) {
            let response = request.send().await.unwrap();
            let status = response.status().as_u16();
            (status, response.json().await.unwrap_or(Value::Null))
        }

        async fn get(&self, path: &str) -> (u16, Value) {
            self.got(
                self.http
                    .get(self.url(path))
                    .header("cookie", format!("inbox_session={TOKEN}")),
            )
            .await
        }

        async fn post(&self, path: &str, kind: &str, body: &str) -> (u16, Value) {
            self.got(
                self.http
                    .post(self.url(path))
                    .header("cookie", format!("inbox_session={TOKEN}"))
                    .header("origin", self.origin())
                    .header("content-type", kind)
                    .body(body.to_string()),
            )
            .await
        }

        /// Web API calls Slack saw, not counting the socket address the watcher asks for.
        fn slack_calls(&self) -> usize {
            self.world
                .fake
                .seen()
                .iter()
                .filter(|seen| seen.path() != "/api/apps.connections.open")
                .count()
        }

        fn hub_saw(&self, line: &str) -> bool {
            self.hub
                .lock()
                .unwrap()
                .iter()
                .any(|seen| seen.starts_with(line))
        }
    }

    fn slack(seen: &Seen) -> Fakereply {
        match seen.path() {
            "/api/auth.test" => Fakereply::json(
                200,
                json!({"ok": true, "user_id": "U1", "team_id": "T1", "team": "Acme"}),
            ),
            "/api/conversations.info" => Fakereply::json(
                200,
                json!({"ok": true, "channel": {"id": DM, "is_im": true}}),
            ),
            "/api/conversations.history" => Fakereply::json(
                200,
                json!({"ok": true, "messages": [
                    {"ts": ROOT, "text": "Hello", "user": "U1", "reply_count": 1,
                     "latest_reply": "1769767300.000001"}],
                    "response_metadata": {"next_cursor": "NEXT"}}),
            ),
            "/api/conversations.replies" => Fakereply::json(
                200,
                json!({"ok": true, "messages": [{"ts": ROOT, "text": "root"}]}),
            ),
            "/api/chat.getPermalink" => Fakereply::json(
                200,
                json!({"ok": true, "channel": DM, "permalink":
                    format!("https://acme.slack.com/archives/{DM}/p1769767200000001")}),
            ),
            "/api/chat.postMessage" => Fakereply::json(
                200,
                json!({"ok": true, "message": {"ts": "1769767400.000001", "text": "Sent", "user": "U1"}}),
            ),
            "/api/apps.connections.open" => Fakereply::json(200, json!({"ok": true})),
            _ => Fakereply::json(404, json!({})),
        }
    }

    /// Connected from the start. Slack refuses the app token for the socket, so the watcher
    /// says `live: false` once and stops, instead of retrying into the feed.
    fn connected() -> Served {
        serve(world(
            Some(saved()),
            Duration::from_millis(300),
            |seen| match seen.path() {
                "/api/apps.connections.open" => {
                    Fakereply::json(200, json!({"ok": false, "error": "invalid_auth"}))
                }
                _ => slack(seen),
            },
        ))
    }

    fn disconnected() -> Served {
        serve(world(None, Duration::from_millis(300), slack))
    }

    #[test]
    fn status_says_whether_slack_is_connected_and_carries_the_manifest() {
        let rt = runtime();
        let (status, body) = rt.block_on(disconnected().get("/api/slack/status"));
        assert_eq!(status, 200);
        assert_eq!(
            body,
            json!({"ready": false, "live": false, "workspace": null, "manifest": wire::manifest()})
        );
        let served = connected();
        let (status, body) = rt.block_on(served.get("/api/slack/status"));
        assert_eq!(status, 200);
        assert_eq!(body["ready"], true);
        assert_eq!(body["workspace"], "Acme");
        assert_eq!(
            body["manifest"]["oauth_config"]["scopes"]["user"],
            json!(["im:read", "im:history", "chat:write"])
        );
        assert!(!served.hub_saw("GET /api/slack/"));
        assert_eq!(served.slack_calls(), 0);
    }

    #[test]
    fn threads_thread_and_composer_answer_from_slack() {
        let served = connected();
        let rt = runtime();
        let (status, list) = rt.block_on(served.get("/api/slack/threads?cursor=abc"));
        assert_eq!(status, 200);
        assert_eq!(list["next"], "NEXT");
        assert_eq!(list["threads"][0]["id"], ROOT);
        assert_eq!(list["threads"][0]["replies"], 1);
        assert_eq!(
            served.world.calls("conversations.history")[0].body,
            format!("channel={DM}&limit=30&cursor=abc")
        );
        let (status, thread) = rt.block_on(served.get(&format!(
            "/api/slack/threads/{ROOT}?cursor=c1&afterTs=1769767100.000001"
        )));
        assert_eq!(status, 200);
        assert_eq!(thread["messages"][0]["text"], "root");
        assert_eq!(
            served.world.calls("conversations.replies")[0].body,
            format!("channel={DM}&ts={ROOT}&limit=50&cursor=c1&oldest=1769767100.000001")
        );
        // A blank `afterTs` and a `+` are read as parse_qs does.
        let (status, _) = rt.block_on(served.get(&format!("/api/slack/threads/{ROOT}?afterTs=")));
        assert_eq!(status, 200);
        assert_eq!(
            served.world.calls("conversations.replies")[1].body,
            format!("channel={DM}&ts={ROOT}&limit=50")
        );
        let (status, target) =
            rt.block_on(served.get(&format!("/api/slack/threads/{ROOT}/composer")));
        assert_eq!(status, 200);
        assert_eq!(
            target,
            json!({"url": format!("https://acme.slack.com/messages/{DM}/p1769767200000001?thread_ts={ROOT}"),
                   "team": "T1", "channel": DM, "root": ROOT})
        );
        assert!(!served.hub_saw("GET /api/slack/"));
    }

    #[test]
    fn connect_takes_a_small_json_object_and_answers_the_status_without_the_manifest() {
        let served = serve(world(None, Duration::from_millis(300), slack));
        let rt = runtime();
        let json = "application/json";
        let body = json!({"userToken": USER, "appToken": APP,
                          "conversation": format!("https://acme.slack.com/archives/{DM}")})
        .to_string();
        let (status, connected) = rt.block_on(served.post("/api/slack/connect", json, &body));
        assert_eq!(status, 200);
        assert_eq!(
            connected,
            json!({"ready": true, "live": false, "workspace": "Acme"})
        );
        assert!(served.world.store_path.exists());
        // The request rules for a body.
        for (kind, bad, text) in [
            ("text/plain", "{}", "Send a small JSON object."),
            (json, "", "Send a small JSON object."),
            (json, "{", "The JSON request is invalid."),
            (json, "[]", "Send a JSON object."),
        ] {
            let (status, error) = rt.block_on(served.post("/api/slack/connect", kind, bad));
            assert_eq!(
                (status, error["error"].clone()),
                (400, json!(text)),
                "{bad}"
            );
        }
        let (status, error) = rt.block_on(served.post(
            "/api/slack/connect",
            json,
            r#"{"userToken": "nope", "appToken": "x"}"#,
        ));
        assert_eq!(
            (status, error["error"].clone()),
            (400, json!(wire::NEED_USER_TOKEN))
        );
    }

    #[test]
    fn a_failed_connect_is_the_slack_text_and_status() {
        let served = serve(world(None, Duration::from_millis(300), |seen| {
            if seen.path() == "/api/auth.test" {
                return Fakereply::json(200, json!({"ok": false, "error": "token_revoked"}));
            }
            slack(seen)
        }));
        let body = json!({"userToken": USER, "appToken": APP, "conversation": DM}).to_string();
        let (status, error) =
            runtime().block_on(served.post("/api/slack/connect", "application/json", &body));
        assert_eq!(
            (status, error),
            (
                409,
                json!({"error": "The Slack token was revoked. Reconnect in Clovy."})
            )
        );
        assert!(!served.world.store_path.exists());
    }

    #[test]
    fn an_api_send_posts_and_is_post_only() {
        let served = connected();
        let rt = runtime();
        let path = format!("/api/slack/threads/{ROOT}");
        let (status, sent) =
            rt.block_on(served.post(&path, "application/json", r#"{"text": " Hi "}"#));
        assert_eq!(status, 200);
        assert_eq!(sent["id"], "1769767400.000001");
        assert_eq!(served.world.calls("chat.postMessage").len(), 1);
        for bad in [r#"{"text": "  "}"#, r#"{"text": 5}"#, "{}"] {
            let (status, error) = rt.block_on(served.post(&path, "application/json", bad));
            assert_eq!(
                (status, error["error"].clone()),
                (400, json!(wire::BAD_REPLY)),
                "{bad}"
            );
        }
        let (status, error) =
            rt.block_on(disconnected().post(&path, "application/json", r#"{"text": "hi"}"#));
        assert_eq!(
            (status, error["error"].clone()),
            (409, json!(wire::NOT_READY))
        );
        // A HEAD never sends: it is the 404 every unmatched Slack path gets.
        let (status, error) = rt.block_on(
            served.got(
                served
                    .http
                    .head(served.url(&path))
                    .header("cookie", format!("inbox_session={TOKEN}")),
            ),
        );
        assert_eq!((status, error), (404, Value::Null));
        assert_eq!(served.world.calls("chat.postMessage").len(), 1);
    }

    #[test]
    fn not_connected_is_a_409_with_agent_hubs_text() {
        let served = disconnected();
        let rt = runtime();
        for path in [
            "/api/slack/threads".to_string(),
            format!("/api/slack/threads/{ROOT}"),
            format!("/api/slack/threads/{ROOT}/composer"),
        ] {
            let (status, error) = rt.block_on(served.get(&path));
            assert_eq!(
                (status, error["error"].clone()),
                (
                    409,
                    json!("Connect the Instinct direct message to Slack first.")
                ),
                "{path}"
            );
        }
        assert_eq!(served.slack_calls(), 0);
    }

    #[test]
    fn slack_failures_reach_the_window_as_json_errors() {
        let served = serve(world(
            Some(saved()),
            Duration::from_millis(300),
            |seen| match seen.path() {
                "/api/conversations.history" => Fakereply::json(429, json!({})),
                "/api/conversations.replies" => Fakereply::json(500, json!({})),
                "/api/chat.getPermalink" => Fakereply::bytes(200, "text/html", b"<html>"),
                _ => Fakereply::json(200, json!({})),
            },
        ));
        let rt = runtime();
        for (path, status, text) in [
            ("/api/slack/threads".to_string(), 429, wire::LIMITED),
            (
                format!("/api/slack/threads/{ROOT}"),
                502,
                wire::NOT_COMPLETED,
            ),
            (
                format!("/api/slack/threads/{ROOT}/composer"),
                502,
                wire::UNREACHABLE,
            ),
        ] {
            let (got, error) = rt.block_on(served.get(&path));
            assert_eq!(
                (got, error["error"].clone()),
                (status, json!(text)),
                "{path}"
            );
        }
    }

    #[test]
    fn the_cursor_is_checked_on_every_slack_path_before_anything_else() {
        let served = disconnected();
        let rt = runtime();
        let long = "x".repeat(513);
        let fine = "é".repeat(512);
        for path in [
            "/api/slack/status".to_string(),
            "/api/slack/threads".to_string(),
            "/api/slack/updates".to_string(),
            "/api/slack/nothing".to_string(),
            format!("/api/slack/threads/{ROOT}"),
            format!("/api/slack/threads/{ROOT}/composer"),
        ] {
            let (status, error) = rt.block_on(served.get(&format!("{path}?cursor={long}")));
            assert_eq!(
                (status, error["error"].clone()),
                (400, json!("Invalid Slack history cursor.")),
                "{path}"
            );
            let (status, _) = rt.block_on(served.get(&format!("{path}?cursor={fine}")));
            assert_ne!(status, 400, "{path}");
        }
        let (status, error) = rt.block_on(served.post(
            &format!("/api/slack/connect?cursor={long}"),
            "application/json",
            "{}",
        ));
        assert_eq!(
            (status, error["error"].clone()),
            (400, json!(wire::BAD_CURSOR))
        );
        assert_eq!(served.slack_calls(), 0);
    }

    #[test]
    fn timestamps_and_revisions_are_checked_as_agent_hub_did() {
        let served = connected();
        let rt = runtime();
        for (path, status, text) in [
            (
                format!("/api/slack/threads/{ROOT}?afterTs=1.5"),
                400,
                wire::BAD_TS,
            ),
            (
                format!("/api/slack/threads/{ROOT}?afterTs=bad"),
                400,
                wire::BAD_TS,
            ),
            (
                "/api/slack/updates?after=-1".to_string(),
                400,
                wire::BAD_REVISION,
            ),
            (
                "/api/slack/updates?after=x".to_string(),
                400,
                wire::BAD_REVISION,
            ),
            (
                "/api/slack/updates?after=12345678901234567".to_string(),
                400,
                wire::BAD_REVISION,
            ),
            (
                "/api/slack/threads/1.5".to_string(),
                404,
                "This inbox route does not exist.",
            ),
            (
                "/api/slack/threads/1.5/composer".to_string(),
                404,
                "This inbox route does not exist.",
            ),
        ] {
            let (got, error) = rt.block_on(served.get(&path));
            assert_eq!(
                (got, error["error"].clone()),
                (status, json!(text)),
                "{path}"
            );
        }
        assert_eq!(served.slack_calls(), 0);
    }

    #[test]
    fn unmatched_slack_paths_are_the_inbox_404_and_the_gate_still_applies() {
        let served = connected();
        let rt = runtime();
        for (method, path) in [
            ("GET", "/api/slack/"),
            ("GET", "/api/slack/connect"),
            ("POST", "/api/slack/status"),
            ("POST", "/api/slack/threads"),
            ("POST", "/api/slack/updates"),
            ("GET", "/api/slack/disconnect"),
        ] {
            let request = if method == "GET" {
                served.http.get(served.url(path))
            } else {
                served.http.post(served.url(path))
            };
            let (status, error) = rt.block_on(
                served.got(
                    request
                        .header("cookie", format!("inbox_session={TOKEN}"))
                        .header("origin", served.origin())
                        .header("content-type", "application/json")
                        .body("{}"),
                ),
            );
            assert_eq!(
                (status, error["error"].clone()),
                (404, json!("This inbox route does not exist.")),
                "{method} {path}"
            );
        }
        // PUT is not an Agent Hub method: it goes there (and gets what Agent Hub says).
        let (_, put) = rt.block_on(
            served.got(
                served
                    .http
                    .put(served.url("/api/slack/status"))
                    .header("cookie", format!("inbox_session={TOKEN}")),
            ),
        );
        assert_eq!(put["from"], "hub");
        assert_eq!(served.slack_calls(), 0);
    }

    #[test]
    fn the_request_rules_hold_before_anything_is_read() {
        let served = connected();
        let rt = runtime();
        // No cookie, a wrong cookie, a foreign host.
        let (status, error) =
            rt.block_on(served.got(served.http.get(served.url("/api/slack/status"))));
        assert_eq!(
            (status, error["error"].clone()),
            (403, json!("Open Clovy to start a local session."))
        );
        let (status, _) = rt.block_on(
            served.got(
                served
                    .http
                    .get(served.url("/api/slack/status"))
                    .header("cookie", "inbox_session=wrong"),
            ),
        );
        assert_eq!(status, 403);
        let (status, error) = rt.block_on(
            served.got(
                served
                    .http
                    .get(served.url("/api/slack/status"))
                    .header("host", "localhost")
                    .header("cookie", format!("inbox_session={TOKEN}")),
            ),
        );
        assert_eq!(
            (status, error["error"].clone()),
            (403, json!("Open the inbox using its loopback URL."))
        );
        // A POST needs an allowed Origin: none, or a foreign one, sends nothing.
        let path = format!("/api/slack/threads/{ROOT}");
        for origin in [None, Some("http://evil.example")] {
            let mut request = served
                .http
                .post(served.url(&path))
                .header("cookie", format!("inbox_session={TOKEN}"))
                .header("content-type", "application/json")
                .body(r#"{"text": "hi"}"#);
            if let Some(origin) = origin {
                request = request.header("origin", origin);
            }
            let (status, error) = rt.block_on(served.got(request));
            assert_eq!(
                (status, error["error"].clone()),
                (403, json!("Send requests must come from Clovy.")),
                "{origin:?}"
            );
        }
        assert!(served.world.calls("chat.postMessage").is_empty());
        assert_eq!(served.slack_calls(), 0);
        assert!(!served.hub_saw("GET /api/slack/"));
        assert!(!served.hub_saw("POST /api/slack/"));
    }

    #[test]
    fn the_update_long_poll_waits_for_news_and_resumes_from_after() {
        let served = connected();
        let rt = runtime();
        rt.block_on(async {
            // Nothing newer than the reset: the poll waits its time, then answers the same
            // revision with no events.
            let (_, first) = served.get("/api/slack/updates?after=0").await;
            let revision = first["revision"].as_u64().unwrap();
            assert!(revision >= 1);
            assert_eq!(first["events"][0], json!({"reset": true}));
            assert_eq!(first["missed"], false);
            let started = std::time::Instant::now();
            let (status, quiet) = served
                .get(&format!("/api/slack/updates?after={revision}"))
                .await;
            // The watcher may add a `live` event meanwhile; what matters is that the poll
            // answers `after` consistently.
            assert_eq!(status, 200);
            assert!(quiet["revision"].as_u64().unwrap() >= revision);
            assert!(started.elapsed() < Duration::from_secs(5));
            // An API send wakes a waiting poll with its event (once the watcher has said
            // its one `live: false`).
            tokio::time::sleep(Duration::from_millis(300)).await;
            let current = served.get("/api/slack/updates?after=0").await.1["revision"]
                .as_u64()
                .unwrap();
            let poll = format!("/api/slack/updates?after={current}");
            let waiting = served.get(&poll);
            let sending = async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                served
                    .post(
                        &format!("/api/slack/threads/{ROOT}"),
                        "application/json",
                        r#"{"text": "hello"}"#,
                    )
                    .await
            };
            let ((status, woke), (sent, _)) = crate::dot::fake::join(waiting, sending).await;
            assert_eq!((status, sent), (200, 200));
            let events = woke["events"].as_array().unwrap();
            assert!(
                events.contains(
                    &json!({"thread": ROOT, "incoming": false, "ts": "1769767400.000001"})
                ),
                "{woke}"
            );
            // Far ahead of the feed: told it missed events, and given them all.
            let (_, ahead) = served.get("/api/slack/updates?after=9999").await;
            assert_eq!(ahead["missed"], true);
            assert!(!ahead["events"].as_array().unwrap().is_empty());
        });
    }

    #[test]
    fn updates_work_without_a_connection_and_time_out_empty() {
        let served = serve(world(None, Duration::from_millis(100), slack));
        let (status, body) = runtime().block_on(served.get("/api/slack/updates"));
        assert_eq!(status, 200);
        assert_eq!(
            body,
            json!({"revision": 0, "live": false, "missed": false, "events": []})
        );
    }
}
