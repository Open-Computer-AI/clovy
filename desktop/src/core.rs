//! Clovy's local core. It owns the loopback address the window loads and
//! answers its requests. Routes not yet ported to Rust pass through to Agent
//! Hub unchanged, with bodies streamed both ways, so replies that arrive a
//! piece at a time (event streams, NDJSON) still do.

use std::convert::Infallible;
use std::net::TcpListener;

use http_body_util::{combinators::BoxBody, BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::{HeaderValue, CONTENT_TYPE, HOST};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::client::legacy::{connect::HttpConnector, Client};
use hyper_util::rt::{TokioExecutor, TokioIo};

type Body = BoxBody<Bytes, hyper::Error>;
type HubClient = Client<HttpConnector, Incoming>;

/// Serves the window on `listener`, passing what Rust doesn't answer to
/// Agent Hub on `hub_port`.
pub fn start(listener: TcpListener, hub_port: u16) -> std::io::Result<()> {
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
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |request| {
                    handle(request, client.clone(), public, hub_port)
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    Ok(())
}

async fn handle(
    request: Request<Incoming>,
    client: HubClient,
    public: u16,
    hub_port: u16,
) -> Result<Response<Body>, Infallible> {
    if trace() {
        // The path only: queries can carry OAuth codes.
        eprintln!("core: {} {}", request.method(), request.uri().path());
    }
    if let Some(response) = answer(&request, public) {
        return Ok(response);
    }
    Ok(forward(request, &client, hub_port).await)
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
    if request.method() != Method::GET || request.uri().path() != "/api/core" {
        return None;
    }
    let host = HeaderValue::from_str(&format!("127.0.0.1:{public}")).ok()?;
    if request.headers().get(HOST) != Some(&host) {
        return Some(json(
            StatusCode::FORBIDDEN,
            r#"{"error":"Open Clovy from its loopback URL."}"#.into(),
        ));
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
        super::start(listener, hub).unwrap();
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
