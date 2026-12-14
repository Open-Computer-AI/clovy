//! Clovy's local core. It owns the loopback address the window loads and
//! answers its requests. Routes not yet ported to Rust pass through to Agent
//! Hub unchanged, with bodies streamed both ways, so replies that arrive a
//! piece at a time (event streams, NDJSON) still do.

use std::convert::Infallible;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use http_body_util::{channel::Channel, combinators::BoxBody, BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::{HeaderValue, CACHE_CONTROL, CONTENT_TYPE, HOST};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::client::legacy::{connect::HttpConnector, Client};
use hyper_util::rt::{TokioExecutor, TokioIo};

pub(crate) type Body = BoxBody<Bytes, hyper::Error>;
type HubClient = Client<HttpConnector, Incoming>;

use crate::dot::routes::{self, DotCore};
use crate::fo::routes::FoCore;
use crate::grok::{self, routes::GrokCore};
use crate::imessage::routes::ImessageRoutes;
use crate::slack::routes::SlackRoutes;

/// How often the event stream says it is still there when nothing happens.
const KEEPALIVE: Duration = Duration::from_secs(15);

/// Events the core pushes to the window the moment they happen, over
/// `/api/core/events`. Network events reach a hidden window at once, while
/// its own timers slow to about a minute, so this is how a hidden window
/// keeps up.
#[derive(Clone)]
pub struct Events(tokio::sync::broadcast::Sender<String>);

impl Events {
    pub fn new() -> Self {
        Self(tokio::sync::broadcast::channel(64).0)
    }

    pub fn publish(&self, topic: &str) {
        let update = serde_json::json!({ "events": [{ "topic": topic }] });
        let _ = self.0.send(update.to_string());
    }

    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<String> {
        self.0.subscribe()
    }
}

/// The events every window connection hears.
pub fn events() -> &'static Events {
    static EVENTS: OnceLock<Events> = OnceLock::new();
    EVENTS.get_or_init(Events::new)
}

/// Publishes `topic` whenever any of `paths` changes size or modified time,
/// checking every `every`. A file it cannot read counts as unchanged.
pub fn watch(paths: Vec<PathBuf>, topic: &'static str, events: Events, every: Duration) {
    let stamp = move || -> Vec<Option<(SystemTime, u64)>> {
        paths
            .iter()
            .map(|path| {
                let meta = std::fs::metadata(path).ok()?;
                Some((meta.modified().ok()?, meta.len()))
            })
            .collect()
    };
    tauri::async_runtime::spawn(async move {
        let mut last = stamp();
        loop {
            tokio::time::sleep(every).await;
            let now = stamp();
            if now != last {
                last = now;
                events.publish(topic);
            }
        }
    });
}

/// Publishes `tick` every `every`. A hidden window's own timers slow to about
/// a minute, but it hears network events at once, so it runs its usual sync
/// on each tick while hidden. This keeps every agent current with the window
/// closed until that agent's sync moves into the core.
pub fn heartbeat(events: Events, every: Duration) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(every).await;
            events.publish("tick");
        }
    });
}

/// Tells the window when Messages writes to its database, so Instinct, Fo
/// and Boardy refresh at once instead of on the window's next poll.
pub fn watch_messages() {
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let dir = PathBuf::from(home).join("Library/Messages");
    watch(
        vec![dir.join("chat.db"), dir.join("chat.db-wal")],
        "imessage",
        events().clone(),
        Duration::from_secs(1),
    );
}

/// The core's route owners, cloned into each connection.
#[derive(Clone)]
struct Cores {
    dot: Arc<DotCore>,
    grok: Option<Arc<GrokCore>>,
    fo: Option<Arc<FoCore>>,
    imessage: Option<Arc<ImessageRoutes>>,
    slack: Arc<SlackRoutes>,
}

/// Serves the window on `listener`, answering Dot's, Grok's and the Fo account's routes with
/// `dot`, `grok` and `fo`, Apple Messages' with `imessage` (when its switch is on), all of
/// Slack's routes with `slack`, and passing what Rust doesn't answer to Agent Hub on
/// `hub_port`.
pub fn start_with(
    listener: TcpListener,
    hub_port: u16,
    dot: Arc<DotCore>,
    grok: Option<Arc<GrokCore>>,
    fo: Option<Arc<FoCore>>,
    imessage: Option<Arc<ImessageRoutes>>,
    slack: Arc<SlackRoutes>,
) -> std::io::Result<()> {
    let cores = Cores {
        dot,
        grok,
        fo,
        imessage,
        slack,
    };
    let public = listener.local_addr()?.port();
    listener.set_nonblocking(true)?;
    tauri::async_runtime::spawn(async move {
        let Ok(listener) = tokio::net::TcpListener::from_std(listener) else {
            return;
        };
        let client: HubClient = Client::builder(TokioExecutor::new()).build_http();
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            let client = client.clone();
            let cores = cores.clone();
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |request| {
                    handle(request, client.clone(), (public, hub_port), cores.clone())
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    Ok(())
}

/// How many of the core's Dots are ready, for Agent Hub's bug report.
const READY_DOTS: &str = "x-clovy-dot-ready";
/// How many of the core's Grok bots are ready, likewise.
const READY_GROKS: &str = "x-clovy-grok-ready";
/// How many of the core's Fo account chats are ready, likewise.
const READY_FOS: &str = "x-clovy-fo-ready";
/// Which of the core's Apple Messages agents are ready (a comma list), likewise.
const READY_MESSAGES: &str = "x-clovy-messages-ready";

/// Answers one request; `ports` are the window's and Agent Hub's.
async fn handle(
    request: Request<Incoming>,
    client: HubClient,
    (public, hub_port): (u16, u16),
    cores: Cores,
) -> Result<Response<Body>, Infallible> {
    let Cores {
        dot,
        grok,
        fo,
        imessage,
        slack,
    } = cores;
    if trace() {
        // The path only: queries can carry OAuth codes.
        eprintln!("core: {} {}", request.method(), request.uri().path());
    }
    if let Some(response) = answer(&request, public) {
        return Ok(response);
    }
    // The Grok computer viewer, on `localhost` rather than the window's origin.
    if let Some(grok) = &grok {
        if let Some(reply) = grok.viewer(&request, public).await {
            return Ok(routes::boxed(reply));
        }
    }
    // Agent Hub counts the core's Dots, Grok bots, Fo chats and Apple Messages agents in a
    // bug report by these headers, which only the core may set.
    let mut request = request;
    request.headers_mut().remove(READY_DOTS);
    request.headers_mut().remove(READY_GROKS);
    request.headers_mut().remove(READY_FOS);
    request.headers_mut().remove(READY_MESSAGES);
    if matches!(
        request.uri().path(),
        "/api/report-bug" | "/api/report-bug/details"
    ) {
        let ready = dot.ready_count().min(64);
        request
            .headers_mut()
            .insert(READY_DOTS, HeaderValue::from(ready));
        if let Some(grok) = &grok {
            let ready = grok.grok().ready_count().min(64);
            request
                .headers_mut()
                .insert(READY_GROKS, HeaderValue::from(ready));
        }
        if let Some(fo) = &fo {
            let ready = fo.ready_count().min(64);
            request
                .headers_mut()
                .insert(READY_FOS, HeaderValue::from(ready));
        }
        if let Some(imessage) = &imessage {
            if let Ok(ready) = HeaderValue::from_str(&imessage.ready_list().await) {
                request.headers_mut().insert(READY_MESSAGES, ready);
            }
        }
    }
    if let Some(grok) = &grok {
        let kind = request
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|t| t.to_str().ok())
            .unwrap_or("");
        if let Some(claim) = grok::routes::claim(request.method(), request.uri().path(), kind) {
            let reply = grok.answer(request, claim, public, hub_port).await;
            return Ok(routes::boxed(reply));
        }
    }
    if let Some(fo) = &fo {
        let kind = request
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|t| t.to_str().ok())
            .unwrap_or("");
        if let Some(claim) = crate::fo::routes::claim(request.method(), request.uri().path(), kind)
        {
            let reply = fo.answer(request, claim, public, hub_port).await;
            return Ok(routes::boxed(reply));
        }
    }
    if let Some(imessage) = &imessage {
        if crate::imessage::routes::claims(request.method(), request.uri().path()) {
            let reply = imessage.answer(request, public, hub_port).await;
            return Ok(routes::boxed(reply));
        }
    }
    if crate::slack::routes::claims(request.method(), request.uri().path()) {
        let reply = slack.answer(request, public, hub_port).await;
        return Ok(routes::boxed(reply));
    }
    match routes::claim(request.method(), request.uri().path()) {
        None => Ok(forward(request, &client, hub_port).await),
        Some(routes::Claim::Status) => {
            let force = request
                .uri()
                .query()
                .is_some_and(|query| routes::query_value(Some(query), "refresh") == "1");
            let response = forward(request, &client, hub_port).await;
            let response = dot.with_statuses(response).await;
            let response = match &grok {
                Some(grok) => grok.with_statuses(response, force).await,
                None => response,
            };
            // Before Fo's, which says "Sign in to Fo" over the iMessage `fo` status.
            let response = match &imessage {
                Some(imessage) => imessage.with_statuses(response, force).await,
                None => response,
            };
            match &fo {
                Some(fo) => Ok(fo.with_statuses(response).await),
                None => Ok(response),
            }
        }
        Some(claim) => {
            let reply = dot.answer(request, claim, public, hub_port).await;
            Ok(routes::boxed(reply))
        }
    }
}

/// `CLOVY_CORE_TRACE=1` prints each request's method and path, to see what
/// the window asks for and how often.
fn trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("CLOVY_CORE_TRACE").is_ok_and(|value| value == "1"))
}

/// The routes Rust answers itself. Like Agent Hub, it only answers requests
/// addressed to the window's own loopback origin.
fn answer(request: &Request<Incoming>, public: u16) -> Option<Response<Body>> {
    let path = request.uri().path();
    if request.method() != Method::GET || !matches!(path, "/api/core" | "/api/core/events") {
        return None;
    }
    let host = HeaderValue::from_str(&format!("127.0.0.1:{public}")).ok()?;
    if request.headers().get(HOST) != Some(&host) {
        return Some(json(
            StatusCode::FORBIDDEN,
            r#"{"error":"Open Clovy from its loopback URL."}"#.into(),
        ));
    }
    if path == "/api/core/events" {
        return Some(event_stream(events()));
    }
    let body = serde_json::json!({ "service": "clovy-core", "version": env!("CARGO_PKG_VERSION") });
    Some(json(StatusCode::OK, body.to_string()))
}

async fn forward(
    mut request: Request<Incoming>,
    client: &HubClient,
    hub_port: u16,
) -> Response<Body> {
    let path = request
        .uri()
        .path_and_query()
        .map_or("/", |path| path.as_str());
    let Ok(target) = format!("http://127.0.0.1:{hub_port}{path}").parse() else {
        return json(
            StatusCode::BAD_REQUEST,
            r#"{"error":"Bad request path."}"#.into(),
        );
    };
    // The Host header is kept as the window sent it: Agent Hub checks it.
    *request.uri_mut() = target;
    match client.request(request).await {
        Ok(response) => response.map(BodyExt::boxed),
        Err(_) => json(
            StatusCode::BAD_GATEWAY,
            r#"{"error":"Clovy's local service is not responding."}"#.into(),
        ),
    }
}

/// A server-sent event stream of `events`, in the same shape as Agent Hub's
/// `/api/events`: `connected` first, then an `update` per event.
fn event_stream(events: &Events) -> Response<Body> {
    use tokio::sync::broadcast::error::RecvError;

    let mut updates = events.subscribe();
    let (mut sender, body) = Channel::<Bytes>::new(8);
    tokio::spawn(async move {
        let connected = Bytes::from_static(b"event: connected\ndata: {}\n\n");
        if sender.send_data(connected).await.is_err() {
            return;
        }
        loop {
            let frame = match tokio::time::timeout(KEEPALIVE, updates.recv()).await {
                Ok(Ok(update)) => format!("event: update\ndata: {update}\n\n"),
                Ok(Err(RecvError::Lagged(_))) => continue,
                Ok(Err(RecvError::Closed)) => return,
                Err(_) => ": keepalive\n\n".into(),
            };
            if sender.send_data(Bytes::from(frame)).await.is_err() {
                return;
            }
        }
    });
    let mut response = Response::new(body.map_err(|never| match never {}).boxed());
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-store"),
    );
    response
}

fn json(status: StatusCode, body: String) -> Response<Body> {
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
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread;
    use std::time::{Duration, Instant};

    /// A stand-in for Agent Hub: echoes the request line and Host header, then
    /// streams a second piece after a pause, the way an event stream would.
    fn fake_hub() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut first = String::new();
                    reader.read_line(&mut first).unwrap();
                    let mut host = String::new();
                    loop {
                        let mut line = String::new();
                        reader.read_line(&mut line).unwrap();
                        if line == "\r\n" || line.is_empty() {
                            break;
                        }
                        if let Some(value) =
                            line.strip_prefix("host: ").or(line.strip_prefix("Host: "))
                        {
                            host = value.trim().into();
                        }
                    }
                    let mut stream = stream;
                    let head = format!("{} {}\n", first.trim(), host);
                    let _ = write!(
                        stream,
                        "HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\n\r\n{head}"
                    );
                    let _ = stream.flush();
                    if first.contains("/stream") {
                        thread::sleep(Duration::from_millis(600));
                        let _ = stream.write_all(b"later\n");
                    }
                });
            }
        });
        port
    }

    fn core(hub: u16) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let world = crate::dot::service::testing::world(false, |_| None);
        let dot = crate::dot::routes::DotCore::new(world.service.clone(), Vec::new(), None);
        let slack = crate::slack::routes::idle(&dot);
        super::start_with(listener, hub, dot, None, None, None, slack).unwrap();
        port
    }

    fn get(port: u16, path: &str, host: &str) -> TcpStream {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        stream
    }

    fn read_all(mut stream: TcpStream) -> String {
        let mut text = String::new();
        let _ = stream.read_to_string(&mut text);
        text
    }

    #[test]
    fn it_passes_requests_through_with_the_windows_host() {
        let port = core(fake_hub());
        let host = format!("127.0.0.1:{port}");
        let reply = read_all(get(port, "/api/messages/fo?limit=5", &host));
        assert!(
            reply.starts_with("HTTP/1.") && reply.contains(" 200 OK"),
            "{reply}"
        );
        assert!(
            reply.contains(&format!("GET /api/messages/fo?limit=5 HTTP/1.1 {host}")),
            "{reply}"
        );
    }

    #[test]
    fn it_streams_a_reply_as_it_arrives() {
        let port = core(fake_hub());
        let mut stream = get(port, "/api/stream", &format!("127.0.0.1:{port}"));
        let started = Instant::now();
        let mut seen = String::new();
        let mut buffer = [0u8; 512];
        while !seen.contains("/api/stream") {
            let read = stream.read(&mut buffer).unwrap();
            assert!(read > 0, "closed early: {seen}");
            seen.push_str(&String::from_utf8_lossy(&buffer[..read]));
        }
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "first piece was held back"
        );
        assert!(read_all(stream).contains("later"));
    }

    #[test]
    fn it_answers_its_own_route_only_on_its_own_origin() {
        let port = core(fake_hub());
        let mine = read_all(get(port, "/api/core", &format!("127.0.0.1:{port}")));
        assert!(
            mine.starts_with("HTTP/1.1 200") && mine.contains("clovy-core"),
            "{mine}"
        );
        let other = read_all(get(port, "/api/core", "evil.example"));
        assert!(other.starts_with("HTTP/1.1 403"), "{other}");
    }

    /// Reads from `stream` until `text` has arrived, or fails after 5 s.
    fn read_until(stream: &mut TcpStream, text: &str) -> String {
        let mut seen = String::new();
        let mut buffer = [0u8; 1024];
        while !seen.contains(text) {
            let read = stream.read(&mut buffer).expect("timed out");
            assert!(read > 0, "closed before {text:?}: {seen}");
            seen.push_str(&String::from_utf8_lossy(&buffer[..read]));
        }
        seen
    }

    #[test]
    fn it_pushes_published_events_to_the_window() {
        let port = core(fake_hub());
        let mut stream = get(port, "/api/core/events", &format!("127.0.0.1:{port}"));
        let head = read_until(&mut stream, "event: connected");
        assert!(head.contains("text/event-stream"), "{head}");
        super::events().publish("test-topic");
        let update = read_until(&mut stream, "test-topic");
        assert!(update.contains("event: update"), "{update}");
    }

    #[test]
    fn it_publishes_when_a_watched_file_changes() {
        let dir = std::env::temp_dir().join(format!("clovy-core-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("chat.db-wal");
        std::fs::write(&file, b"one").unwrap();
        let events = super::Events::new();
        let mut updates = events.subscribe();
        super::watch(
            vec![file.clone()],
            "imessage",
            events,
            Duration::from_millis(50),
        );
        thread::sleep(Duration::from_millis(200));
        assert!(
            updates.try_recv().is_err(),
            "published before anything changed"
        );
        std::fs::write(&file, b"one and two").unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Ok(update) = updates.try_recv() {
                assert!(update.contains("imessage"), "{update}");
                break;
            }
            assert!(Instant::now() < deadline, "no event after the file changed");
            thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn it_ticks_on_a_steady_beat() {
        let events = super::Events::new();
        let mut updates = events.subscribe();
        super::heartbeat(events, Duration::from_millis(50));
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut ticks = 0;
        while ticks < 2 {
            if let Ok(update) = updates.try_recv() {
                assert!(update.contains("tick"), "{update}");
                ticks += 1;
            }
            assert!(Instant::now() < deadline, "only {ticks} ticks");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn it_reports_a_missing_hub_as_a_bad_gateway() {
        let unused = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let port = core(unused);
        let reply = read_all(get(port, "/api/session", &format!("127.0.0.1:{port}")));
        assert!(reply.starts_with("HTTP/1.1 502"), "{reply}");
    }
}
