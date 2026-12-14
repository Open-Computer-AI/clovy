//! Slack's live socket (Socket Mode) in the core, so Clovy needs no Node for it.
//!
//! Agent Hub still owns the rest of Slack (the saved connection, history, sends and the
//! `/api/slack/updates` long poll the window reads). It starts a watch here with
//! `POST /api/core/slack/watch`, sending the app token, channel, team and actor, and reads
//! back one JSON event per line, the same lines `slack_socket.mjs` wrote:
//! `{"live":true,"reset":true}` once the socket says hello, `{"thread","ts","incoming"}` per
//! message in the chosen DM, `{"live":false}` when the socket drops (the core reopens it, 2 s
//! doubling to 60 s), and `{"live":false,"authError":true}` as the last line when Slack
//! rejects the app token. Empty lines only keep the stream alive. Closing the stream stops
//! the watch, and a new watch replaces the old one, because Slack hands each event to only
//! one of an app's sockets.

// Batch A of the Slack port (contract: docs/architecture/ports/slack.md section 7): pure
// pieces the service and routes of batch B build on. Nothing here is wired in yet.
#[allow(dead_code)]
pub mod api;
#[cfg(test)]
mod fake;
#[allow(dead_code)]
pub mod feed;
#[allow(dead_code)]
pub mod store;
#[allow(dead_code)]
pub mod wire;

use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::{select, Either};
use futures_util::{SinkExt, StreamExt};
use http_body_util::{channel::Channel, BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{HeaderValue, CACHE_CONTROL, CONTENT_TYPE, HOST};
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use crate::core::Body;

pub const WATCH_PATH: &str = "/api/core/slack/watch";
/// Slack errors that mean the app token itself no longer works: only a new token helps.
const AUTH_ERRORS: [&str; 4] = [
    "invalid_auth",
    "token_revoked",
    "not_authed",
    "account_inactive",
];
const BODY_LIMIT: usize = 4096;
const OPEN_LIMIT: usize = 64 << 10;

#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// How long the address request, the handshake and Slack's hello may take.
    pub start: Duration,
    /// A socket that says nothing for this long is replaced (half-open after sleep or NAT).
    pub silence: Duration,
    pub first_backoff: Duration,
    pub most_backoff: Duration,
    /// How often an empty line goes to Agent Hub, so a closed stream is noticed.
    pub keepalive: Duration,
}

impl Timing {
    pub fn live() -> Self {
        Self {
            start: Duration::from_secs(12),
            silence: Duration::from_secs(10 * 60),
            first_backoff: Duration::from_secs(2),
            most_backoff: Duration::from_secs(60),
            keepalive: Duration::from_secs(15),
        }
    }
}

/// Where the socket's address comes from, and which addresses are taken.
#[derive(Clone)]
pub struct Endpoints {
    pub open: String,
    pub accept: fn(&str) -> bool,
}

impl Endpoints {
    pub fn live() -> Self {
        Self {
            open: "https://slack.com/api/apps.connections.open".into(),
            accept: slack_socket_address,
        }
    }
}

/// Only `wss://` on a `*.slack.com` host, with no port or user part, as before.
pub fn slack_socket_address(address: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(address) else {
        return false;
    };
    url.scheme() == "wss"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url
            .host_str()
            .is_some_and(|host| host.ends_with(".slack.com"))
}

/// What one watch follows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watch {
    pub app: String,
    pub channel: String,
    pub team: String,
    pub actor: String,
}

impl Watch {
    pub fn from_json(body: &Value) -> Option<Self> {
        let field = |name: &str| {
            body.get(name)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty() && value.len() <= 512)
                .map(String::from)
        };
        Some(Self {
            app: field("app")?,
            channel: field("channel")?,
            team: field("team")?,
            actor: field("actor")?,
        })
    }
}

fn slack_ts(value: &str) -> bool {
    let Some((whole, fraction)) = value.split_once('.') else {
        return false;
    };
    (1..=12).contains(&whole.len())
        && fraction.len() == 6
        && whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
}

/// The event line for one Socket Mode envelope, if it is a message in the watched DM.
pub fn event(envelope: &Value, watch: &Watch) -> Option<Value> {
    if envelope.get("type").and_then(Value::as_str) != Some("events_api")
        || envelope.pointer("/payload/team_id").and_then(Value::as_str) != Some(&watch.team)
    {
        return None;
    }
    let event = envelope.pointer("/payload/event")?;
    if event.get("type").and_then(Value::as_str) != Some("message")
        || event.get("channel").and_then(Value::as_str) != Some(&watch.channel)
    {
        return None;
    }
    let present = |name: &str| event.get(name).filter(|value| !value.is_null());
    let message = present("message")
        .or_else(|| present("previous_message"))
        .unwrap_or(event);
    let ts = message
        .get("ts")
        .and_then(Value::as_str)
        .filter(|ts| slack_ts(ts))?;
    let thread = match message.get("thread_ts") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => ts,
        Some(Value::String(root)) if root.is_empty() => ts,
        Some(Value::String(root)) => root.as_str(),
        Some(_) => return None,
    };
    if !slack_ts(thread) {
        return None;
    }
    let subtype = event.get("subtype").and_then(Value::as_str).unwrap_or("");
    let from_actor = message.get("user").and_then(Value::as_str) == Some(&watch.actor);
    let incoming = !from_actor && (subtype.is_empty() || subtype == "bot_message");
    Some(json!({ "thread": thread, "ts": ts, "incoming": incoming }))
}

enum Opened {
    Address(String),
    /// Slack rejected the app token.
    Auth,
    Failed,
}

/// `apps.connections.open`: the socket's one-time address.
async fn open_address(
    http: &reqwest::Client,
    endpoints: &Endpoints,
    timing: &Timing,
    watch: &Watch,
) -> Opened {
    let sent = http
        .post(&endpoints.open)
        .bearer_auth(&watch.app)
        .timeout(timing.start)
        .send()
        .await;
    let Ok(response) = sent else {
        return Opened::Failed;
    };
    let Ok(body) = crate::dot::accounts::read_limited(response, OPEN_LIMIT).await else {
        return Opened::Failed;
    };
    let info: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if info.get("ok").and_then(Value::as_bool) != Some(true) {
        let error = info.get("error").and_then(Value::as_str).unwrap_or("");
        return if AUTH_ERRORS.contains(&error) {
            Opened::Auth
        } else {
            Opened::Failed
        };
    }
    match info.get("url").and_then(Value::as_str) {
        Some(address) if (endpoints.accept)(address) => Opened::Address(address.into()),
        _ => Opened::Failed,
    }
}

/// One socket's life. True when Slack said hello. False from `send` means no one listens.
async fn socket(
    address: &str,
    watch: &Watch,
    timing: &Timing,
    send: &mpsc::Sender<Value>,
) -> Result<bool, ()> {
    let opened = Instant::now();
    let connect = async {
        let stream = crate::dot::live::open(address).await?;
        tokio_tungstenite::client_async(address, stream).await.ok()
    };
    let Ok(Some((mut ws, _))) = tokio::time::timeout(timing.start, connect).await else {
        return Ok(false);
    };
    let mut connected = false;
    let mut heard = opened;
    loop {
        let deadline = if connected {
            heard + timing.silence
        } else {
            (opened + timing.start).min(heard + timing.silence)
        };
        let frame = match tokio::time::timeout_at(deadline, ws.next()).await {
            Err(_) => break,
            Ok(Some(Ok(Message::Text(text)))) => text,
            Ok(Some(Ok(Message::Close(_)))) | Ok(Some(Err(_))) | Ok(None) => break,
            Ok(Some(Ok(_))) => continue,
        };
        heard = Instant::now();
        let Ok(envelope) = serde_json::from_str::<Value>(frame.as_str()) else {
            continue;
        };
        if let Some(id) = envelope.get("envelope_id").filter(|id| truthy(id)) {
            let ack = json!({ "envelope_id": id }).to_string();
            if ws.send(Message::Text(ack.into())).await.is_err() {
                break;
            }
        }
        match envelope.get("type").and_then(Value::as_str) {
            Some("hello") => {
                connected = true;
                if send
                    .send(json!({"live": true, "reset": true}))
                    .await
                    .is_err()
                {
                    return Err(());
                }
            }
            Some("disconnect") => break,
            _ => {}
        }
        if let Some(line) = event(&envelope, watch) {
            if send.send(line).await.is_err() {
                return Err(());
            }
        }
    }
    let _ = ws.close(None).await;
    Ok(connected)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::String(text) => !text.is_empty(),
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        _ => true,
    }
}

/// Follows `watch` until Slack rejects the app token or no one listens on `send`.
pub async fn run(
    http: reqwest::Client,
    endpoints: Endpoints,
    timing: Timing,
    watch: Watch,
    send: mpsc::Sender<Value>,
) {
    let mut backoff = timing.first_backoff;
    loop {
        match open_address(&http, &endpoints, &timing, &watch).await {
            Opened::Auth => {
                let _ = send.send(json!({"live": false, "authError": true})).await;
                return;
            }
            Opened::Failed => {}
            Opened::Address(address) => match socket(&address, &watch, &timing, &send).await {
                Err(()) => return,
                Ok(true) => backoff = timing.first_backoff,
                Ok(false) => {}
            },
        }
        if send.send(json!({"live": false})).await.is_err() {
            return;
        }
        let closed = {
            let wait = pin!(tokio::time::sleep(backoff));
            let gone = pin!(send.closed());
            matches!(select(wait, gone).await, Either::Right(_))
        };
        if closed {
            return;
        }
        backoff = (backoff * 2).min(timing.most_backoff);
    }
}

/// The core's Slack route: one watch at a time, for Agent Hub only.
pub struct SlackCore {
    http: reqwest::Client,
    endpoints: Endpoints,
    timing: Timing,
    native_key: Option<String>,
    current: Mutex<Vec<AbortHandle>>,
}

impl SlackCore {
    pub fn new(
        http: reqwest::Client,
        endpoints: Endpoints,
        timing: Timing,
        native_key: Option<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            http,
            endpoints,
            timing,
            native_key: native_key.filter(|key| !key.is_empty()),
            current: Mutex::new(Vec::new()),
        })
    }

    /// A route that refuses every watch, for tests of the rest of the core.
    #[cfg(test)]
    pub fn idle() -> Arc<Self> {
        Self::new(
            crate::grok::wire::test_client(),
            Endpoints::live(),
            Timing::live(),
            None,
        )
    }

    pub fn claims(method: &Method, path: &str) -> bool {
        method == Method::POST && path == WATCH_PATH
    }

    /// `POST /api/core/slack/watch`: the loopback Host, the process secret, then the watch.
    pub async fn answer(&self, request: Request<Incoming>, public: u16) -> Response<Body> {
        let host = format!("127.0.0.1:{public}");
        if request.headers().get(HOST).and_then(|h| h.to_str().ok()) != Some(host.as_str()) {
            return refusal(StatusCode::FORBIDDEN, "Open Clovy from its loopback URL.");
        }
        let given = request
            .headers()
            .get("x-mossline-native")
            .and_then(|key| key.to_str().ok())
            .unwrap_or("");
        if !self
            .native_key
            .as_deref()
            .is_some_and(|key| same(key, given))
        {
            return refusal(
                StatusCode::FORBIDDEN,
                "Only Clovy's local service may watch Slack.",
            );
        }
        let watch = match Limited::new(request.into_body(), BODY_LIMIT)
            .collect()
            .await
        {
            Ok(body) => serde_json::from_slice::<Value>(&body.to_bytes())
                .ok()
                .and_then(|body| Watch::from_json(&body)),
            Err(_) => None,
        };
        let Some(watch) = watch else {
            return refusal(
                StatusCode::BAD_REQUEST,
                "Send the Slack app token, channel, team and actor.",
            );
        };
        self.start(watch)
    }

    fn start(&self, watch: Watch) -> Response<Body> {
        let (tx, mut rx) = mpsc::channel::<Value>(32);
        let watcher = tokio::spawn(run(
            self.http.clone(),
            self.endpoints.clone(),
            self.timing,
            watch,
            tx,
        ));
        let stop_watcher = watcher.abort_handle();
        let (mut sender, body) = Channel::<Bytes>::new(8);
        let keepalive = self.timing.keepalive;
        let writer = tokio::spawn(async move {
            loop {
                let line = match tokio::time::timeout(keepalive, rx.recv()).await {
                    Ok(Some(event)) => format!("{event}\n"),
                    Ok(None) => return,
                    Err(_) => "\n".into(),
                };
                if sender.send_data(Bytes::from(line)).await.is_err() {
                    stop_watcher.abort();
                    return;
                }
            }
        });
        let previous = {
            let mut current = self.current.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(
                &mut *current,
                vec![watcher.abort_handle(), writer.abort_handle()],
            )
        };
        for task in previous {
            task.abort();
        }
        let mut response = Response::new(body.map_err(|never| match never {}).boxed());
        let headers = response.headers_mut();
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
        );
        headers.insert(
            CACHE_CONTROL,
            HeaderValue::from_static("no-cache, no-store"),
        );
        response
    }
}

impl Drop for SlackCore {
    fn drop(&mut self) {
        let current = self.current.get_mut().unwrap_or_else(|e| e.into_inner());
        for task in current.drain(..) {
            task.abort();
        }
    }
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |diff, (x, y)| diff | (x ^ y))
            == 0
}

fn refusal(status: StatusCode, error: &str) -> Response<Body> {
    let body = json!({ "error": error }).to_string();
    let mut response = Response::new(
        Full::new(Bytes::from(body))
            .map_err(|never| match never {})
            .boxed(),
    );
    *response.status_mut() = status;
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dot::fake::{Fake, Reply};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn watch() -> Watch {
        Watch {
            app: "xapp-test".into(),
            channel: "D0123456789".into(),
            team: "T1".into(),
            actor: "U1".into(),
        }
    }

    fn envelope(event: Value) -> Value {
        json!({"type": "events_api", "envelope_id": "e-1",
               "payload": {"team_id": "T1", "event": event}})
    }

    #[test]
    fn it_keeps_only_messages_in_the_watched_dm() {
        let w = watch();
        let reply = json!({"type": "message", "channel": "D0123456789", "user": "U2",
                           "ts": "1700000000.000200", "thread_ts": "1700000000.000100"});
        assert_eq!(
            event(&envelope(reply.clone()), &w),
            Some(
                json!({"thread": "1700000000.000100", "ts": "1700000000.000200", "incoming": true})
            )
        );
        // A root message is its own thread; the actor's own messages are not incoming.
        let own = json!({"type": "message", "channel": "D0123456789", "user": "U1",
                         "ts": "1700000000.000300"});
        assert_eq!(
            event(&envelope(own), &w),
            Some(
                json!({"thread": "1700000000.000300", "ts": "1700000000.000300", "incoming": false})
            )
        );
        // Edits and deletes carry the message inside; only bot messages count as incoming then.
        let edit = json!({"type": "message", "subtype": "message_changed", "channel": "D0123456789",
                          "message": {"user": "U2", "ts": "1700000000.000400", "thread_ts": ""}});
        assert_eq!(
            event(&envelope(edit), &w),
            Some(
                json!({"thread": "1700000000.000400", "ts": "1700000000.000400", "incoming": false})
            )
        );
        let deleted = json!({"type": "message", "subtype": "message_deleted", "channel": "D0123456789",
                             "message": null,
                             "previous_message": {"user": "U2", "ts": "1700000000.000500"}});
        assert_eq!(
            event(&envelope(deleted), &w).unwrap()["ts"],
            "1700000000.000500"
        );
        let bot = json!({"type": "message", "subtype": "bot_message", "channel": "D0123456789",
                         "bot_id": "B1", "ts": "1700000000.000600"});
        assert_eq!(event(&envelope(bot), &w).unwrap()["incoming"], true);
        // Anything else is dropped.
        let other_channel =
            json!({"type": "message", "channel": "D999999999", "ts": "1700000000.000700"});
        assert_eq!(event(&envelope(other_channel), &w), None);
        let mut other_team = envelope(reply.clone());
        other_team["payload"]["team_id"] = json!("T2");
        assert_eq!(event(&other_team, &w), None);
        let mut not_events = envelope(reply);
        not_events["type"] = json!("slash_commands");
        assert_eq!(event(&not_events, &w), None);
        for ts in ["1700000000.0001", "x.000100", "1234567890123.000100", ""] {
            let bad = json!({"type": "message", "channel": "D0123456789", "ts": ts});
            assert_eq!(event(&envelope(bad), &w), None, "{ts}");
        }
        let bad_root = json!({"type": "message", "channel": "D0123456789",
                              "ts": "1700000000.000800", "thread_ts": "nope"});
        assert_eq!(event(&envelope(bad_root), &w), None);
        let reaction =
            json!({"type": "reaction_added", "channel": "D0123456789", "ts": "1700000000.000900"});
        assert_eq!(event(&envelope(reaction), &w), None);
    }

    #[test]
    fn only_slack_wss_addresses_are_taken() {
        assert!(slack_socket_address(
            "wss://wss-primary.slack.com/link/?ticket=t&app_id=A"
        ));
        for bad in [
            "ws://wss-primary.slack.com/link/",
            "wss://wss-primary.slack.com:8443/link/",
            "wss://user:pw@wss-primary.slack.com/link/",
            "wss://slack.com.example.org/link/",
            "wss://evil.example/link/?x=.slack.com",
            "not a url",
        ] {
            assert!(!slack_socket_address(bad), "{bad}");
        }
        assert_eq!(
            Watch::from_json(
                &json!({"app": "a", "channel": "D1", "team": "T", "actor": "U", "user": "x"})
            ),
            Some(Watch {
                app: "a".into(),
                channel: "D1".into(),
                team: "T".into(),
                actor: "U".into()
            })
        );
        assert_eq!(
            Watch::from_json(&json!({"app": "a", "channel": "D1", "team": "T"})),
            None
        );
        assert_eq!(
            Watch::from_json(&json!({"app": "", "channel": "D1", "team": "T", "actor": "U"})),
            None
        );
    }

    /// A Socket Mode server on 127.0.0.1: per connection it sends `script` (one frame per
    /// item, `"close"` closes, `"wait"` keeps the socket open), and keeps what it receives.
    struct FakeSocket {
        url: String,
        received: Arc<Mutex<Vec<String>>>,
        connections: Arc<AtomicUsize>,
        closed: Arc<AtomicUsize>,
    }

    impl FakeSocket {
        async fn start(script: Vec<Value>) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://{}/link/?ticket=t", listener.local_addr().unwrap());
            let received = Arc::new(Mutex::new(Vec::new()));
            let connections = Arc::new(AtomicUsize::new(0));
            let closed = Arc::new(AtomicUsize::new(0));
            let (log, count, ended) = (received.clone(), connections.clone(), closed.clone());
            tokio::spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        return;
                    };
                    count.fetch_add(1, Ordering::SeqCst);
                    let (log, script, ended) = (log.clone(), script.clone(), ended.clone());
                    tokio::spawn(async move {
                        let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                            return;
                        };
                        let mut open = true;
                        for frame in &script {
                            if frame == "close" {
                                let _ = ws.close(None).await;
                                open = false;
                                break;
                            }
                            let _ = ws.send(Message::Text(frame.to_string().into())).await;
                        }
                        if open {
                            while let Some(Ok(frame)) = ws.next().await {
                                if let Message::Text(text) = frame {
                                    log.lock().unwrap().push(text.as_str().to_string());
                                }
                            }
                        } else {
                            while let Some(Ok(Message::Text(text))) = ws.next().await {
                                log.lock().unwrap().push(text.as_str().to_string());
                            }
                        }
                        ended.fetch_add(1, Ordering::SeqCst);
                    });
                }
            });
            Self {
                url,
                received,
                connections,
                closed,
            }
        }
    }

    fn slack_api(answer: Value) -> Fake {
        Fake::new(move |_| Reply::json(200, answer.clone()))
    }

    fn endpoints(fake: &Fake) -> Endpoints {
        Endpoints {
            open: format!("{}/api/apps.connections.open", fake.origin),
            accept: |address| address.starts_with("ws://127.0.0.1:"),
        }
    }

    fn fast() -> Timing {
        Timing {
            start: Duration::from_secs(5),
            silence: Duration::from_secs(5),
            first_backoff: Duration::from_millis(20),
            most_backoff: Duration::from_millis(200),
            keepalive: Duration::from_millis(100),
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
    }

    async fn next(rx: &mut mpsc::Receiver<Value>) -> Value {
        tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("no event")
            .expect("watch ended")
    }

    async fn eventually(check: impl Fn() -> bool, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !check() {
            assert!(Instant::now() < deadline, "never: {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[test]
    fn it_acks_each_envelope_and_passes_the_dms_messages_on() {
        runtime().block_on(async {
            let message = envelope(
                json!({"type": "message", "channel": "D0123456789", "user": "U2",
                                          "ts": "1700000000.000200"}),
            );
            let elsewhere = json!({"type": "events_api", "envelope_id": "e-2",
                                   "payload": {"team_id": "T1", "event": {"type": "message",
                                   "channel": "D999999999", "ts": "1700000000.000300"}}});
            let server = FakeSocket::start(vec![
                json!({"type": "hello", "num_connections": 1}),
                elsewhere,
                message,
                json!({"type": "disconnect", "reason": "refresh_requested"}),
            ])
            .await;
            let api = slack_api(json!({"ok": true, "url": server.url}));
            let (tx, mut rx) = mpsc::channel(32);
            let task = tokio::spawn(run(
                crate::grok::wire::test_client(),
                endpoints(&api),
                fast(),
                watch(),
                tx,
            ));
            assert_eq!(next(&mut rx).await, json!({"live": true, "reset": true}));
            assert_eq!(
                next(&mut rx).await,
                json!({"thread": "1700000000.000200", "ts": "1700000000.000200", "incoming": true})
            );
            // Slack asks for a refresh: the socket closes and a new one opens.
            assert_eq!(next(&mut rx).await, json!({"live": false}));
            assert_eq!(next(&mut rx).await, json!({"live": true, "reset": true}));
            assert!(server.connections.load(Ordering::SeqCst) >= 2);
            let acks = server.received.lock().unwrap().clone();
            assert!(
                acks.contains(&json!({"envelope_id": "e-1"}).to_string()),
                "{acks:?}"
            );
            assert!(
                acks.contains(&json!({"envelope_id": "e-2"}).to_string()),
                "{acks:?}"
            );
            let seen = api.seen();
            assert_eq!(seen[0].method, "POST");
            assert_eq!(seen[0].path(), "/api/apps.connections.open");
            assert_eq!(seen[0].header("authorization"), Some("Bearer xapp-test"));
            // Dropping the listener ends the watch.
            drop(rx);
            tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .unwrap()
                .unwrap();
        });
    }

    #[test]
    fn a_rejected_app_token_stops_the_watch() {
        runtime().block_on(async {
            for error in AUTH_ERRORS {
                let api = slack_api(json!({"ok": false, "error": error}));
                let (tx, mut rx) = mpsc::channel(32);
                let task = tokio::spawn(run(
                    crate::grok::wire::test_client(),
                    endpoints(&api),
                    fast(),
                    watch(),
                    tx,
                ));
                assert_eq!(
                    next(&mut rx).await,
                    json!({"live": false, "authError": true})
                );
                assert!(rx.recv().await.is_none(), "{error}: the watch went on");
                task.await.unwrap();
                assert_eq!(api.seen().len(), 1);
            }
        });
    }

    #[test]
    fn other_failures_back_off_and_retry() {
        runtime().block_on(async {
            let api = slack_api(json!({"ok": false, "error": "ratelimited"}));
            let (tx, mut rx) = mpsc::channel(32);
            let started = Instant::now();
            let _task = tokio::spawn(run(
                crate::grok::wire::test_client(),
                endpoints(&api),
                fast(),
                watch(),
                tx,
            ));
            for _ in 0..4 {
                assert_eq!(next(&mut rx).await, json!({"live": false}));
            }
            // 20 + 40 + 80 ms of backoff at least between the four tries.
            assert!(started.elapsed() >= Duration::from_millis(140));
            assert!(api.seen().len() >= 4);
            // An address outside Slack is refused like a failure.
            let api = slack_api(json!({"ok": true, "url": "wss://evil.example/link"}));
            let (tx, mut rx) = mpsc::channel(32);
            let _task = tokio::spawn(run(
                crate::grok::wire::test_client(),
                Endpoints {
                    open: format!("{}/api/apps.connections.open", api.origin),
                    accept: slack_socket_address,
                },
                fast(),
                watch(),
                tx,
            ));
            assert_eq!(next(&mut rx).await, json!({"live": false}));
        });
    }

    #[test]
    fn a_silent_socket_is_replaced() {
        runtime().block_on(async {
            let server = FakeSocket::start(vec![json!({"type": "hello"})]).await;
            let api = slack_api(json!({"ok": true, "url": server.url}));
            let mut timing = fast();
            timing.silence = Duration::from_millis(200);
            let (tx, mut rx) = mpsc::channel(32);
            let _task = tokio::spawn(run(
                crate::grok::wire::test_client(),
                endpoints(&api),
                timing,
                watch(),
                tx,
            ));
            assert_eq!(next(&mut rx).await, json!({"live": true, "reset": true}));
            assert_eq!(next(&mut rx).await, json!({"live": false}));
            assert_eq!(next(&mut rx).await, json!({"live": true, "reset": true}));
            assert!(server.closed.load(Ordering::SeqCst) >= 1);
            // A socket that never says hello is given up on after the start time.
            let server = FakeSocket::start(Vec::new()).await;
            let api = slack_api(json!({"ok": true, "url": server.url}));
            let mut timing = fast();
            timing.start = Duration::from_millis(200);
            let (tx, mut rx) = mpsc::channel(32);
            let _task = tokio::spawn(run(
                crate::grok::wire::test_client(),
                endpoints(&api),
                timing,
                watch(),
                tx,
            ));
            assert_eq!(next(&mut rx).await, json!({"live": false}));
        });
    }

    /// Serves `slack` on a loopback port the way the core does, for the route tests.
    fn serve(slack: Arc<SlackCore>, rt: &tokio::runtime::Runtime) -> u16 {
        let listener = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        rt.spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let slack = slack.clone();
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(move |request| {
                        let slack = slack.clone();
                        async move {
                            Ok::<_, std::convert::Infallible>(slack.answer(request, port).await)
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        port
    }

    fn post(port: u16, host: &str, key: Option<&str>, body: &str) -> std::net::TcpStream {
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let key = key
            .map(|k| format!("X-Mossline-Native: {k}\r\n"))
            .unwrap_or_default();
        write!(
            stream,
            "POST {WATCH_PATH} HTTP/1.1\r\nHost: {host}\r\n{key}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        stream
    }

    fn status(stream: std::net::TcpStream) -> String {
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        line
    }

    const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn the_route_takes_only_agent_hubs_watch_and_streams_its_lines() {
        let rt = runtime();
        let server = rt.block_on(FakeSocket::start(vec![
            json!({"type": "hello"}),
            envelope(
                json!({"type": "message", "channel": "D0123456789", "user": "U1",
                            "ts": "1700000000.000200"}),
            ),
        ]));
        let api = slack_api(json!({"ok": true, "url": server.url}));
        let slack = SlackCore::new(
            crate::grok::wire::test_client(),
            endpoints(&api),
            fast(),
            Some(KEY.into()),
        );
        let port = serve(slack, &rt);
        let host = format!("127.0.0.1:{port}");
        let body =
            json!({"app": "xapp-test", "channel": "D0123456789", "team": "T1", "actor": "U1"})
                .to_string();
        assert!(status(post(port, "evil.example", Some(KEY), &body)).contains(" 403 "));
        assert!(status(post(port, &host, None, &body)).contains(" 403 "));
        assert!(status(post(port, &host, Some(&KEY.replace('0', "1")), &body)).contains(" 403 "));
        assert!(status(post(port, &host, Some(KEY), "{\"app\":\"x\"}")).contains(" 400 "));
        assert!(status(post(port, &host, Some(KEY), "not json")).contains(" 400 "));
        assert!(api.seen().is_empty(), "a refused watch reached Slack");

        let mut first = post(port, &host, Some(KEY), &body);
        let mut seen = String::new();
        let mut buffer = [0u8; 1024];
        while !seen.contains("1700000000.000200") {
            let read = first.read(&mut buffer).expect("timed out");
            assert!(read > 0, "closed early: {seen}");
            seen.push_str(&String::from_utf8_lossy(&buffer[..read]));
        }
        assert!(seen.starts_with("HTTP/1.1 200"), "{seen}");
        assert!(seen.contains("application/x-ndjson"), "{seen}");
        assert!(seen.contains(r#"{"live":true,"reset":true}"#), "{seen}");
        assert!(seen.contains(r#""incoming":false"#), "{seen}");

        // A second watch replaces the first: the first stream ends and its socket closes.
        let mut second = post(port, &host, Some(KEY), &body);
        // The chunked body ends with its last, empty chunk.
        while !seen.ends_with("0\r\n\r\n") {
            let read = first
                .read(&mut buffer)
                .expect("the first stream did not end");
            assert!(read > 0, "closed without ending the body: {seen}");
            seen.push_str(&String::from_utf8_lossy(&buffer[..read]));
        }
        rt.block_on(eventually(
            || server.connections.load(Ordering::SeqCst) == 2,
            "second socket",
        ));
        rt.block_on(eventually(
            || server.closed.load(Ordering::SeqCst) >= 1,
            "first socket closed",
        ));
        // Hanging up stops the watch at the next keepalive.
        let mut head = [0u8; 64];
        let _ = second.read(&mut head).unwrap();
        drop(second);
        rt.block_on(eventually(
            || server.closed.load(Ordering::SeqCst) >= 2,
            "second socket closed",
        ));
    }
}
