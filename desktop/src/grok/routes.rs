//! The window's Grok routes the core answers when `CLOVY_GROK_CORE=1`, with Agent Hub's
//! request rules (shared with Dot) and its texts. Every other Grok route still goes to
//! Agent Hub.

use std::sync::Arc;

use http_body_util::{BodyExt, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{CONTENT_LENGTH, CONTENT_TYPE};
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{json, Value};

use super::service::{Grok, GrokError};
use super::transcript;
use crate::core::Body;
use crate::dot::routes::{
    boxed, error_reply, full, grok_route, query_value, read_body, refusal, reply, DotCore, Refusal,
    Reply,
};

const STATUS_LIMIT: usize = 8 << 20;
const SMALL_LIMIT: usize = 64 << 10;
const BAD_TEXT: &str = "Enter a message between 1 and 10,000 characters.";
const BAD_CURSOR: &str = "Invalid Grok update cursor.";
/// The most a Grok bot takes in one upload, which Agent Hub still sends.
const ATTACHMENT_LIMIT: u64 = 20 << 20;

/// A Grok route the core answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    Messages(String),
    Send(String),
    History(String),
    Updates,
    Accounts,
}

fn is_grok(route: &str) -> bool {
    route == "grok" || grok_route(route)
}

/// The routes slices G4 to G7 serve fully. A multipart send (an attachment) is Agent Hub's.
pub fn claim(method: &Method, path: &str, content_type: &str) -> Option<Claim> {
    let get = method == Method::GET;
    match path {
        "/api/grok/updates" => return get.then_some(Claim::Updates),
        "/api/grok/accounts" => return get.then_some(Claim::Accounts),
        _ => {}
    }
    if let Some(route) = path.strip_prefix("/api/messages/").filter(|r| is_grok(r)) {
        let multipart = content_type
            .trim_start()
            .to_ascii_lowercase()
            .starts_with("multipart/form-data");
        return match *method {
            Method::GET => Some(Claim::Messages(route.into())),
            Method::POST if !multipart => Some(Claim::Send(route.into())),
            _ => None,
        };
    }
    let route = path
        .strip_prefix("/api/")?
        .strip_suffix("/history")
        .filter(|r| is_grok(r))?;
    get.then(|| Claim::History(route.into()))
}

/// After Agent Hub answered one of these, the core checks Grok again: a sign-in, an
/// account or a bot's name may have changed.
pub fn changes_grok(method: &Method, path: &str) -> bool {
    if method != Method::POST {
        return false;
    }
    let account = path
        .strip_prefix("/api/grok/accounts/")
        .and_then(|rest| rest.strip_suffix("/remove"))
        .is_some_and(super::accounts::valid_account);
    let profile = path
        .strip_prefix("/api/")
        .and_then(|rest| rest.strip_suffix("/profile"))
        .is_some_and(is_grok);
    account
        || profile
        || matches!(
            path,
            "/api/grok/signin/signout" | "/api/grok/signin/check" | "/api/grok/accounts/add/cancel"
        )
}

/// A sign-in status reply that may say `linked`.
pub fn may_link(method: &Method, path: &str) -> bool {
    method == Method::GET
        && matches!(
            path,
            "/api/grok/signin/status" | "/api/grok/accounts/add/status"
        )
}

pub struct GrokCore {
    grok: Arc<Grok>,
    dot: Arc<DotCore>,
}

impl From<GrokError> for Refusal {
    fn from(GrokError(text): GrokError) -> Self {
        Refusal(409, text)
    }
}

/// Python's `str.strip()`, and its length in code points.
fn strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}

impl GrokCore {
    pub fn new(grok: Arc<Grok>, dot: Arc<DotCore>) -> Arc<Self> {
        Arc::new(Self { grok, dot })
    }

    pub fn grok(&self) -> &Arc<Grok> {
        &self.grok
    }

    pub async fn answer(
        &self,
        request: Request<Incoming>,
        claim: Claim,
        public: u16,
        hub_port: u16,
    ) -> Reply {
        if let Err(refused) = self.dot.admit(&request, public, hub_port).await {
            return error_reply(refused);
        }
        match self.route(request, claim).await {
            Ok(body) => reply(200, &body),
            Err(refused) => error_reply(refused),
        }
    }

    async fn route(&self, request: Request<Incoming>, claim: Claim) -> Result<Value, Refusal> {
        match claim {
            Claim::Accounts => {
                // Agent Hub lists them whether or not Grok is set up.
                Ok(json!({ "accounts": self.grok.accounts_summary() }))
            }
            Claim::Updates => {
                let raw = query_value(request.uri().query(), "after");
                let after = if raw.is_empty() {
                    -1
                } else {
                    transcript::py_int(&json!(raw)).ok_or_else(|| refusal(400, BAD_CURSOR))?
                };
                let after = after.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
                Ok(self.grok.updates(after).await)
            }
            Claim::Messages(route) => Ok(self.grok.messages(&route).await?),
            Claim::History(route) => {
                let before = query_value(request.uri().query(), "before");
                Ok(self.grok.history(&route, &before).await?)
            }
            Claim::Send(route) => {
                let body = read_body(request).await?;
                let text = body.get("text").and_then(Value::as_str);
                let text = text
                    .map(strip)
                    .filter(|text| !text.is_empty() && text.chars().count() <= 10_000)
                    .ok_or_else(|| refusal(400, BAD_TEXT))?;
                Ok(self.grok.send(&route, text).await?)
            }
        }
    }

    /// Replaces Agent Hub's Grok entries in its `/api/status` reply with the core's.
    /// Anything but a JSON 200 passes through as it came.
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
        let (label, detail, ready) = self.grok.connection(force);
        let bots = self.grok.roster();
        if let Some(statuses) = found.get_mut("statuses").and_then(Value::as_object_mut) {
            // Agent Hub still takes Grok attachments, so its upload limit stays.
            let uploads = statuses
                .iter()
                .any(|(key, entry)| is_grok(key) && entry.get("attachmentLimit").is_some());
            statuses.retain(|key, _| !is_grok(key));
            statuses.insert(
                "grok".into(),
                json!({"label": label, "detail": detail, "ready": ready}),
            );
            for bot in &bots {
                let mut entry = json!({"label": "Connected", "detail": super::service::USING_SIGN_IN,
                                       "ready": true, "feed": true});
                if uploads {
                    entry["attachmentLimit"] = json!(ATTACHMENT_LIMIT);
                }
                statuses.insert(bot.route.clone(), entry);
            }
        }
        found["grokBots"] = Value::Array(
            bots.iter()
                .map(|bot| json!({"id": bot.route, "name": bot.name}))
                .collect(),
        );
        found["grokAccounts"] = Value::Array(self.grok.accounts_summary());
        parts.headers.remove(CONTENT_LENGTH);
        Response::from_parts(parts, full(Bytes::from(found.to_string())))
    }

    /// Checks Grok again when a forwarded sign-in status says `linked`. The reply passes on
    /// unchanged.
    pub async fn watch_link(&self, response: Response<Body>) -> Response<Body> {
        if response.status() != StatusCode::OK {
            return response;
        }
        let (parts, body) = response.into_parts();
        let Ok(collected) = Limited::new(body, SMALL_LIMIT).collect().await else {
            return boxed(error_reply(refusal(
                502,
                "Clovy's local service is not responding.",
            )));
        };
        let raw = collected.to_bytes();
        let linked = serde_json::from_slice::<Value>(&raw)
            .ok()
            .is_some_and(|state| state.get("state").and_then(Value::as_str) == Some("linked"));
        if linked {
            self.grok.check();
        }
        Response::from_parts(parts, full(raw))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dot::fake::Reply as Answer;
    use crate::grok::service::testing::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::Mutex;

    const TOKEN: &str = "session-token-1234";

    #[test]
    fn claims_only_the_routes_the_grok_core_serves() {
        let uuid = "grok-0123abcd-0123-4567-89ab-0123456789ab";
        let get = Method::GET;
        let post = Method::POST;
        let json = "application/json";
        assert_eq!(
            claim(&get, "/api/messages/grok", ""),
            Some(Claim::Messages("grok".into()))
        );
        assert_eq!(
            claim(&post, &format!("/api/messages/{uuid}"), json),
            Some(Claim::Send(uuid.into()))
        );
        assert_eq!(
            claim(
                &post,
                "/api/messages/grok",
                "multipart/form-data; boundary=x"
            ),
            None
        );
        assert_eq!(
            claim(&post, "/api/messages/grok", "Multipart/Form-Data"),
            None
        );
        assert_eq!(
            claim(
                &get,
                "/api/messages/grok-0123ABCD-0123-4567-89ab-0123456789ab",
                ""
            ),
            None
        );
        assert_eq!(claim(&get, "/api/messages/instinct", ""), None);
        assert_eq!(
            claim(&get, &format!("/api/{uuid}/history"), ""),
            Some(Claim::History(uuid.into()))
        );
        assert_eq!(claim(&post, "/api/grok/history", json), None);
        assert_eq!(claim(&post, "/api/grok/card", json), None);
        assert_eq!(claim(&get, "/api/grok/updates", ""), Some(Claim::Updates));
        assert_eq!(claim(&get, "/api/grok/accounts", ""), Some(Claim::Accounts));
        for unported in [
            "/api/grok/profile",
            "/api/grok/inspector",
            "/api/grok/signin/status",
            "/api/grok/voice/session",
        ] {
            assert_eq!(claim(&get, unported, ""), None, "{unported}");
            assert_eq!(claim(&post, unported, json), None, "{unported}");
        }
        assert!(changes_grok(
            &post,
            "/api/grok/accounts/acct-0123456789ab/remove"
        ));
        assert!(changes_grok(&post, &format!("/api/{uuid}/profile")));
        assert!(changes_grok(&post, "/api/grok/signin/signout"));
        assert!(!changes_grok(&get, "/api/grok/signin/signout"));
        assert!(!changes_grok(&post, "/api/grok/accounts/acct-x/remove"));
        assert!(may_link(&get, "/api/grok/signin/status"));
        assert!(!may_link(&post, "/api/grok/signin/status"));
    }

    type Log = Arc<Mutex<Vec<String>>>;

    /// A stand-in Agent Hub, logging request lines.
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
                        let stale = format!("grok-{OTHER}");
                        (String::new(), json!({"statuses": {
                            "instinct": {"label": "Connected", "detail": "", "ready": true},
                            "grok": {"label": "Nuncio configured", "detail": "", "ready": true},
                            stale: {"label": "Connected", "ready": true, "feed": true, "attachmentLimit": 20971520}},
                            "grokBots": [{"id": "stale"}], "grokAccounts": [], "beeper": "unauthorized"}).to_string())
                    } else if first.starts_with("GET /api/grok/signin/status") {
                        (String::new(), r#"{"state":"linked"}"#.to_string())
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
        let dot = DotCore::new(dot_world.service.clone(), Vec::new(), None);
        let grok = GrokCore::new(world.grok.clone(), dot.clone());
        crate::core::start_with(listener, hub_port, dot, Some(grok)).unwrap();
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

        fn hub_saw(&self, line: &str) -> bool {
            self.hub
                .lock()
                .unwrap()
                .iter()
                .any(|seen| seen.starts_with(line))
        }
    }

    fn backend() -> impl Fn(&crate::dot::fake::Seen) -> Answer + Send + Sync {
        |seen| match method(seen) {
            "ListGrokBotAgents" => agents(&[(MAIN, "Grok Bot"), (WORK, "Work")]),
            "ListGrokBotTranscriptEntries" => Answer::json(
                200,
                json!({"generation": "1", "entries": [said(2, "m", "assistant", "Hello from Grok")]}),
            ),
            "SendGrokBotUserMessage" => Answer::json(
                200,
                json!({"dispatched": true, "delivery": "GROK_BOT_DELIVERY_DISPATCHED"}),
            ),
            "WatchGrokBotTranscripts" => hold(),
            _ => Answer::json(200, json!({})),
        }
    }

    #[test]
    fn status_puts_the_cores_grok_in_agent_hubs_reply() {
        let served = serve(world(&[], true, backend()));
        let rt = runtime();
        rt.block_on(served.world.grok.clone().probe());
        let (status, body) = rt.block_on(served.get("/api/status?refresh=1"));
        assert_eq!(status, 200);
        let statuses = &body["statuses"];
        assert_eq!(statuses["instinct"]["label"], json!("Connected"));
        // As in Agent Hub, the primary bot's entry is the `grok` entry.
        let bot = json!({"label": "Connected", "detail": USING_SIGN_IN_TEXT, "ready": true, "feed": true,
                         "attachmentLimit": 20971520});
        assert_eq!(statuses["grok"], bot);
        assert_eq!(statuses[format!("grok-{WORK}")], bot);
        assert!(statuses.get(format!("grok-{OTHER}")).is_none());
        assert_eq!(
            body["grokBots"],
            json!([{"id": "grok", "name": "Grok Bot"}, {"id": format!("grok-{WORK}"), "name": "Work"}])
        );
        assert_eq!(body["grokAccounts"][0]["id"], json!("default"));
        assert_eq!(body["beeper"], json!("unauthorized"));
    }

    const USING_SIGN_IN_TEXT: &str = crate::grok::service::USING_SIGN_IN;

    #[test]
    fn messages_sends_history_updates_and_accounts_are_answered_by_the_core() {
        let served = serve(world(&[], true, backend()));
        let rt = runtime();
        rt.block_on(served.world.grok.clone().probe());
        eventually(&rt, || !feed_of(&served.world.grok, MAIN).is_empty());

        let (status, messages) = rt.block_on(served.get("/api/messages/grok"));
        assert_eq!(
            (status, messages[0]["text"].clone()),
            (200, json!("Hello from Grok"))
        );
        let (status, receipt) = rt.block_on(served.post(
            "/api/messages/grok",
            "application/json",
            r#"{"text": "  Hi  "}"#,
        ));
        assert_eq!(status, 200);
        assert_eq!(receipt["queued"], json!(false));
        assert_eq!(receipt["sentMessageId"].as_str().map(str::len), Some(36));
        let sent = served
            .world
            .fake
            .seen()
            .into_iter()
            .find(|s| method(s) == "SendGrokBotUserMessage")
            .unwrap();
        assert!(sent.body.contains("\"text\":\"Hi\""));
        for bad in [r#"{"text": "   "}"#, r#"{"text": 5}"#, r#"{}"#] {
            let (status, error) =
                rt.block_on(served.post("/api/messages/grok", "application/json", bad));
            assert_eq!(
                (status, error["error"].clone()),
                (400, json!(BAD_TEXT)),
                "{bad}"
            );
        }
        let long = json!({"text": "\u{e9}".repeat(10_001)}).to_string();
        assert_eq!(
            rt.block_on(served.post("/api/messages/grok", "application/json", &long))
                .0,
            400
        );
        let (status, error) = rt.block_on(served.post(
            &format!("/api/messages/grok-{OTHER}"),
            "application/json",
            r#"{"text": "x"}"#,
        ));
        assert_eq!(
            (status, error["error"].clone()),
            (409, json!(crate::grok::service::GONE))
        );

        // An attachment still goes to Agent Hub.
        let (status, from) = rt.block_on(served.post(
            "/api/messages/grok",
            "multipart/form-data; boundary=b",
            "--b--",
        ));
        assert_eq!((status, from["from"].clone()), (200, json!("hub")));
        assert!(served.hub_saw("POST /api/messages/grok "));
        assert!(!served.hub_saw("GET /api/messages/grok "));

        let (status, page) = rt.block_on(served.get("/api/grok/history?before=10"));
        assert_eq!((status, page["more"].clone()), (200, json!(false)));
        let (status, error) = rt.block_on(served.get("/api/grok/history?before=x"));
        assert_eq!(
            (status, error["error"].clone()),
            (409, json!(crate::grok::service::BEFORE))
        );

        let (status, update) = rt.block_on(served.get("/api/grok/updates?after=-1"));
        assert_eq!(status, 200);
        assert_eq!(update["reset"], json!(true));
        assert_eq!(
            update["bots"]["grok"]["messages"][0]["text"],
            json!("Hello from Grok")
        );
        let (status, error) = rt.block_on(served.get("/api/grok/updates?after=soon"));
        assert_eq!((status, error["error"].clone()), (400, json!(BAD_CURSOR)));

        let (status, accounts) = rt.block_on(served.get("/api/grok/accounts"));
        assert_eq!(
            (status, accounts["accounts"][0]["botsCount"].clone()),
            (200, json!(2))
        );
        assert!(!served.hub_saw("GET /api/grok/"));
    }

    #[test]
    fn claimed_routes_keep_agent_hubs_request_rules() {
        let served = serve(world(&[], true, backend()));
        let rt = runtime();
        let (status, _) =
            rt.block_on(served.got(served.http.get(served.url("/api/messages/grok"))));
        assert_eq!(status, 403);
        let (status, _) = rt.block_on(
            served.got(
                served
                    .http
                    .post(served.url("/api/messages/grok"))
                    .header("cookie", format!("inbox_session={TOKEN}"))
                    .header("origin", "http://evil.example")
                    .header("content-type", "application/json")
                    .body(r#"{"text":"x"}"#),
            ),
        );
        assert_eq!(status, 403);
        let (status, _) = rt.block_on(
            served.got(
                served
                    .http
                    .get(served.url("/api/grok/accounts"))
                    .header("cookie", format!("inbox_session={TOKEN}"))
                    .header("host", "localhost"),
            ),
        );
        assert_eq!(status, 403);
        assert!(served
            .world
            .fake
            .seen()
            .iter()
            .all(|s| method(s) != "SendGrokBotUserMessage"));
    }

    #[test]
    fn a_finished_sign_in_or_account_change_in_agent_hub_checks_grok_again() {
        let served = serve(world(&[], false, backend()));
        let rt = runtime();
        rt.block_on(served.world.grok.clone().probe());
        assert_eq!(served.world.grok.roster().len(), 0);
        // Signed out, the status reply does not check again by itself.
        let (_, body) = rt.block_on(served.get("/api/status"));
        assert_eq!(body["statuses"]["grok"]["label"], json!("Sign in"));
        // Agent Hub says the sign-in linked: the core checks, and finds the bots.
        served
            .world
            .primary
            .pair
            .lock()
            .unwrap()
            .replace(crate::grok::accounts::fake::pair(&access("default"), "r"));
        let (status, linked) = rt.block_on(served.get("/api/grok/signin/status"));
        assert_eq!((status, linked), (200, json!({"state": "linked"})));
        eventually(&rt, || served.world.grok.roster().len() == 2);
        let (status, _) = rt.block_on(served.post(
            "/api/grok/accounts/acct-0123456789ab/remove",
            "application/json",
            "{}",
        ));
        assert_eq!(status, 200);
        assert!(served.hub_saw("POST /api/grok/accounts/acct-0123456789ab/remove "));
    }
}
