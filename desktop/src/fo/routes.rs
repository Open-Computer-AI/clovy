//! The window's Fo account routes, answered by the core with Agent Hub's request rules
//! (shared with Dot) and its texts: `/api/fo/*` and `/api/messages/fo-<session>`. The
//! iMessage `fo` agent stays in Agent Hub; the core adds the Fo account's part of
//! `/api/status`, including "Sign in to Fo" when Fo goes through a signed-out account.

use std::sync::Arc;

use http_body_util::{BodyExt, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{CONTENT_LENGTH, CONTENT_TYPE};
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{json, Value};

use super::accounts::{extra_slot, PRIMARY};
use super::service::Fo;
use super::wire::{chat_session, FoError};
use crate::core::Body;
use crate::dot::routes::{
    boxed, error_reply, full, query_value, read_body, refusal, reply, DotCore, Refusal, Reply,
};
use crate::grok::transcript::strip;

const STATUS_LIMIT: usize = 8 << 20;
const BAD_TEXT: &str = "Enter a message between 1 and 10,000 characters.";
const BAD_PIN: &str = "Say whether to pin the chat.";
const NO_ATTACHMENTS: &str = "This connection does not support sending attachments.";
const NATIVE_ONLY: &str = "Start Fo sign-in from the desktop app.";
const SIGN_IN_LABEL: &str = "Sign in to Fo";
const SIGN_IN_DETAIL: &str = "Open Connections and sign in with your Fo account.";

/// A Fo route the core answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    History,
    NewChat,
    Pin(String),
    Route,
    SignOut,
    Remove(String),
    Inspector,
    /// `/api/fo/native/<step>`, from the Tauri shell with the process secret.
    Native(&'static str),
    Messages(String),
    Send(String),
    /// A multipart send, which Fo does not take.
    Attach,
}

/// Every Fo account route the window and the shell call, with Agent Hub's methods.
pub fn claim(method: &Method, path: &str, content_type: &str) -> Option<Claim> {
    let get = method == Method::GET;
    let post = method == Method::POST;
    let fixed = match path {
        "/api/fo/history" if get => Some(Claim::History),
        "/api/fo/inspector" if get => Some(Claim::Inspector),
        "/api/fo/chats" if post => Some(Claim::NewChat),
        "/api/fo/route" if post => Some(Claim::Route),
        "/api/fo/signout" if post => Some(Claim::SignOut),
        "/api/fo/native/start" if post => Some(Claim::Native("start")),
        "/api/fo/native/finish" if post => Some(Claim::Native("finish")),
        _ => None,
    };
    if fixed.is_some() {
        return fixed;
    }
    if let Some(session) = path
        .strip_prefix("/api/fo/chats/")
        .and_then(|rest| rest.strip_suffix("/pin"))
        .and_then(chat_session)
    {
        return post.then(|| Claim::Pin(session.into()));
    }
    if let Some(id) = path
        .strip_prefix("/api/fo/accounts/")
        .and_then(|rest| rest.strip_suffix("/remove"))
        .filter(|id| *id == PRIMARY || extra_slot(id))
    {
        return post.then(|| Claim::Remove(id.into()));
    }
    let session = chat_session(path.strip_prefix("/api/messages/")?)?;
    let multipart = content_type
        .trim_start()
        .to_ascii_lowercase()
        .starts_with("multipart/form-data");
    match *method {
        Method::GET => Some(Claim::Messages(session.into())),
        Method::POST if multipart => Some(Claim::Attach),
        Method::POST => Some(Claim::Send(session.into())),
        _ => None,
    }
}

impl From<FoError> for Refusal {
    fn from(FoError { status, text }: FoError) -> Self {
        Refusal(status, text)
    }
}

pub struct FoCore {
    fo: Arc<Fo>,
    dot: Arc<DotCore>,
}

impl FoCore {
    pub fn new(fo: Arc<Fo>, dot: Arc<DotCore>) -> Arc<Self> {
        Arc::new(Self { fo, dot })
    }

    pub async fn answer(
        &self,
        request: Request<Incoming>,
        claim: Claim,
        public: u16,
        hub_port: u16,
    ) -> Reply {
        let admitted = match claim {
            // The shell's sign-in steps carry the process secret instead of a session.
            Claim::Native(_) => self
                .dot
                .admit_native(&request, public, hub_port, NATIVE_ONLY),
            _ => self.dot.admit(&request, public, hub_port).await,
        };
        if let Err(refused) = admitted {
            return error_reply(refused);
        }
        match self.route(request, claim).await {
            Ok(body) => reply(200, &body),
            Err(refused) => error_reply(refused),
        }
    }

    async fn route(&self, request: Request<Incoming>, claim: Claim) -> Result<Value, Refusal> {
        let fo = &self.fo;
        match claim {
            Claim::Native(step) => {
                if step == "start" {
                    return Ok(json!({ "url": fo.begin_login().await }));
                }
                let body = read_body(request).await?;
                fo.finish_login(body.get("callback")).await?;
                Ok(json!({ "ok": true }))
            }
            Claim::History => {
                let force = query_value(request.uri().query(), "refresh") == "1";
                Ok(json!({ "chats": fo.all_chats(force).await? }))
            }
            Claim::Inspector => Ok(fo.inspector().await),
            Claim::NewChat => {
                let body = read_body(request).await?;
                let account = body.get("accountId").and_then(Value::as_str);
                Ok(fo.new_chat(account).await?)
            }
            Claim::Pin(session) => {
                let body = read_body(request).await?;
                let pinned = body
                    .get("pinned")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| refusal(400, BAD_PIN))?;
                fo.pin(&session, pinned).await?;
                Ok(json!({ "pinned": pinned }))
            }
            Claim::Route => {
                let body = read_body(request).await?;
                fo.choose(body.get("route"))?;
                Ok(json!({ "route": fo.route() }))
            }
            Claim::SignOut => {
                read_body(request).await?;
                fo.sign_out_main().await;
                Ok(json!({ "signedIn": false }))
            }
            Claim::Remove(id) => {
                read_body(request).await?;
                Ok(fo.remove_account(&id).await?)
            }
            Claim::Messages(session) => Ok(Value::Array(fo.history(&session).await?)),
            Claim::Attach => Err(refusal(415, NO_ATTACHMENTS)),
            Claim::Send(session) => {
                let body = read_body(request).await?;
                let text = body
                    .get("text")
                    .and_then(Value::as_str)
                    .map(strip)
                    .filter(|text| !text.is_empty() && text.chars().count() <= 10_000)
                    .ok_or_else(|| refusal(400, BAD_TEXT))?;
                fo.send(&session, text).await?;
                Ok(json!({ "queued": false }))
            }
        }
    }

    /// Adds the Fo account's part to Agent Hub's `/api/status` reply: a status per Fo chat,
    /// `fo` (the account state), and "Sign in to Fo" in place of the iMessage `fo` status
    /// when Fo goes through a signed-out account. Anything but a JSON 200 passes through.
    pub async fn with_statuses(&self, response: Response<Body>) -> Response<Body> {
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
            return boxed(error_reply(refusal(
                502,
                "Clovy's local service is not responding.",
            )));
        };
        let raw = collected.to_bytes();
        let parsed: Option<Value> = serde_json::from_slice(&raw).ok();
        let Some(mut found) = parsed.filter(|v| v.get("statuses").is_some_and(Value::is_object))
        else {
            return Response::from_parts(parts, full(raw));
        };
        let (state, chats) = self.fo.state().await;
        let signed_out = state["route"] == json!("account") && state["signedIn"] != json!(true);
        if let Some(statuses) = found.get_mut("statuses").and_then(Value::as_object_mut) {
            statuses.retain(|key, _| chat_session(key).is_none());
            statuses.extend(chats);
            if signed_out {
                statuses.insert(
                    "fo".into(),
                    json!({"label": SIGN_IN_LABEL, "detail": SIGN_IN_DETAIL, "ready": false}),
                );
            }
        }
        found["fo"] = state;
        parts.headers.remove(CONTENT_LENGTH);
        Response::from_parts(parts, full(Bytes::from(found.to_string())))
    }

    /// How many Fo chats are ready, for Agent Hub's bug report.
    pub fn ready_count(&self) -> usize {
        self.fo.ready_count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dot::fake::Seen;
    use crate::fo::fake::Answer;
    use crate::fo::service::testing::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::Mutex;

    const TOKEN: &str = "session-token-1234";
    const NATIVE_KEY: &str = "native-key-0123456789abcdef";

    #[test]
    fn claims_every_fo_route_the_window_calls() {
        let (get, post) = (Method::GET, Method::POST);
        let json = "application/json";
        let fixed = [
            (&get, "/api/fo/history", Claim::History),
            (&get, "/api/fo/inspector", Claim::Inspector),
            (&post, "/api/fo/chats", Claim::NewChat),
            (&post, "/api/fo/route", Claim::Route),
            (&post, "/api/fo/signout", Claim::SignOut),
            (&post, "/api/fo/native/start", Claim::Native("start")),
            (&post, "/api/fo/native/finish", Claim::Native("finish")),
            (
                &post,
                "/api/fo/chats/fo-Ab_c-1/pin",
                Claim::Pin("Ab_c-1".into()),
            ),
            (
                &post,
                "/api/fo/accounts/primary/remove",
                Claim::Remove("primary".into()),
            ),
            (
                &post,
                "/api/fo/accounts/acct-0123456789ab/remove",
                Claim::Remove("acct-0123456789ab".into()),
            ),
        ];
        for (method, path, expected) in fixed {
            assert_eq!(claim(method, path, json), Some(expected), "{path}");
            let other = if *method == Method::GET { &post } else { &get };
            assert_eq!(claim(other, path, json), None, "{path}");
        }
        assert_eq!(
            claim(&get, "/api/messages/fo-s1", ""),
            Some(Claim::Messages("s1".into()))
        );
        assert_eq!(
            claim(&post, "/api/messages/fo-s1", json),
            Some(Claim::Send("s1".into()))
        );
        assert_eq!(
            claim(
                &post,
                "/api/messages/fo-s1",
                "multipart/form-data; boundary=x"
            ),
            Some(Claim::Attach)
        );
        // The iMessage Fo and anything else stay with Agent Hub.
        for path in [
            "/api/messages/fo",
            "/api/messages/fo-",
            "/api/messages/fo-a.b",
            "/api/target/fo",
            "/api/fo/chats/fo-a b/pin",
            "/api/fo/accounts/acct-x/remove",
            "/api/fo/other",
        ] {
            assert_eq!(claim(&get, path, json), None, "{path}");
            assert_eq!(claim(&post, path, json), None, "{path}");
        }
    }

    type Log = Arc<Mutex<Vec<String>>>;

    /// A stand-in Agent Hub, logging request lines; its status has an iMessage `fo` entry
    /// and a stale Fo chat.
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
                    let (extra, body) = if first.starts_with("GET /api/session ") {
                        (
                            format!("Set-Cookie: inbox_session={TOKEN}; HttpOnly; Path=/\r\n"),
                            "{}".to_string(),
                        )
                    } else if first.starts_with("GET /api/status") {
                        (
                            String::new(),
                            json!({"statuses": {
                            "fo": {"label": "Connected", "detail": "", "ready": true},
                            "instinct": {"label": "Connected", "detail": "", "ready": true},
                            "fo-stale": {"label": "Connected", "ready": true}}})
                            .to_string(),
                        )
                    } else {
                        (String::new(), r#"{"ok":true,"from":"hub"}"#.to_string())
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
        let dot = DotCore::new(
            dot_world.service.clone(),
            Vec::new(),
            Some(NATIVE_KEY.into()),
        );
        let fo = FoCore::new(world.fo.clone(), dot.clone());
        crate::core::start_with(
            listener,
            hub_port,
            dot,
            None,
            Some(fo),
            None,
            crate::slack::SlackCore::idle(),
        )
        .unwrap();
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
                    .header("origin", format!("http://127.0.0.1:{}", self.port))
                    .header("content-type", kind)
                    .body(body.to_string()),
            )
            .await
        }

        async fn native(&self, step: &str, key: Option<&str>, body: &str) -> (u16, Value) {
            let mut request = self
                .http
                .post(self.url(&format!("/api/fo/native/{step}")))
                .header("content-type", "application/json")
                .body(body.to_string());
            if let Some(key) = key {
                request = request.header("x-mossline-native", key);
            }
            self.got(request).await
        }

        fn hub_saw(&self, line: &str) -> bool {
            self.hub
                .lock()
                .unwrap()
                .iter()
                .any(|seen| seen.starts_with(line))
        }
    }

    fn wajo(seen: &Seen) -> Answer {
        match (seen.method.as_str(), seen.path()) {
            ("POST", "/auth/native-redeem") => Answer::Json(
                200,
                serde_json::from_str(&session(1).to_json_text()).unwrap(),
            ),
            ("GET", "/v1/sessions:recent") => Answer::Json(
                200,
                json!({"pinnedSessions": [{"sessionId": "s1", "sessionName": "Trip"}]}),
            ),
            ("GET", "/v1/sessions") => Answer::Json(
                200,
                json!({"sessions": [{"sessionId": "a", "sessionName": "A", "lastActivityAt": "2026-12-01T00:00:00Z"}]}),
            ),
            ("GET", "/v1/users/me/profile") => Answer::Json(200, json!({"displayName": "Sam"})),
            ("GET", "/v1/sessions/Ab_c-1/events") => Answer::Json(
                200,
                json!({"events": [{"id": "1", "author": "user", "text": "Hi"}]}),
            ),
            ("POST", "/v1/sessions/Ab_c-1:pin") => Answer::Json(200, json!({})),
            ("POST", "/v1/sessions/Ab_c-1:run") => {
                let (feed, stream) = std::sync::mpsc::channel();
                feed.send(b"{\"runDone\": {}}\n".to_vec()).unwrap();
                Answer::Stream(stream)
            }
            _ => Answer::Json(404, json!({})),
        }
    }

    #[test]
    fn fo_sign_in_needs_the_desktop_secret() {
        let served = serve(world(None, wajo));
        let rt = runtime();
        for key in [None, Some("wrong")] {
            let (status, error) = rt.block_on(served.native("start", key, "{}"));
            assert_eq!((status, error["error"].clone()), (403, json!(NATIVE_ONLY)));
        }
        let (status, started) = rt.block_on(served.native("start", Some(NATIVE_KEY), "{}"));
        assert_eq!(status, 200);
        assert!(started["url"]
            .as_str()
            .unwrap()
            .starts_with("https://login.wajo.ai/?return_to="));
        let (status, error) = rt.block_on(served.native(
            "finish",
            Some(NATIVE_KEY),
            r#"{"callback": "wajo://evil?code=1"}"#,
        ));
        assert_eq!(
            (status, error["error"].clone()),
            (400, json!(crate::fo::wire::BAD_CALLBACK))
        );
        let (status, done) = rt.block_on(served.native(
            "finish",
            Some(NATIVE_KEY),
            r#"{"callback": "wajo://auth?code=abc"}"#,
        ));
        assert_eq!((status, done), (200, json!({"ok": true})));
        assert_eq!(served.world.primary.get(), Some(session(1)));
        // Only the loopback Host is let in.
        let (status, _) = rt.block_on(
            served.got(
                served
                    .http
                    .post(served.url("/api/fo/native/start"))
                    .header("host", "localhost")
                    .header("x-mossline-native", NATIVE_KEY),
            ),
        );
        assert_eq!(status, 403);
        assert!(!served.hub_saw("POST /api/fo/"));
    }

    #[test]
    fn status_lists_fo_chats_and_asks_to_sign_in_when_signed_out() {
        let served = serve(world(Some(session(1)), wajo));
        let rt = runtime();
        let (status, body) = rt.block_on(served.get("/api/status"));
        assert_eq!(status, 200);
        let statuses = &body["statuses"];
        assert_eq!(statuses["instinct"]["label"], json!("Connected"));
        // The iMessage Fo stays as Agent Hub said while Fo goes through iMessage.
        assert_eq!(statuses["fo"]["label"], json!("Connected"));
        assert!(statuses.get("fo-stale").is_none());
        assert_eq!(
            statuses["fo-s1"],
            json!({"label": "Connected", "detail": "Using Sam.", "ready": true, "responding": false})
        );
        assert_eq!(body["fo"]["chats"][0]["name"], json!("Trip"));
        assert_eq!(body["fo"]["signedIn"], json!(true));
        assert_eq!(body["fo"]["route"], json!("imessage"));

        let out = serve(world(None, wajo));
        out.world.fo.choose(Some(&json!("account"))).unwrap();
        let (_, body) = rt.block_on(out.get("/api/status"));
        assert_eq!(
            body["statuses"]["fo"],
            json!({"label": SIGN_IN_LABEL, "detail": SIGN_IN_DETAIL, "ready": false})
        );
        assert_eq!(body["fo"]["signedIn"], json!(false));
    }

    #[test]
    fn fo_history_and_pin_routes() {
        let served = serve(world(Some(session(1)), wajo));
        let rt = runtime();
        let json = "application/json";
        let (status, body) = rt.block_on(served.get("/api/fo/history"));
        assert_eq!(status, 200);
        assert_eq!(body["chats"][0]["id"], json!("fo-a"));
        let reads = || {
            served
                .world
                .wajo
                .seen()
                .iter()
                .filter(|s| s.target.starts_with("/v1/sessions?page_size=200"))
                .count()
        };
        rt.block_on(served.get("/api/fo/history"));
        assert_eq!(reads(), 1);
        rt.block_on(served.get("/api/fo/history?refresh=1"));
        assert_eq!(reads(), 2);
        let (status, pinned) =
            rt.block_on(served.post("/api/fo/chats/fo-Ab_c-1/pin", json, r#"{"pinned": true}"#));
        assert_eq!((status, pinned), (200, json!({"pinned": true})));
        let (status, error) =
            rt.block_on(served.post("/api/fo/chats/fo-Ab_c-1/pin", json, r#"{"pinned": "yes"}"#));
        assert_eq!((status, error["error"].clone()), (400, json!(BAD_PIN)));
        let pins = served
            .world
            .wajo
            .seen()
            .iter()
            .filter(|s| s.path() == "/v1/sessions/Ab_c-1:pin")
            .count();
        assert_eq!(pins, 1);
        let (status, inspector) = rt.block_on(served.get("/api/fo/inspector"));
        assert_eq!(status, 200);
        assert_eq!(inspector["route"], json!("imessage"));
        assert_eq!(inspector["totalChats"], json!(2));
        assert_eq!(inspector["pinnedChats"][0]["id"], json!("fo-s1"));
        let (status, route) =
            rt.block_on(served.post("/api/fo/route", json, r#"{"route": "account"}"#));
        assert_eq!((status, route), (200, json!({"route": "account"})));
        let (status, error) = rt.block_on(served.post("/api/fo/route", json, r#"{"route": 5}"#));
        assert_eq!(
            (status, error["error"].clone()),
            (400, json!(crate::fo::wire::BAD_ROUTE))
        );
        let (status, error) =
            rt.block_on(served.post("/api/fo/accounts/acct-0123456789ab/remove", json, "{}"));
        assert_eq!(
            (status, error["error"].clone()),
            (404, json!(crate::fo::wire::NOT_LINKED))
        );
        let (status, out) = rt.block_on(served.post("/api/fo/signout", json, "{}"));
        assert_eq!((status, out), (200, json!({"signedIn": false})));
        assert_eq!(served.world.primary.get(), None);
        assert!(!served.hub_saw("GET /api/fo/"));
        assert!(!served.hub_saw("POST /api/fo/"));
    }

    #[test]
    fn fo_chat_messages_go_through_the_fo_account() {
        let served = serve(world(Some(session(1)), wajo));
        let rt = runtime();
        let json = "application/json";
        let (status, messages) = rt.block_on(served.get("/api/messages/fo-Ab_c-1"));
        assert_eq!(status, 200);
        assert_eq!(
            messages,
            json!([{"text": "Hi", "id": "1", "self": true, "timestamp": null}])
        );
        let (status, sent) =
            rt.block_on(served.post("/api/messages/fo-Ab_c-1", json, r#"{"text": " Book it "}"#));
        assert_eq!((status, sent), (200, json!({"queued": false})));
        let run = served
            .world
            .wajo
            .seen()
            .into_iter()
            .find(|s| s.path() == "/v1/sessions/Ab_c-1:run")
            .unwrap();
        assert_eq!(run.body, r#"{"chatMessage":"Book it"}"#);
        for bad in [r#"{"text": "   "}"#, r#"{"text": 5}"#, "{}"] {
            let (status, error) = rt.block_on(served.post("/api/messages/fo-Ab_c-1", json, bad));
            assert_eq!(
                (status, error["error"].clone()),
                (400, json!(BAD_TEXT)),
                "{bad}"
            );
        }
        let long = json!({"text": "é".repeat(10_001)}).to_string();
        assert_eq!(
            rt.block_on(served.post("/api/messages/fo-Ab_c-1", json, &long))
                .0,
            400
        );
        let (status, error) = rt.block_on(served.post(
            "/api/messages/fo-Ab_c-1",
            "multipart/form-data; boundary=b",
            "--b--",
        ));
        assert_eq!(
            (status, error["error"].clone()),
            (415, json!(NO_ATTACHMENTS))
        );
        // The request rules hold: no cookie, a foreign origin.
        let (status, _) =
            rt.block_on(served.got(served.http.get(served.url("/api/messages/fo-Ab_c-1"))));
        assert_eq!(status, 403);
        let (status, _) = rt.block_on(
            served.got(
                served
                    .http
                    .post(served.url("/api/messages/fo-Ab_c-1"))
                    .header("cookie", format!("inbox_session={TOKEN}"))
                    .header("origin", "http://evil.example")
                    .header("content-type", json)
                    .body(r#"{"text":"x"}"#),
            ),
        );
        assert_eq!(status, 403);
        assert!(!served.hub_saw("GET /api/messages/fo-"));
        assert!(!served.hub_saw("POST /api/messages/fo-"));
        // The iMessage Fo still goes to Agent Hub.
        let (_, hub) = rt.block_on(served.get("/api/messages/fo"));
        assert_eq!(hub["from"], json!("hub"));
    }

    #[test]
    fn a_new_chat_is_made_through_the_route() {
        let served = serve(world(Some(session(1)), |seen: &Seen| match seen.path() {
            "/v1/agentHandles/fo" => Answer::Json(200, json!({"id": "agent-1"})),
            "/v1/agents/agent-1/sessions:generateId" => {
                Answer::Json(200, json!({"sessionId": "n1"}))
            }
            _ => Answer::Json(404, json!({})),
        }));
        let rt = runtime();
        let (status, chat) = rt.block_on(served.post("/api/fo/chats", "application/json", "{}"));
        assert_eq!(status, 200);
        assert_eq!(chat["id"], json!("fo-n1"));
        let (status, error) = rt.block_on(served.post(
            "/api/fo/chats",
            "application/json",
            r#"{"accountId": "acct-0123456789ab"}"#,
        ));
        assert_eq!(
            (status, error["error"].clone()),
            (404, json!(crate::fo::wire::NOT_LINKED))
        );
    }
}
