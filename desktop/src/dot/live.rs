//! One ChatGPT websocket per signed-in account, the way ChatGPT's own clients learn that a
//! Dot room changed: `GET /celsius/ws/user` names the socket, the client subscribes to
//! `calpico-chatgpt-messaging`, and the server pushes a signal per change. A signal only says
//! what changed; the messages themselves are read from the messages endpoint.
//!
//! The socket carries no credential of its own (ChatGPT embeds it in the address), so it is
//! fetched again after every failure. Nothing here imitates ChatGPT's anti-abuse checks.

use std::future::Future;
use std::pin::{pin, Pin};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_util::future::{select, Either};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use super::accounts::AccountError;
use super::chatgpt::{ChatGpt, Error};

pub const TOPIC: &str = "calpico-chatgpt-messaging";

pub type Dialing = Pin<Box<dyn Future<Output = Result<String, Error>> + Send>>;

/// Where an account's socket is: [`ChatGpt::ws_url`] in the app, a fake in tests.
pub trait Dial: Send + Sync {
    fn url(&self, login: &str) -> Dialing;
}

/// Dials with the account's own ChatGPT client.
pub struct ChatGptDial(pub Arc<dyn Fn(&str) -> ChatGpt + Send + Sync>);

impl Dial for ChatGptDial {
    fn url(&self, login: &str) -> Dialing {
        let client = (self.0)(login);
        Box::pin(async move { client.ws_url().await })
    }
}

/// What a push says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signal {
    /// A message in `room` was added or changed.
    Changed { room: String },
    /// Someone is responding in `room` (`typing` false: they stopped). `source` is the
    /// account user the heartbeat names, when it names one.
    Typing {
        room: String,
        typing: bool,
        source: Option<String>,
    },
    /// Anything of this account's may have changed: the socket (re)opened, or it is down and
    /// this is the slow poll that stands in for it.
    Resync,
}

/// Who hears an account's signals.
pub trait Sink: Send + Sync {
    fn signal(&self, login: &str, signal: Signal);
    /// The socket is open (`true`) or closed.
    fn connected(&self, login: &str, up: bool);
    /// The sign-in ended: only a new sign-in brings the socket back.
    fn signed_out(&self, login: &str);
}

#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// How often a ping goes out.
    pub ping: Duration,
    /// A socket silent this long (pongs count) is replaced.
    pub silence: Duration,
    /// How long the subscribe reply may take.
    pub handshake: Duration,
    pub first_backoff: Duration,
    pub most_backoff: Duration,
    /// While the socket is down, a [`Signal::Resync`] this often keeps the chat current.
    pub poll_while_down: Duration,
    /// A socket that lasted this long starts the backoff over.
    pub healthy: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            ping: Duration::from_secs(30),
            silence: Duration::from_secs(75),
            handshake: Duration::from_secs(15),
            first_backoff: Duration::from_secs(1),
            most_backoff: Duration::from_secs(60),
            poll_while_down: Duration::from_secs(30),
            healthy: Duration::from_secs(60),
        }
    }
}

/// A running socket. Stopping (or dropping) it closes the socket for good.
pub struct Live {
    stop: tokio::sync::watch::Sender<bool>,
}

impl Live {
    pub fn stop(&self) {
        let _ = self.stop.send(true);
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Starts `login`'s socket on the current runtime.
pub fn spawn(login: &str, dial: Arc<dyn Dial>, sink: Arc<dyn Sink>, timing: Timing) -> Live {
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let login = login.to_string();
    tokio::spawn(async move { run(login, dial, sink, timing, stopped).await });
    Live { stop }
}

async fn run(
    login: String,
    dial: Arc<dyn Dial>,
    sink: Arc<dyn Sink>,
    timing: Timing,
    mut stopped: tokio::sync::watch::Receiver<bool>,
) {
    let mut backoff = timing.first_backoff;
    loop {
        if *stopped.borrow() {
            return;
        }
        let wait = match dial.url(&login).await {
            Err(Error::SignIn(AccountError::NeedsSignIn)) => {
                sink.signed_out(&login);
                timing.most_backoff
            }
            Err(_) => backoff,
            Ok(url) => {
                let opened = Instant::now();
                let outcome = socket(&login, &url, sink.as_ref(), &timing, &mut stopped).await;
                sink.connected(&login, false);
                if outcome == Ended::Stopped {
                    return;
                }
                if opened.elapsed() >= timing.healthy {
                    backoff = timing.first_backoff;
                }
                backoff
            }
        };
        if !pause(&login, wait, sink.as_ref(), &timing, &mut stopped).await {
            return;
        }
        backoff = (backoff * 2).min(timing.most_backoff);
    }
}

/// Waits `wait`, sending a [`Signal::Resync`] every `poll_while_down`. False when stopped.
async fn pause(
    login: &str,
    wait: Duration,
    sink: &dyn Sink,
    timing: &Timing,
    stopped: &mut tokio::sync::watch::Receiver<bool>,
) -> bool {
    let until = Instant::now() + wait;
    let mut poll = Instant::now() + timing.poll_while_down;
    loop {
        let now = Instant::now();
        if now >= until {
            return !*stopped.borrow();
        }
        let next = until.min(poll);
        let woke = {
            let sleep = pin!(tokio::time::sleep_until(next));
            let stop = pin!(stopped.changed());
            matches!(select(sleep, stop).await, Either::Right(_))
        };
        if woke || *stopped.borrow() {
            return false;
        }
        if Instant::now() >= poll {
            sink.signal(login, Signal::Resync);
            poll = Instant::now() + timing.poll_while_down;
        }
    }
}

enum Waited<T> {
    Quiet,
    Stopped,
    Frame(T),
}

#[derive(Debug, PartialEq, Eq)]
enum Ended {
    Stopped,
    Failed,
}

pub(crate) trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

fn tls() -> Option<Arc<rustls::ClientConfig>> {
    static CONFIG: OnceLock<Option<Arc<rustls::ClientConfig>>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            use rustls_platform_verifier::ConfigVerifierExt;
            super::accounts::install_provider();
            rustls::ClientConfig::with_platform_verifier()
                .ok()
                .map(Arc::new)
        })
        .clone()
}

/// A TCP (and for `wss://`, TLS) stream to `url`'s host. Plain `ws://` only in tests.
pub(crate) async fn open(url: &str) -> Option<Box<dyn Io>> {
    let (secure, rest) = match url.strip_prefix("wss://") {
        Some(rest) => (true, rest),
        None if cfg!(test) => (false, url.strip_prefix("ws://")?),
        None => return None,
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, port.parse::<u16>().ok()?),
        None => (authority, if secure { 443 } else { 80 }),
    };
    if host.is_empty() {
        return None;
    }
    let connect = tokio::net::TcpStream::connect((host, port));
    let tcp = tokio::time::timeout(Duration::from_secs(15), connect)
        .await
        .ok()?
        .ok()?;
    if !secure {
        return Some(Box::new(tcp));
    }
    let name = rustls::pki_types::ServerName::try_from(host.to_string()).ok()?;
    let connector = tokio_rustls::TlsConnector::from(tls()?);
    let stream = tokio::time::timeout(Duration::from_secs(15), connector.connect(name, tcp))
        .await
        .ok()?
        .ok()?;
    Some(Box::new(stream))
}

/// The commands that open a session: connect in the background, then subscribe.
pub fn hello() -> String {
    json!([
        {"id": 1, "command": {"type": "connect", "presence": {"type": "presence", "state": "background"}}},
        {"id": 2, "command": {"type": "subscribe", "topic_id": TOPIC}}
    ])
    .to_string()
}

/// One socket's life: open, subscribe, then pass signals on until it fails or is stopped.
async fn socket(
    login: &str,
    url: &str,
    sink: &dyn Sink,
    timing: &Timing,
    stopped: &mut tokio::sync::watch::Receiver<bool>,
) -> Ended {
    let Some(stream) = open(url).await else {
        return Ended::Failed;
    };
    let handshake = tokio_tungstenite::client_async(url, stream);
    let Ok(Ok((mut ws, _))) = tokio::time::timeout(timing.handshake, handshake).await else {
        return Ended::Failed;
    };
    if ws.send(Message::Text(hello().into())).await.is_err() {
        return Ended::Failed;
    }
    let mut subscribed = false;
    let mut heard = Instant::now();
    let mut ping_at = Instant::now() + timing.ping;
    let opened = Instant::now();
    loop {
        let deadline = if subscribed {
            ping_at
        } else {
            opened + timing.handshake
        };
        let waited = {
            let next = pin!(ws.next());
            let stop = pin!(stopped.changed());
            match tokio::time::timeout_at(deadline, select(next, stop)).await {
                Err(_) => Waited::Quiet,
                Ok(Either::Right(_)) => Waited::Stopped,
                Ok(Either::Left((frame, _))) => Waited::Frame(frame),
            }
        };
        let frame = match waited {
            Waited::Stopped => {
                let _ = ws.close(None).await;
                return Ended::Stopped;
            }
            Waited::Frame(frame) => Some(frame),
            Waited::Quiet => None,
        };
        let Some(frame) = frame else {
            if !subscribed || heard.elapsed() >= timing.silence {
                return Ended::Failed;
            }
            if ws.send(Message::Ping(Vec::new().into())).await.is_err() {
                return Ended::Failed;
            }
            ping_at = Instant::now() + timing.ping;
            continue;
        };
        let text = match frame {
            Some(Ok(Message::Text(text))) => text.as_str().to_string(),
            Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return Ended::Failed,
            Some(Ok(_)) => {
                heard = Instant::now();
                continue;
            }
        };
        heard = Instant::now();
        let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if !subscribed && subscribe_reply(&parsed) {
            subscribed = true;
            ping_at = Instant::now() + timing.ping;
            sink.connected(login, true);
            sink.signal(login, Signal::Resync);
        }
        for signal in signals(&parsed) {
            sink.signal(login, signal);
        }
    }
}

fn frames(parsed: &Value) -> Vec<&Value> {
    match parsed {
        Value::Array(items) => items.iter().collect(),
        Value::Object(_) => vec![parsed],
        _ => Vec::new(),
    }
}

/// Whether a frame confirms the subscription.
fn subscribe_reply(parsed: &Value) -> bool {
    frames(parsed).iter().any(|item| {
        item.pointer("/reply/type").and_then(Value::as_str) == Some("subscribe")
            && item.pointer("/reply/topic_id").and_then(Value::as_str) == Some(TOPIC)
    })
}

/// The signals in one frame.
pub fn signals(parsed: &Value) -> Vec<Signal> {
    let mut found = Vec::new();
    for item in frames(parsed) {
        if item.get("type").and_then(Value::as_str) != Some("message")
            || item.get("topic_id").and_then(Value::as_str) != Some(TOPIC)
        {
            continue;
        }
        let Some(payload) = item.get("payload") else {
            continue;
        };
        let inner = payload.get("payload").unwrap_or(&Value::Null);
        let room = inner
            .get("room_id")
            .or_else(|| inner.pointer("/room/id"))
            .and_then(Value::as_str)
            .filter(|room| !room.is_empty());
        let Some(room) = room.map(String::from) else {
            continue;
        };
        match payload.get("type").and_then(Value::as_str) {
            Some("calpico-message-add" | "calpico-message-update") => {
                found.push(Signal::Changed { room })
            }
            Some("calpico-is-responding-heartbeat") => found.push(Signal::Typing {
                room,
                typing: inner.get("typing").and_then(Value::as_bool).unwrap_or(true),
                source: inner
                    .pointer("/source/account_user_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
            }),
            _ => {}
        }
    }
    found
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    /// Everything a sink heard.
    #[derive(Default)]
    pub struct Heard(pub Mutex<Vec<String>>);

    impl Sink for Heard {
        fn signal(&self, login: &str, signal: Signal) {
            self.0.lock().unwrap().push(format!("{login} {signal:?}"));
        }
        fn connected(&self, login: &str, up: bool) {
            self.0.lock().unwrap().push(format!("{login} up={up}"));
        }
        fn signed_out(&self, login: &str) {
            self.0.lock().unwrap().push(format!("{login} signed out"));
        }
    }

    impl Heard {
        pub fn lines(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }

    /// A websocket server on 127.0.0.1: it answers the subscribe, then sends each of
    /// `pushes` and keeps the socket open. Every text it receives is kept.
    pub struct FakeSocket {
        pub url: String,
        pub received: Arc<Mutex<Vec<String>>>,
        pub connections: Arc<AtomicUsize>,
    }

    impl FakeSocket {
        pub async fn start(pushes: Vec<Value>, close_after: bool) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://{}/socket?ticket=t", listener.local_addr().unwrap());
            let received = Arc::new(Mutex::new(Vec::new()));
            let connections = Arc::new(AtomicUsize::new(0));
            let (log, count) = (received.clone(), connections.clone());
            tokio::spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        return;
                    };
                    count.fetch_add(1, Ordering::SeqCst);
                    let (log, pushes) = (log.clone(), pushes.clone());
                    tokio::spawn(async move {
                        let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                            return;
                        };
                        while let Some(Ok(frame)) = ws.next().await {
                            if let Message::Text(text) = frame {
                                log.lock().unwrap().push(text.as_str().to_string());
                                let reply = json!([{"id": 1, "reply": {"type": "connect"}},
                                                   {"id": 2, "reply": {"type": "subscribe", "topic_id": TOPIC}}]);
                                let _ = ws.send(Message::Text(reply.to_string().into())).await;
                                for push in &pushes {
                                    let _ = ws.send(Message::Text(push.to_string().into())).await;
                                }
                                if close_after {
                                    let _ = ws.close(None).await;
                                    return;
                                }
                            }
                        }
                    });
                }
            });
            Self {
                url,
                received,
                connections,
            }
        }
    }

    pub struct FixedDial(pub Mutex<Vec<Result<String, Error>>>, pub String);

    impl Dial for FixedDial {
        fn url(&self, _: &str) -> Dialing {
            let next = {
                let mut queue = self.0.lock().unwrap();
                if queue.is_empty() {
                    Ok(self.1.clone())
                } else {
                    queue.remove(0)
                }
            };
            Box::pin(async move { next })
        }
    }

    pub fn fast() -> Timing {
        Timing {
            ping: Duration::from_millis(100),
            silence: Duration::from_secs(5),
            handshake: Duration::from_secs(5),
            first_backoff: Duration::from_millis(20),
            most_backoff: Duration::from_millis(200),
            poll_while_down: Duration::from_millis(60),
            healthy: Duration::from_secs(60),
        }
    }

    pub fn push(kind: &str, payload: Value) -> Value {
        json!([{"type": "message", "topic_id": TOPIC, "offset": "1",
                "payload": {"type": kind, "payload": payload}}])
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
    }

    async fn until(heard: &Heard, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !heard.lines().iter().any(|line| line.contains(what)) {
            assert!(
                Instant::now() < deadline,
                "never heard {what}: {:?}",
                heard.lines()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[test]
    fn it_subscribes_and_passes_the_rooms_signals_on() {
        let rt = runtime();
        rt.block_on(async {
            let pushes = vec![
                push("calpico-message-add", json!({"room_id": "room-1", "message": {"id": "m-1"}})),
                push("calpico-message-update", json!({"room": {"id": "room-1"}, "message_id": "m-1"})),
                push("calpico-is-responding-heartbeat",
                     json!({"room_id": "room-1", "source": {"account_user_id": "dot-user"}})),
                push("calpico-is-responding-heartbeat", json!({"room_id": "room-1", "typing": false})),
                push("calpico-room-read", json!({"room_id": "room-1"})),
                json!([{"type": "message", "topic_id": "conversations", "payload": {"type": "calpico-message-add", "payload": {"room_id": "x"}}}]),
            ];
            let server = FakeSocket::start(pushes, false).await;
            let heard = Arc::new(Heard::default());
            let dial = Arc::new(FixedDial(Mutex::new(Vec::new()), server.url.clone()));
            let live = spawn("L", dial, heard.clone(), fast());
            until(&heard, "typing: false").await;
            let lines = heard.lines();
            assert_eq!(
                lines,
                vec![
                    "L up=true".to_string(),
                    "L Resync".into(),
                    "L Changed { room: \"room-1\" }".into(),
                    "L Changed { room: \"room-1\" }".into(),
                    "L Typing { room: \"room-1\", typing: true, source: Some(\"dot-user\") }".into(),
                    "L Typing { room: \"room-1\", typing: false, source: None }".into(),
                ]
            );
            let hello: Value = serde_json::from_str(&server.received.lock().unwrap()[0]).unwrap();
            assert_eq!(hello[1]["command"], json!({"type": "subscribe", "topic_id": TOPIC}));
            assert_eq!(hello[0]["command"]["type"], "connect");
            // Pings go out and the socket stays up.
            tokio::time::sleep(Duration::from_millis(350)).await;
            assert!(!heard.lines().iter().any(|l| l.contains("up=false")));
            live.stop();
            until(&heard, "up=false").await;
        });
    }

    #[test]
    fn it_reconnects_with_a_fresh_address_and_polls_while_down() {
        let rt = runtime();
        rt.block_on(async {
            let server = FakeSocket::start(Vec::new(), true).await;
            let heard = Arc::new(Heard::default());
            let dial = Arc::new(FixedDial(
                Mutex::new(vec![Err(Error::Transport), Err(Error::Transport)]),
                server.url.clone(),
            ));
            let _live = spawn("L", dial, heard.clone(), fast());
            until(&heard, "up=true").await;
            // The server closes every socket: the core asks again and opens another.
            let deadline = Instant::now() + Duration::from_secs(5);
            while server.connections.load(Ordering::SeqCst) < 2 {
                assert!(Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(
                heard
                    .lines()
                    .iter()
                    .filter(|l| l.contains("up=false"))
                    .count()
                    >= 1
            );
        });
        // A socket that never opens still resyncs on the slow poll.
        rt.block_on(async {
            let heard = Arc::new(Heard::default());
            let dial = Arc::new(FixedDial(
                Mutex::new(Vec::new()),
                "ws://127.0.0.1:1/never".into(),
            ));
            let mut timing = fast();
            timing.first_backoff = Duration::from_millis(150);
            timing.most_backoff = Duration::from_millis(150);
            let _live = spawn("L", dial, heard.clone(), timing);
            until(&heard, "Resync").await;
            assert!(!heard.lines().iter().any(|l| l.contains("up=true")));
        });
    }

    #[test]
    fn an_ended_sign_in_is_reported_and_not_hammered() {
        let rt = runtime();
        rt.block_on(async {
            let heard = Arc::new(Heard::default());
            let dial = Arc::new(FixedDial(
                Mutex::new(vec![Err(Error::SignIn(AccountError::NeedsSignIn))]),
                "ws://127.0.0.1:1/never".into(),
            ));
            let mut timing = fast();
            timing.most_backoff = Duration::from_secs(30);
            let live = spawn("L", dial, heard.clone(), timing);
            until(&heard, "signed out").await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(
                heard
                    .lines()
                    .iter()
                    .filter(|l| l.contains("signed out"))
                    .count(),
                1
            );
            drop(live);
        });
    }

    #[test]
    fn only_wss_addresses_open_outside_tests_and_frames_parse_safely() {
        assert_eq!(signals(&json!("nope")), Vec::<Signal>::new());
        assert_eq!(
            signals(
                &json!([{"type": "message", "topic_id": TOPIC, "payload": {"type": "calpico-message-add", "payload": {}}}])
            ),
            Vec::<Signal>::new()
        );
        assert_eq!(
            signals(&push("calpico-message-add", json!({"room_id": "r"}))[0]),
            vec![Signal::Changed { room: "r".into() }]
        );
        let rt = runtime();
        rt.block_on(async {
            assert!(open("https://ws.chatgpt.com/").await.is_none());
            assert!(open("wss://user@ws.chatgpt.com/").await.is_none());
        });
    }
}
