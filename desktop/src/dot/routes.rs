//! The window's Dot routes, answered by the core when `CLOVY_DOT_CORE=1`. Every request
//! meets the rules Agent Hub's `Handler.route` applies: the loopback Host, the
//! `inbox_session` cookie, the `Origin` of a write, and the size and type of a body. The
//! session token is Agent Hub's own, read once from its `/api/session`, so one cookie keeps
//! working for every route whichever process answers it.

use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Empty, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{HeaderValue, CONTENT_LENGTH, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::client::legacy::{connect::HttpConnector, Client};
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Map, Value};
use tokio::time::Instant;

use super::service::{self, is_route, DotError, Service, Upload};

pub type Reply = Response<Full<Bytes>>;
type Body = crate::core::Body;

fn full(bytes: Bytes) -> Body {
    Full::new(bytes).map_err(|never| match never {}).boxed()
}

/// A reply as the core's body type.
pub fn boxed(reply: Reply) -> Response<Body> {
    reply.map(|body| body.map_err(|never| match never {}).boxed())
}

const JSON_LIMIT: usize = 70_000;
const UPLOAD_SLACK: usize = 65_536;
/// The most of Agent Hub's `/api/status` the core reads to add Dot's entries.
const STATUS_LIMIT: usize = 8 << 20;
const SESSION_RECHECK: Duration = Duration::from_secs(5);

const WRONG_HOST: &str = "Open the inbox using its loopback URL.";
const NO_SESSION: &str = "Open Clovy to start a local session.";
const WRONG_ORIGIN: &str = "Send requests must come from Clovy.";
const SMALL_JSON: &str = "Send a small JSON object.";
const BAD_JSON: &str = "The JSON request is invalid.";
const NOT_OBJECT: &str = "Send a JSON object.";
const BAD_SIZE: &str = "Invalid attachment size.";
const TOO_LARGE: &str = "Attachments must be 20 MiB or smaller.";
const BAD_UPLOAD: &str = "Invalid attachment upload.";
const ONE_FILE: &str = "Attach one file with an optional caption.";
const BAD_FILE: &str = "Select a non-empty file with a valid name.";
const BAD_CAPTION: &str = "The attachment caption must be valid UTF-8.";
const BAD_UPDATES_CURSOR: &str = "The Dot live sync cursor is invalid.";
const BAD_CARD: &str = "That answer is not one Clovy can send.";
const ONE_ENTRY: &str = "Choose one file to open.";
const HUB_DOWN: &str = "Clovy's local service is not responding.";

/// A route the core answers for Dot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    /// `GET /api/status`: Agent Hub's reply with Dot's entries added.
    Status,
    Messages(String),
    Send(String),
    Updates,
    Archive(String),
    Older(String),
    Card(String),
    File(String),
    Remove(String),
}

/// Which of the core's Dot routes `method path` is, if any.
pub fn claim(method: &Method, path: &str) -> Option<Claim> {
    let get = method == Method::GET;
    let post = method == Method::POST;
    if path == "/api/status" {
        return get.then_some(Claim::Status);
    }
    if path == "/api/dot/updates" {
        return get.then_some(Claim::Updates);
    }
    if let Some(route) = path.strip_prefix("/api/messages/").filter(|r| is_route(r)) {
        return match (get, post) {
            (true, _) => Some(Claim::Messages(route.into())),
            (_, true) => Some(Claim::Send(route.into())),
            _ => None,
        };
    }
    if let Some(route) = path
        .strip_prefix("/api/dot/accounts/")
        .and_then(|rest| rest.strip_suffix("/remove"))
        .filter(|r| is_route(r))
    {
        return post.then(|| Claim::Remove(route.into()));
    }
    let (route, action) = path.strip_prefix("/api/")?.split_once('/')?;
    if !is_route(route) {
        return None;
    }
    let route = route.to_string();
    match (action, get, post) {
        ("archive", true, _) => Some(Claim::Archive(route)),
        ("older", true, _) => Some(Claim::Older(route)),
        ("card", _, true) => Some(Claim::Card(route)),
        ("file", _, true) => Some(Claim::File(route)),
        _ => None,
    }
}

/// A failure the window shows.
struct Refusal(u16, String);

impl From<DotError> for Refusal {
    fn from(error: DotError) -> Self {
        Self(error.status, error.text)
    }
}

fn refusal(status: u16, text: &str) -> Refusal {
    Refusal(status, text.into())
}

/// Agent Hub's JSON reply, with its headers.
pub fn reply(status: u16, body: &Value) -> Reply {
    let mut response = Response::new(Full::new(Bytes::from(body.to_string())));
    *response.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    headers.insert("cache-control", HeaderValue::from_static("no-store"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        "content-security-policy",
        HeaderValue::from_static(
            "default-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    response
}

fn error_reply(Refusal(status, text): Refusal) -> Reply {
    reply(status, &json!({ "error": text }))
}

/// `parse_qs(query).get(name, [''])[0]`.
pub fn query_value(query: Option<&str>, name: &str) -> String {
    for pair in query.unwrap_or("").split(['&', ';']) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if decode(key) == name && !value.is_empty() {
            return decode(value);
        }
    }
    String::new()
}

fn decode(text: &str) -> String {
    String::from_utf8_lossy(&unescape(text.as_bytes(), true)).into_owned()
}

/// `%XX` escapes as bytes (and `+` as a space when `plus`); a broken escape stays as it is.
fn unescape(raw: &[u8], plus: bool) -> Vec<u8> {
    let hex = |byte: u8| (byte as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(raw.len());
    let mut at = 0;
    while at < raw.len() {
        if raw[at] == b'%' {
            if let (Some(high), Some(low)) = (
                raw.get(at + 1).copied().and_then(hex),
                raw.get(at + 2).copied().and_then(hex),
            ) {
                out.push(high << 4 | low);
                at += 3;
                continue;
            }
        }
        out.push(if plus && raw[at] == b'+' {
            b' '
        } else {
            raw[at]
        });
        at += 1;
    }
    out
}

/// The value of cookie `name` in a `Cookie` header.
pub fn cookie(header: &str, name: &str) -> Option<String> {
    header.split(';').find_map(|pair| {
        let (key, value) = pair.trim().split_once('=')?;
        (key.trim() == name).then(|| value.trim().trim_matches('"').to_string())
    })
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |diff, (x, y)| diff | (x ^ y))
            == 0
}

type Hub = Client<HttpConnector, Empty<Bytes>>;

/// The core's Dot routes, over a [`Service`].
pub struct DotCore {
    service: Arc<Service>,
    /// Write origins besides the window's own: the dev frontend.
    origins: Vec<String>,
    hub: Hub,
    session: tokio::sync::Mutex<(Option<String>, Option<Instant>)>,
}

impl DotCore {
    pub fn new(service: Arc<Service>, origins: Vec<String>) -> Arc<Self> {
        Arc::new(Self {
            service,
            origins,
            hub: Client::builder(TokioExecutor::new()).build_http(),
            session: tokio::sync::Mutex::new((None, None)),
        })
    }

    pub fn service(&self) -> &Arc<Service> {
        &self.service
    }

    /// Agent Hub's session token, from its `/api/session`.
    async fn hub_session(&self, public: u16, hub_port: u16, again: bool) -> Option<String> {
        let mut held = self.session.lock().await;
        if let (Some(token), false) = (&held.0, again) {
            return Some(token.clone());
        }
        if again && held.1.is_some_and(|at| at.elapsed() < SESSION_RECHECK) {
            return held.0.clone();
        }
        held.1 = Some(Instant::now());
        let request = Request::builder()
            .uri(format!("http://127.0.0.1:{hub_port}/api/session"))
            .header(HOST, format!("127.0.0.1:{public}"))
            .body(Empty::new())
            .ok()?;
        let asked = tokio::time::timeout(Duration::from_secs(10), self.hub.request(request));
        let response = asked.await.ok()?.ok()?;
        let token = response
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .find_map(|value| cookie(value.split(';').next().unwrap_or(""), "inbox_session"))
            .filter(|token| !token.is_empty())?;
        held.0 = Some(token.clone());
        Some(token)
    }

    /// The request rules every claimed route meets before it is answered.
    async fn admit(
        &self,
        request: &Request<Incoming>,
        public: u16,
        hub_port: u16,
    ) -> Result<(), Refusal> {
        let host = request.headers().get(HOST).and_then(|h| h.to_str().ok());
        let hosts = [
            format!("127.0.0.1:{public}"),
            format!("127.0.0.1:{hub_port}"),
        ];
        if !host.is_some_and(|host| hosts.iter().any(|h| h == host)) {
            return Err(refusal(403, WRONG_HOST));
        }
        let given = request
            .headers()
            .get_all(COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .find_map(|value| cookie(value, "inbox_session"))
            .unwrap_or_default();
        if given.is_empty() {
            return Err(refusal(403, NO_SESSION));
        }
        let mut token = self.hub_session(public, hub_port, false).await;
        if token.as_deref().is_some_and(|token| !same(token, &given)) {
            // Agent Hub may have started again with a new token.
            token = self.hub_session(public, hub_port, true).await;
        }
        match token {
            None => return Err(refusal(502, HUB_DOWN)),
            Some(token) if !same(&token, &given) => return Err(refusal(403, NO_SESSION)),
            Some(_) => {}
        }
        if request.method() == Method::POST {
            let origin = request.headers().get(ORIGIN).and_then(|o| o.to_str().ok());
            let window = format!("http://127.0.0.1:{public}");
            let allowed = origin
                .is_some_and(|origin| origin == window || self.origins.iter().any(|o| o == origin));
            if !allowed {
                return Err(refusal(403, WRONG_ORIGIN));
            }
        }
        Ok(())
    }

    /// Adds Dot's entries to Agent Hub's `/api/status` reply. Anything but a JSON 200 passes
    /// through as it came.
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
            return boxed(error_reply(refusal(502, HUB_DOWN)));
        };
        let raw = collected.to_bytes();
        let parsed: Option<Value> = serde_json::from_slice(&raw).ok();
        let Some(mut found) = parsed.filter(|v| v.get("statuses").is_some_and(Value::is_object))
        else {
            return Response::from_parts(parts, full(raw));
        };
        let dots = self.service.statuses().await;
        if let Some(statuses) = found.get_mut("statuses").and_then(Value::as_object_mut) {
            statuses.retain(|key, _| !is_route(key));
            for (route, entry) in dots {
                statuses.insert(route, entry);
            }
        }
        parts.headers.remove(CONTENT_LENGTH);
        Response::from_parts(parts, full(Bytes::from(found.to_string())))
    }

    /// Answers a claimed route other than [`Claim::Status`].
    pub async fn answer(
        &self,
        request: Request<Incoming>,
        claim: Claim,
        public: u16,
        hub_port: u16,
    ) -> Reply {
        if let Err(refused) = self.admit(&request, public, hub_port).await {
            return error_reply(refused);
        }
        match self.route(request, claim).await {
            Ok(body) => reply(200, &body),
            Err(refused) => error_reply(refused),
        }
    }

    async fn route(&self, request: Request<Incoming>, claim: Claim) -> Result<Value, Refusal> {
        let service = &self.service;
        let query = request.uri().query().map(String::from);
        match claim {
            Claim::Status => Err(refusal(404, "This inbox route does not exist.")),
            Claim::Messages(route) => Ok(Value::Array(service.messages(&route).await?)),
            Claim::Send(route) => {
                let multipart = content_type(&request)
                    .to_ascii_lowercase()
                    .starts_with("multipart/form-data");
                let (text, file) = if multipart {
                    let (caption, file) = read_attachment(request).await?;
                    (Value::String(caption), Some(file))
                } else {
                    let body = read_body(request).await?;
                    (body.get("text").cloned().unwrap_or(Value::Null), None)
                };
                let text = match text {
                    Value::String(text) => text.trim().to_string(),
                    _ => return Err(refusal(400, super::chatgpt::BAD_TEXT)),
                };
                if text.chars().count() > 10_000 || (text.is_empty() && file.is_none()) {
                    return Err(refusal(400, super::chatgpt::BAD_TEXT));
                }
                service.send(&route, &text, file).await?;
                Ok(json!({"queued": false}))
            }
            Claim::Updates => {
                let since = query_value(query.as_deref(), "since");
                if since.len() > service::CURSOR_LIMIT {
                    return Err(refusal(400, BAD_UPDATES_CURSOR));
                }
                Ok(service.updates(&since).await?)
            }
            Claim::Archive(route) => Ok(service.cached_history(&route).await?),
            Claim::Older(route) => {
                let before = query_value(query.as_deref(), "before");
                Ok(service.older(&route, &before).await?)
            }
            Claim::Card(route) => {
                let body = read_body(request).await?;
                let allowed = ["entryId", "action", "value"];
                let actions = ["answer", "dismiss", "approve", "session", "always", "deny"];
                let entry = body.get("entryId").and_then(Value::as_str);
                let action = body.get("action").and_then(Value::as_str);
                let value = body.get("value");
                let valid = body.keys().all(|k| allowed.contains(&k.as_str()))
                    && entry.is_some()
                    && action.is_some_and(|a| actions.contains(&a))
                    && value.is_none_or(Value::is_string);
                let (Some(entry), Some(action), true) = (entry, action, valid) else {
                    return Err(refusal(400, BAD_CARD));
                };
                service
                    .answer_card(&route, entry, action, value.and_then(Value::as_str))
                    .await?;
                Ok(json!({"sent": true}))
            }
            Claim::File(route) => {
                let body = read_body(request).await?;
                let entry = body.get("entryId").and_then(Value::as_str);
                let (Some(entry), 1) = (entry, body.len()) else {
                    return Err(refusal(400, ONE_ENTRY));
                };
                Ok(service.open_file(&route, entry).await?)
            }
            Claim::Remove(route) => {
                read_body(request).await?;
                Ok(service.remove(&route).await?)
            }
        }
    }
}

fn content_type(request: &Request<Incoming>) -> String {
    request
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|t| t.to_str().ok())
        .unwrap_or("")
        .to_string()
}

fn content_length(request: &Request<Incoming>) -> Option<Result<usize, ()>> {
    let raw = request.headers().get(CONTENT_LENGTH)?;
    Some(
        raw.to_str()
            .ok()
            .and_then(|text| text.trim().parse::<usize>().ok())
            .ok_or(()),
    )
}

async fn read_exact(body: Incoming, size: usize) -> Option<Bytes> {
    let collected = Limited::new(body, size).collect().await.ok()?.to_bytes();
    (collected.len() == size).then_some(collected)
}

/// `read_body`: a JSON object of 1 to 70,000 bytes sent as `application/json`.
async fn read_body(request: Request<Incoming>) -> Result<Map<String, Value>, Refusal> {
    let size = match content_length(&request) {
        None => 0,
        Some(Ok(size)) => size,
        Some(Err(())) => return Err(refusal(400, SMALL_JSON)),
    };
    let kind = content_type(&request);
    let main = kind
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !(1..=JSON_LIMIT).contains(&size) || main != "application/json" {
        return Err(refusal(400, SMALL_JSON));
    }
    let raw = read_exact(request.into_body(), size)
        .await
        .ok_or_else(|| refusal(400, BAD_JSON))?;
    match serde_json::from_slice::<Value>(&raw) {
        Ok(Value::Object(body)) => Ok(body),
        Ok(_) => Err(refusal(400, NOT_OBJECT)),
        Err(_) => Err(refusal(400, BAD_JSON)),
    }
}

/// `read_attachment`: one `file` part and an optional UTF-8 `text` caption.
async fn read_attachment(request: Request<Incoming>) -> Result<(String, Upload), Refusal> {
    let size = match content_length(&request) {
        None => 0,
        Some(Ok(size)) => size,
        Some(Err(())) => return Err(refusal(400, BAD_SIZE)),
    };
    if size > service::ATTACHMENT_LIMIT + UPLOAD_SLACK {
        return Err(refusal(413, TOO_LARGE));
    }
    let kind = content_type(&request);
    let printable =
        (1..=256).contains(&kind.len()) && kind.bytes().all(|b| (0x20..=0x7e).contains(&b));
    if size == 0 || !printable {
        return Err(refusal(400, BAD_UPLOAD));
    }
    let data = read_exact(request.into_body(), size)
        .await
        .ok_or_else(|| refusal(400, ONE_FILE))?;
    parse_form(&kind, &data)
}

/// The parameters of a header value (`form-data; name="file"; filename="a.txt"`).
fn parameters(value: &str) -> (String, Vec<(String, String)>) {
    let mut chars = value.chars().peekable();
    let mut first = String::new();
    while let Some(&c) = chars.peek() {
        if c == ';' {
            break;
        }
        first.push(c);
        chars.next();
    }
    let mut found = Vec::new();
    while chars.next() == Some(';') || chars.peek().is_some() {
        let mut key = String::new();
        while let Some(&c) = chars.peek() {
            if c == '=' || c == ';' {
                break;
            }
            key.push(c);
            chars.next();
        }
        let mut value = String::new();
        if chars.peek() == Some(&'=') {
            chars.next();
            while chars.peek() == Some(&' ') {
                chars.next();
            }
            if chars.peek() == Some(&'"') {
                chars.next();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => {
                            if let Some(next) = chars.next() {
                                value.push(next);
                            }
                        }
                        c => value.push(c),
                    }
                }
                while chars.peek().is_some_and(|c| *c != ';') {
                    chars.next();
                }
            } else {
                while let Some(&c) = chars.peek() {
                    if c == ';' {
                        break;
                    }
                    value.push(c);
                    chars.next();
                }
                value = value.trim().to_string();
            }
        }
        let key = key.trim().to_ascii_lowercase();
        if !key.is_empty() {
            found.push((key, value));
        }
        if chars.peek().is_none() {
            break;
        }
    }
    (first.trim().to_ascii_lowercase(), found)
}

fn parameter<'a>(params: &'a [(String, String)], name: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

/// RFC 2231 `filename*=utf-8''a%20b.txt`.
fn extended(value: &str) -> Option<String> {
    let (charset, rest) = value.split_once('\'')?;
    let (_, encoded) = rest.split_once('\'')?;
    if !charset.eq_ignore_ascii_case("utf-8") && !charset.eq_ignore_ascii_case("us-ascii") {
        return None;
    }
    String::from_utf8(unescape(encoded.as_bytes(), false)).ok()
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from > haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|at| at + from)
}

/// Parses a `multipart/form-data` body the way `read_attachment` accepts it.
fn parse_form(content_type: &str, data: &[u8]) -> Result<(String, Upload), Refusal> {
    let one = || refusal(400, ONE_FILE);
    let (kind, params) = parameters(content_type);
    let boundary = parameter(&params, "boundary").unwrap_or("");
    if kind != "multipart/form-data" || boundary.is_empty() || boundary.len() > 200 {
        return Err(one());
    }
    let delimiter = format!("--{boundary}").into_bytes();
    let mut next = find(data, &delimiter, 0).ok_or_else(one)?;
    if next != 0 && find(data, &[b"\r\n".as_slice(), &delimiter].concat(), 0) != Some(next - 2) {
        return Err(one());
    }
    let close = [b"\r\n".as_slice(), &delimiter].concat();
    let mut parts: Vec<(String, Option<String>, String, Vec<u8>)> = Vec::new();
    loop {
        let mut at = next + delimiter.len();
        if data[at..].starts_with(b"--") {
            break;
        }
        while data.get(at).is_some_and(|b| *b == b' ' || *b == b'\t') {
            at += 1;
        }
        if !data[at..].starts_with(b"\r\n") {
            return Err(one());
        }
        at += 2;
        let end = find(data, &close, at).ok_or_else(one)?;
        let part = &data[at..end];
        let (head, content) = if part.starts_with(b"\r\n") {
            (&part[..0], &part[2..])
        } else {
            let split = find(part, b"\r\n\r\n", 0).ok_or_else(one)?;
            (&part[..split], &part[split + 4..])
        };
        let head = std::str::from_utf8(head).map_err(|_| one())?;
        let mut disposition = None;
        let mut mime = "text/plain".to_string();
        for line in head.split("\r\n") {
            let (name, value) = line.split_once(':').ok_or_else(one)?;
            match name.trim().to_ascii_lowercase().as_str() {
                "content-disposition" => disposition = Some(parameters(value)),
                "content-type" => {
                    let (main, _) = parameters(value);
                    if main.starts_with("multipart/") {
                        return Err(one());
                    }
                    if main.contains('/') {
                        mime = main;
                    }
                }
                _ => {}
            }
        }
        let (form, params) = disposition.ok_or_else(one)?;
        let field = parameter(&params, "name").unwrap_or("");
        if form != "form-data"
            || !matches!(field, "file" | "text")
            || parts.iter().any(|(seen, ..)| seen == field)
        {
            return Err(one());
        }
        let filename = parameter(&params, "filename*")
            .and_then(extended)
            .or_else(|| parameter(&params, "filename").map(String::from));
        parts.push((field.into(), filename, mime, content.to_vec()));
        next = end + 2;
    }
    let Some(index) = parts.iter().position(|(field, ..)| field == "file") else {
        return Err(one());
    };
    let (_, filename, mime, payload) = parts[index].clone();
    let filename = filename.unwrap_or_default();
    let valid_name = !filename.is_empty()
        && filename != "."
        && filename != ".."
        && filename.chars().count() <= 255
        && !filename
            .chars()
            .any(|c| matches!(c, '/' | '\\' | '\x00'..='\x1f' | '\x7f'));
    if !valid_name || payload.is_empty() {
        return Err(refusal(400, BAD_FILE));
    }
    if payload.len() > service::ATTACHMENT_LIMIT {
        return Err(refusal(413, TOO_LARGE));
    }
    let caption = match parts.iter().find(|(field, ..)| field == "text") {
        Some((_, _, _, bytes)) => {
            String::from_utf8(bytes.clone()).map_err(|_| refusal(400, BAD_CAPTION))?
        }
        None => String::new(),
    };
    Ok((caption, (filename, mime, payload)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(parts: &[(&str, Option<&str>, &str, &[u8])]) -> (String, Vec<u8>) {
        let mut body = Vec::new();
        for (name, filename, mime, data) in parts {
            body.extend(b"--XyZ\r\n");
            let disposition = match filename {
                Some(f) => {
                    format!("Content-Disposition: form-data; name=\"{name}\"; filename=\"{f}\"\r\n")
                }
                None => format!("Content-Disposition: form-data; name=\"{name}\"\r\n"),
            };
            body.extend(disposition.as_bytes());
            if !mime.is_empty() {
                body.extend(format!("Content-Type: {mime}\r\n").as_bytes());
            }
            body.extend(b"\r\n");
            body.extend(*data);
            body.extend(b"\r\n");
        }
        body.extend(b"--XyZ--\r\n");
        ("multipart/form-data; boundary=XyZ".into(), body)
    }

    fn text(result: Result<(String, Upload), Refusal>) -> (u16, String) {
        match result {
            Ok(_) => (200, String::new()),
            Err(Refusal(code, text)) => (code, text),
        }
    }

    #[test]
    fn a_form_gives_one_file_and_its_caption_with_bytes_kept() {
        let bytes: &[u8] = b"\x00\x01binary\r\n--not-the-boundary\xff";
        let (kind, body) = form(&[
            ("text", None, "", "Here it is \u{2713}".as_bytes()),
            (
                "file",
                Some("report \\\"q\\\".pdf"),
                "application/pdf",
                bytes,
            ),
        ]);
        let (caption, (name, mime, data)) = parse_form(&kind, &body).ok().unwrap();
        assert_eq!(caption, "Here it is \u{2713}");
        assert_eq!(name, "report \"q\".pdf");
        assert_eq!(mime, "application/pdf");
        assert_eq!(data, bytes);
        // No caption, no part type.
        let (kind, body) = form(&[("file", Some("a.txt"), "", b"hi")]);
        let (caption, (_, mime, _)) = parse_form(&kind, &body).ok().unwrap();
        assert_eq!((caption.as_str(), mime.as_str()), ("", "text/plain"));
        // An encoded name.
        let body = b"--b\r\nContent-Disposition: form-data; name=\"file\"; filename*=utf-8''caf%C3%A9.txt\r\n\r\nx\r\n--b--";
        let (_, (name, ..)) = parse_form("multipart/form-data; boundary=\"b\"", body)
            .ok()
            .unwrap();
        assert_eq!(name, "caf\u{e9}.txt");
    }

    #[test]
    fn a_form_is_refused_with_pythons_texts() {
        let one = (400, ONE_FILE.to_string());
        let (kind, body) = form(&[("text", None, "", b"only words")]);
        assert_eq!(text(parse_form(&kind, &body)), one);
        let (kind, body) = form(&[("file", Some("a"), "", b"1"), ("file", Some("b"), "", b"2")]);
        assert_eq!(text(parse_form(&kind, &body)), one);
        let (kind, body) = form(&[("other", None, "", b"1")]);
        assert_eq!(text(parse_form(&kind, &body)), one);
        let (kind, mut body) = form(&[("file", Some("a"), "", b"1")]);
        body.truncate(body.len() - 9);
        assert_eq!(text(parse_form(&kind, &body)), one);
        assert_eq!(
            text(parse_form(
                "multipart/mixed; boundary=XyZ",
                &form(&[("file", Some("a"), "", b"1")]).1
            )),
            one
        );
        for name in ["", ".", "..", "a/b", "a\\\\b", "a\u{1}b"] {
            let (kind, body) = form(&[("file", Some(name), "", b"1")]);
            assert_eq!(
                text(parse_form(&kind, &body)),
                (400, BAD_FILE.into()),
                "{name:?}"
            );
        }
        let (kind, body) = form(&[("file", Some("a.txt"), "", b"")]);
        assert_eq!(text(parse_form(&kind, &body)), (400, BAD_FILE.into()));
        let (kind, body) = form(&[
            ("file", Some("a.txt"), "", b"1"),
            ("text", None, "", b"\xff"),
        ]);
        assert_eq!(text(parse_form(&kind, &body)), (400, BAD_CAPTION.into()));
        let (kind, body) = form(&[("file", Some(&"n".repeat(256)), "", b"1")]);
        assert_eq!(text(parse_form(&kind, &body)), (400, BAD_FILE.into()));
    }

    #[test]
    fn claims_only_the_dot_routes_the_core_serves() {
        let hex = "0123456789abcdef01234567";
        let other = format!("dot-{hex}");
        let get = Method::GET;
        let post = Method::POST;
        assert_eq!(claim(&get, "/api/status"), Some(Claim::Status));
        assert_eq!(claim(&get, "/api/dot/updates"), Some(Claim::Updates));
        assert_eq!(
            claim(&get, "/api/messages/dot"),
            Some(Claim::Messages("dot".into()))
        );
        assert_eq!(
            claim(&post, &format!("/api/messages/{other}")),
            Some(Claim::Send(other.clone()))
        );
        assert_eq!(
            claim(&get, &format!("/api/{other}/archive")),
            Some(Claim::Archive(other.clone()))
        );
        assert_eq!(
            claim(&get, "/api/dot/older"),
            Some(Claim::Older("dot".into()))
        );
        assert_eq!(
            claim(&post, "/api/dot/card"),
            Some(Claim::Card("dot".into()))
        );
        assert_eq!(
            claim(&post, "/api/dot/file"),
            Some(Claim::File("dot".into()))
        );
        assert_eq!(
            claim(&post, &format!("/api/dot/accounts/{other}/remove")),
            Some(Claim::Remove(other))
        );
        for (method, path) in [
            (&get, "/api/messages/instinct"),
            (&get, "/api/messages/dot-1234"),
            (&get, "/api/dot/profile"),
            (&get, "/api/dot/inspector"),
            (&post, "/api/dot/computer"),
            (&post, "/api/dot/pause"),
            (&get, "/api/dot/working-status"),
            (&post, "/api/dot/voice/start"),
            (&get, "/api/dot/kept-character"),
            (&post, "/api/dot/native/start"),
            (&post, "/api/dot/sign-in/device/start"),
            (&get, "/api/dot-character/entry"),
            (&post, "/api/transcribe"),
            (&post, "/api/status"),
            (&get, "/api/dot/card"),
            (&post, "/api/dot/archive"),
            (&get, "/api/dot/accounts/dot/remove"),
            (&get, "/api/session"),
        ] {
            assert_eq!(claim(method, path), None, "{method} {path}");
        }
    }

    #[test]
    fn queries_and_cookies_read_as_python_reads_them() {
        assert_eq!(query_value(Some("since=a%2Eb+c&x=1"), "since"), "a.b c");
        assert_eq!(query_value(Some("since=&since=2"), "since"), "2");
        assert_eq!(query_value(None, "since"), "");
        assert_eq!(query_value(Some("before=%zz%4"), "before"), "%zz%4");
        assert_eq!(
            cookie("a=1; inbox_session=tok; b=2", "inbox_session").as_deref(),
            Some("tok")
        );
        assert_eq!(cookie("inbox_sessions=x", "inbox_session"), None);
        assert!(same("abc", "abc") && !same("abc", "abd") && !same("abc", "ab"));
    }
}

#[cfg(test)]
mod served {
    //! The routes as the window meets them: through the core's own server, in front of a
    //! stand-in Agent Hub, with ChatGPT faked.
    use super::*;
    use crate::dot::fake::{Reply as Answer, Seen};
    use crate::dot::service::testing::{self, row, World};
    use sha2::Digest;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::Mutex;

    const TOKEN: &str = "session-token-1234";
    const HUB_STATUS: &str = r#"{"statuses": {"instinct": {"label": "Connected", "detail": "", "ready": true}, "dot": {"label": "legacy"}}, "fo": null}"#;

    /// A stand-in Agent Hub: `/api/session` sets the cookie, `/api/status` answers
    /// [`HUB_STATUS`], anything else the 404 it gives under `--no-dot`. It keeps every
    /// request line it is sent.
    fn hub() -> (u16, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let log = log.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut first = String::new();
                    reader.read_line(&mut first).unwrap();
                    let mut length = 0;
                    let mut host = String::new();
                    loop {
                        let mut line = String::new();
                        reader.read_line(&mut line).unwrap();
                        if line == "\r\n" || line.is_empty() {
                            break;
                        }
                        if let Some(value) = line.to_ascii_lowercase().strip_prefix("host:") {
                            host = value.trim().to_string();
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
                    let (status, extra, body) = if !host.starts_with("127.0.0.1:") {
                        (
                            "403 Forbidden",
                            String::new(),
                            r#"{"error": "Open the inbox using its loopback URL."}"#.to_string(),
                        )
                    } else if first.starts_with("GET /api/session ") {
                        ("200 OK", format!("Set-Cookie: inbox_session={TOKEN}; HttpOnly; SameSite=Lax; Path=/\r\n"), r#"{"service":"agent-hub"}"#.to_string())
                    } else if first.starts_with("GET /api/status") {
                        ("200 OK", String::new(), HUB_STATUS.to_string())
                    } else {
                        (
                            "404 Not Found",
                            String::new(),
                            r#"{"error": "This inbox route does not exist."}"#.to_string(),
                        )
                    };
                    let mut stream = stream;
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\nX-Hub: yes\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        (port, seen)
    }

    struct Served {
        port: u16,
        hub: Arc<Mutex<Vec<String>>>,
        world: World,
        http: reqwest::Client,
    }

    fn serve(world: World, dot: bool) -> Served {
        let (hub_port, hub) = hub();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let core =
            dot.then(|| DotCore::new(world.service.clone(), vec!["http://127.0.0.1:1421".into()]));
        crate::core::start_with(listener, hub_port, core).unwrap();
        Served {
            port,
            hub,
            world,
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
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
            (
                self.status,
                self.json()["error"].as_str().unwrap_or("").to_string(),
            )
        }
    }

    impl Served {
        fn url(&self, path: &str) -> String {
            format!("http://127.0.0.1:{}{path}", self.port)
        }

        async fn send(&self, request: reqwest::RequestBuilder) -> Got {
            let response = request.send().await.unwrap();
            Got {
                status: response.status().as_u16(),
                headers: response.headers().clone(),
                body: response.bytes().await.unwrap().to_vec(),
            }
        }

        async fn get(&self, path: &str) -> Got {
            self.send(
                self.http
                    .get(self.url(path))
                    .header("cookie", format!("theme=dark; inbox_session={TOKEN}")),
            )
            .await
        }

        async fn post(&self, path: &str, body: Value) -> Got {
            self.send(
                self.http
                    .post(self.url(path))
                    .header("cookie", format!("inbox_session={TOKEN}"))
                    .header("origin", format!("http://127.0.0.1:{}", self.port))
                    .header("content-type", "application/json")
                    .body(body.to_string()),
            )
            .await
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        testing::runtime()
    }

    fn echo_send(seen: &Seen) -> Answer {
        let body: Value = serde_json::from_str(&seen.body).unwrap_or(Value::Null);
        Answer::json(
            200,
            json!({"id": "sent-1", "request_id": body["request_id"]}),
        )
    }

    #[test]
    fn with_the_switch_off_dot_routes_reach_agent_hub_unchanged() {
        let rt = runtime();
        rt.block_on(async {
            let off = serve(testing::world(false, |_| None), false);
            let (hub_port, _) = hub();
            let direct = reqwest::Client::builder().no_proxy().build().unwrap();
            for (method, path) in [
                ("GET", "/api/status"),
                ("GET", "/api/messages/dot"),
                ("POST", "/api/messages/dot"),
                ("GET", "/api/dot/updates?since=x"),
                ("POST", "/api/dot/card"),
                ("GET", "/api/dot/archive"),
            ] {
                let through = off
                    .send(
                        off.http
                            .request(method.parse().unwrap(), off.url(path))
                            .body("{}"),
                    )
                    .await;
                let response = direct
                    .request(
                        method.parse().unwrap(),
                        format!("http://127.0.0.1:{hub_port}{path}"),
                    )
                    .body("{}")
                    .send()
                    .await
                    .unwrap();
                assert_eq!(through.status, response.status().as_u16(), "{path}");
                let mut theirs = response.headers().clone();
                let body = response.bytes().await.unwrap().to_vec();
                assert_eq!(through.body, body, "{method} {path}");
                let mut ours = through.headers.clone();
                ours.remove("date");
                theirs.remove("date");
                assert_eq!(ours, theirs, "{method} {path}");
            }
            assert_eq!(off.hub.lock().unwrap().len(), 6);
            // Nothing asked ChatGPT.
            assert!(off.world.fake.seen().is_empty());
        });
    }

    #[test]
    fn claimed_routes_keep_agent_hubs_request_rules() {
        let rt = runtime();
        rt.block_on(async {
            let on = serve(testing::world(false, |_| None), true);
            let wrong_host = on
                .send(
                    on.http
                        .get(on.url("/api/messages/dot"))
                        .header("host", "localhost:9")
                        .header("cookie", format!("inbox_session={TOKEN}")),
                )
                .await;
            assert_eq!(wrong_host.error(), (403, WRONG_HOST.into()));
            let no_cookie = on.send(on.http.get(on.url("/api/messages/dot"))).await;
            assert_eq!(no_cookie.error(), (403, NO_SESSION.into()));
            let wrong = on
                .send(
                    on.http
                        .get(on.url("/api/dot/updates"))
                        .header("cookie", "inbox_session=nope"),
                )
                .await;
            assert_eq!(wrong.error(), (403, NO_SESSION.into()));
            let no_origin = on
                .send(
                    on.http
                        .post(on.url("/api/dot/card"))
                        .header("cookie", format!("inbox_session={TOKEN}"))
                        .header("content-type", "application/json")
                        .body("{}"),
                )
                .await;
            assert_eq!(no_origin.error(), (403, WRONG_ORIGIN.into()));
            let other_origin = on
                .send(
                    on.http
                        .post(on.url("/api/dot/card"))
                        .header("cookie", format!("inbox_session={TOKEN}"))
                        .header("origin", "http://127.0.0.1:9999")
                        .header("content-type", "application/json")
                        .body("{}"),
                )
                .await;
            assert_eq!(other_origin.error(), (403, WRONG_ORIGIN.into()));
            // The dev frontend may write.
            let vite = on
                .send(
                    on.http
                        .post(on.url("/api/dot/card"))
                        .header("cookie", format!("inbox_session={TOKEN}"))
                        .header("origin", "http://127.0.0.1:1421")
                        .header("content-type", "application/json")
                        .body("{}"),
                )
                .await;
            assert_eq!(vite.error(), (400, BAD_CARD.into()));
            let bodies: [(&str, &str, &str); 5] = [
                ("text/plain", "{}", SMALL_JSON),
                ("application/json", "", SMALL_JSON),
                ("application/json; charset=utf-8", "{nope", BAD_JSON),
                ("application/json", "[1]", NOT_OBJECT),
                ("application/json", &"x".repeat(70_001), SMALL_JSON),
            ];
            for (kind, body, text) in bodies {
                let got = on
                    .send(
                        on.http
                            .post(on.url("/api/dot/file"))
                            .header("cookie", format!("inbox_session={TOKEN}"))
                            .header("origin", format!("http://127.0.0.1:{}", on.port))
                            .header("content-type", kind)
                            .body(body.to_string()),
                    )
                    .await;
                assert_eq!(got.error(), (400, text.into()), "{kind} {}", body.len());
            }
            let got = on.get("/api/dot/updates?since=").await;
            assert_eq!(
                got.headers["content-type"],
                "application/json; charset=utf-8"
            );
            assert_eq!(got.headers["cache-control"], "no-store");
            assert_eq!(got.headers["referrer-policy"], "no-referrer");
            assert_eq!(got.headers["x-content-type-options"], "nosniff");
            assert_eq!(
                got.headers["content-security-policy"],
                "default-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'"
            );
            let long = on
                .get(&format!("/api/dot/updates?since={}", "a".repeat(513)))
                .await;
            assert_eq!(long.error(), (400, BAD_UPDATES_CURSOR.into()));
            // The session was asked of Agent Hub once, with the window's Host.
            let asked: Vec<String> = on
                .hub
                .lock()
                .unwrap()
                .iter()
                .filter(|l| l.contains("/api/session"))
                .cloned()
                .collect();
            assert_eq!(asked.len(), 1, "{asked:?}");
            // Routes not ported stay with Agent Hub.
            let profile = on.get("/api/dot/profile").await;
            assert_eq!(
                profile.error(),
                (404, "This inbox route does not exist.".into())
            );
            assert_eq!(profile.headers["x-hub"], "yes");
        });
    }

    #[test]
    fn status_adds_every_dot_account_to_agent_hubs_reply() {
        let rt = runtime();
        rt.block_on(async {
            let on = serve(testing::world(true, |_| None), true);
            let second = testing::second_route(&on.world);
            let got = on.get("/api/status").await;
            assert_eq!(got.status, 200);
            assert_eq!(got.headers["x-hub"], "yes");
            let body = got.json();
            assert_eq!(body["fo"], Value::Null);
            assert_eq!(body["statuses"]["instinct"]["label"], "Connected");
            assert_eq!(body["statuses"]["dot"]["label"], "Connected");
            assert_eq!(body["statuses"]["dot"]["dotNumber"], 1);
            assert_eq!(body["statuses"][&second]["dotNumber"], 2);
            assert_eq!(
                body["statuses"][&second]["dotProfile"]["accountLabel"],
                "Account 2"
            );
            // A refusal from Agent Hub passes through untouched.
            let refused = on
                .send(
                    on.http
                        .get(on.url("/api/status"))
                        .header("host", "localhost:1"),
                )
                .await;
            assert_eq!(refused.error(), (403, WRONG_HOST.into()));
            assert_eq!(refused.json().as_object().unwrap().len(), 1);
        });
    }

    #[test]
    fn messages_read_and_send_text_through_chatgpt() {
        let rt = runtime();
        rt.block_on(async {
            let rows = json!({"items": [
                row("hi", "2026-12-01T11:00:00Z", "U", json!({"text": "Hello"})),
                row("yo", "2026-12-01T11:00:01Z", "dot-A", json!({"text": "Hi!"})),
            ]});
            let on = serve(testing::world(false, move |seen| {
                if seen.path() == "/backend-api/messaging/rooms/room-A/messages" {
                    return Some(if seen.method == "POST" { echo_send(seen) } else { Answer::json(200, rows.clone()) });
                }
                None
            }), true);
            let got = on.get("/api/messages/dot").await;
            assert_eq!(got.status, 200);
            assert_eq!(got.json(), json!([
                {"id": "dot-history:hi", "text": "Hello", "self": true, "timestamp": "2026-12-01T11:00:00Z"},
                {"id": "dot-history:yo", "text": "Hi!", "self": false, "timestamp": "2026-12-01T11:00:01Z"},
            ]));
            let sent = on.post("/api/messages/dot", json!({"text": "  Hey Dot  "})).await;
            assert_eq!((sent.status, sent.json()), (200, json!({"queued": false})));
            let posted: Vec<Seen> = on.world.fake.seen().into_iter().filter(|s| s.method == "POST").collect();
            let body: Value = serde_json::from_str(&posted[0].body).unwrap();
            assert_eq!(body["content"], json!({"text": "Hey Dot"}));
            assert_eq!(body["request_id"], body["idempotency_token"]);
            for bad in [json!({"text": "   "}), json!({"text": 5}), json!({}), json!({"text": "x".repeat(10_001)})] {
                let got = on.post("/api/messages/dot", bad).await;
                assert_eq!(got.error(), (400, super::super::chatgpt::BAD_TEXT.into()));
            }
            let gone = on.post(&format!("/api/messages/dot-{}", "e".repeat(24)), json!({"text": "hi"})).await;
            assert_eq!(gone.error(), (409, service::NO_LONGER_LINKED.into()));
        });
    }

    #[test]
    fn an_attachment_is_uploaded_then_sent_with_its_caption() {
        let rt = runtime();
        rt.block_on(async {
            let on = serve(testing::world(true, |seen| {
                if seen.path().ends_with("/rooms/room-B/files") {
                    return Some(Answer::json(200, json!({"id": "file-9", "status": "success"})));
                }
                if seen.path().ends_with("/rooms/room-B/messages") && seen.method == "POST" {
                    return Some(echo_send(seen));
                }
                None
            }), true);
            let second = testing::second_route(&on.world);
            let bytes: Vec<u8> = (0..=255u8).cycle().take(3000).collect();
            let mut form = b"------WebKitFormBoundaryQ\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\nthe notes\r\n------WebKitFormBoundaryQ\r\nContent-Disposition: form-data; name=\"file\"; filename=\"notes.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n".to_vec();
            form.extend(&bytes);
            form.extend(b"\r\n------WebKitFormBoundaryQ--\r\n");
            let got = on.send(on.http.post(on.url(&format!("/api/messages/{second}")))
                .header("cookie", format!("inbox_session={TOKEN}"))
                .header("origin", format!("http://127.0.0.1:{}", on.port))
                .header("content-type", "multipart/form-data; boundary=----WebKitFormBoundaryQ")
                .body(form)).await;
            assert_eq!((got.status, got.json()), (200, json!({"queued": false})));
            let seen = on.world.fake.seen();
            let upload = seen.iter().find(|s| s.path().ends_with("/files")).unwrap();
            assert!(upload.header("content-type").unwrap().starts_with("multipart/form-data; boundary=clovy-"));
            assert!(upload.body.contains("filename=\"notes.bin\""));
            let message = seen.iter().find(|s| s.method == "POST" && s.path().ends_with("/messages")).unwrap();
            let body: Value = serde_json::from_str(&message.body).unwrap();
            assert_eq!(body["content"], json!({"text": "the notes", "attachments": [{"type": "file", "file_id": "file-9"}]}));
            // Nothing reached the primary account's room.
            assert!(!seen.iter().any(|s| s.target.contains("room-A") && s.method == "POST"));
            let huge = on.send(on.http.post(on.url(&format!("/api/messages/{second}")))
                .header("cookie", format!("inbox_session={TOKEN}"))
                .header("origin", format!("http://127.0.0.1:{}", on.port))
                .header("content-type", "multipart/form-data; boundary=x")
                .header("content-length", (service::ATTACHMENT_LIMIT + 65_537).to_string())
                .body("")).await;
            assert_eq!(huge.error(), (413, TOO_LARGE.into()));
        });
    }

    #[test]
    fn cards_answer_questions_and_confirmations_the_way_chatgpt_takes_them() {
        let picker = {
            let mut picker = row(
                "pick",
                "2026-12-01T11:00:02Z",
                "dot-A",
                json!({"text": "Which?"}),
            );
            picker["message_metadata"] = json!({"option_picker": {"options": ["Red", "Blue"]}});
            picker
        };
        let rows = json!({"items": [
            row("ask", "2026-12-01T11:00:00Z", "dot-A", json!({"elicitation": {"request_id": "r", "thread_id": "t", "status": "pending", "params": {
                "threadId": "t", "message": "Pick one", "requestedSchema": {"type": "object", "properties": {
                    "pick": {"type": "string", "enum": ["a", "b"], "enumNames": ["Apples", "Bananas"]}}}}}})),
            row("tool", "2026-12-01T11:00:01Z", "dot-A", json!({"elicitation": {"request_id": "r", "thread_id": "t", "status": "pending", "params": {
                "threadId": "t", "message": "Run it?", "requestedSchema": {"type": "object", "properties": {}},
                "_meta": {"codex_approval_kind": "mcp_tool_call", "persist": ["session"]}}}})),
            picker,
            row("said", "2026-12-01T11:00:03Z", "U", json!({"text": "plain"})),
        ]});
        let rt = runtime();
        rt.block_on(async {
            let on = serve(testing::world(false, move |seen| {
                let path = seen.path();
                if path == "/backend-api/messaging/rooms/room-A/messages" {
                    return Some(if seen.method == "POST" { echo_send(seen) } else { Answer::json(200, rows.clone()) });
                }
                if path.ends_with("/elicitation") {
                    assert_eq!(seen.target.split('?').nth(1), Some("inspect=true"));
                    return Some(Answer::json(200, json!({"request_fingerprint": "fp-1", "can_respond": true, "runtime_status": "pending"})));
                }
                if path.ends_with("/elicitation/response") {
                    return Some(Answer::json(200, json!({"status": "applied"})));
                }
                None
            }), true);
            // The window reads the cards first.
            let messages = on.get("/api/messages/dot").await.json();
            assert_eq!(messages[0]["event"]["ask"], "question");
            assert_eq!(messages[1]["event"], json!({"type": "ask", "ask": "approval", "title": "Run it?", "always": false, "session": true}));
            let answered = |path: &str| -> Vec<Value> {
                on.world.fake.seen().iter().filter(|s| s.path().ends_with(path) && s.method == "POST")
                    .map(|s| serde_json::from_str(&s.body).unwrap()).collect()
            };
            let got = on.post("/api/dot/card", json!({"entryId": "dot-history:ask", "action": "answer", "value": "choice-2"})).await;
            assert_eq!((got.status, got.json()), (200, json!({"sent": true})));
            assert_eq!(answered("/messages/ask/elicitation/response"), vec![json!({"request_fingerprint": "fp-1",
                "result": {"action": "accept", "content": {"pick": "b"}, "_meta": null}})]);
            on.post("/api/dot/card", json!({"entryId": "dot-history:ask", "action": "dismiss"})).await;
            assert_eq!(answered("/messages/ask/elicitation/response")[1]["result"], json!({"action": "decline", "content": null, "_meta": null}));
            on.post("/api/dot/card", json!({"entryId": "dot-history:tool", "action": "session"})).await;
            on.post("/api/dot/card", json!({"entryId": "dot-history:tool", "action": "approve"})).await;
            on.post("/api/dot/card", json!({"entryId": "dot-history:tool", "action": "deny"})).await;
            let tool = answered("/messages/tool/elicitation/response");
            assert_eq!(tool[0]["result"], json!({"action": "accept", "content": {"approved": true}, "_meta": {"persist": "session"}}));
            assert_eq!(tool[1]["result"], json!({"action": "accept", "content": {"approved": true}, "_meta": null}));
            assert_eq!(tool[2]["result"], json!({"action": "decline", "content": null, "_meta": null}));
            // Not offered, so not sent.
            let always = on.post("/api/dot/card", json!({"entryId": "dot-history:tool", "action": "always"})).await;
            assert_eq!(always.error(), (409, service::IN_CHATGPT.into()));
            let dismiss = on.post("/api/dot/card", json!({"entryId": "dot-history:tool", "action": "dismiss"})).await;
            assert_eq!(dismiss.error(), (409, service::IN_CHATGPT.into()));
            // An option picker is answered with a reply naming the option.
            let got = on.post("/api/dot/card", json!({"entryId": "dot-history:pick", "action": "answer", "value": "choice-2"})).await;
            assert_eq!(got.status, 200);
            let reply = answered("/rooms/room-A/messages").pop().unwrap();
            assert_eq!(reply["content"], json!({"text": "Blue"}));
            assert_eq!(reply["reply_to"], json!({"message_id": "pick"}));
            assert_eq!(reply["message_metadata"], json!({"option_picker": {"selection": 1}}));
            for (body, expected) in [
                (json!({"entryId": "dot-history:said", "action": "answer", "value": "choice-1"}), (409, service::NOT_WAITING)),
                (json!({"entryId": "elsewhere", "action": "answer"}), (409, service::NOT_WAITING)),
                (json!({"entryId": "dot-history:ask", "action": "answer", "value": "choice-9"}), (409, service::IN_CHATGPT)),
                (json!({"entryId": "dot-history:ask", "action": "shout"}), (400, BAD_CARD)),
                (json!({"entryId": "dot-history:ask", "action": "answer", "extra": 1}), (400, BAD_CARD)),
                (json!({"entryId": 4, "action": "answer"}), (400, BAD_CARD)),
                (json!({"entryId": "dot-history:ask", "action": "answer", "value": 2}), (400, BAD_CARD)),
            ] {
                let got = on.post("/api/dot/card", body.clone()).await;
                assert_eq!(got.error(), (expected.0, expected.1.to_string()), "{body}");
            }
        });
    }

    #[test]
    fn a_question_chatgpt_closed_is_no_longer_waiting() {
        let rows = json!({"items": [row("ask", "2026-12-01T11:00:00Z", "dot-A", json!({"elicitation": {"request_id": "r", "thread_id": "t", "status": "pending", "params": {
            "threadId": "t", "message": "Pick", "requestedSchema": {"type": "object", "properties": {
                "pick": {"type": "string", "enum": ["a"]}}}}}}))]});
        let rt = runtime();
        rt.block_on(async {
            let on = serve(
                testing::world(false, move |seen| {
                    if seen.path().ends_with("/room-A/messages") {
                        return Some(Answer::json(200, rows.clone()));
                    }
                    if seen.path().ends_with("/elicitation") {
                        return Some(Answer::json(
                            200,
                            json!({"request_fingerprint": "fp", "can_respond": false}),
                        ));
                    }
                    None
                }),
                true,
            );
            let got = on
                .post(
                    "/api/dot/card",
                    json!({"entryId": "dot-history:ask", "action": "answer", "value": "choice-1"}),
                )
                .await;
            assert_eq!(got.error(), (409, service::NOT_WAITING.into()));
            assert!(!on
                .world
                .fake
                .seen()
                .iter()
                .any(|s| s.path().ends_with("/response")));
        });
    }

    #[test]
    fn a_file_is_downloaded_privately_and_opened() {
        let rt = runtime();
        let rows = json!({"items": [
            row("doc", "2026-12-01T11:00:00Z", "dot-A", json!({"text": "Here", "attachments": [
                {"file_id": "f-1", "name": "plan.pdf"}, {"file_id": "f-2", "name": "run.sh"}, {"file_id": "f-3", "name": "big.mov", "size_bytes": 60 << 20}]})),
        ]});
        rt.block_on(async {
            let on = serve(testing::world(false, move |seen| {
                let path = seen.path();
                if path.ends_with("/room-A/messages") {
                    return Some(Answer::json(200, rows.clone()));
                }
                if let Some(id) = path.strip_prefix("/backend-api/messaging/rooms/room-A/files/") {
                    let origin = seen.header("host").unwrap_or("").to_string();
                    return Some(Answer::json(200, json!({"name": "x", "mime_type": "application/pdf",
                        "download_url": format!("http://{origin}/backend-api/estuary/content?id={id}")})));
                }
                if path == "/backend-api/estuary/content" {
                    return Some(Answer { status: 200, headers: vec![], body: "%PDF-1.7 bytes".into() });
                }
                None
            }), true);
            let got = on.post("/api/dot/file", json!({"entryId": "dot-history:doc"})).await;
            assert_eq!((got.status, got.json()), (200, json!({"name": "plan.pdf", "opened": true})));
            let digest = sha2::Sha256::digest(b"dot/dot-history:doc");
            let folder: String = digest.iter().map(|b| format!("{b:02x}")).collect::<String>()[..24].to_string();
            let path = on.world.dir.join("files").join(&folder).join("plan.pdf");
            assert_eq!(std::fs::read(&path).unwrap(), b"%PDF-1.7 bytes");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            }
            // A script is shown in Finder, never run.
            let got = on.post("/api/dot/file", json!({"entryId": "dot-history:doc#1"})).await;
            assert_eq!(got.json(), json!({"name": "run.sh", "opened": false}));
            let ran = on.world.ran.0.lock().unwrap().clone();
            if cfg!(target_os = "macos") {
                assert_eq!(ran[0][..3], ["/usr/bin/xattr", "-w", "com.apple.quarantine"]);
                assert_eq!(ran[1], vec!["/usr/bin/open".to_string(), path.to_string_lossy().into_owned()]);
                assert_eq!(ran[3][..2], ["/usr/bin/open", "-R"]);
            }
            let big = on.post("/api/dot/file", json!({"entryId": "dot-history:doc#2"})).await;
            assert_eq!(big.error(), (409, service::FILE_TOO_LARGE.into()));
            for entry in ["dot-history:doc#3", "dot-history:nope", "$matrix-event"] {
                let got = on.post("/api/dot/file", json!({"entryId": entry})).await;
                assert_eq!(got.error(), (409, service::CANNOT_OPEN.into()), "{entry}");
            }
            let got = on.post("/api/dot/file", json!({"entryId": "dot-history:doc", "more": 1})).await;
            assert_eq!(got.error(), (400, ONE_ENTRY.into()));
        });
    }

    #[test]
    fn history_updates_and_removal_answer_with_the_contracts_shapes() {
        let rt = runtime();
        rt.block_on(async {
            let on = serve(
                testing::world(true, |seen| {
                    seen.path()
                        .ends_with("/messages")
                        .then(|| Answer::json(200, json!({"items": []})))
                }),
                true,
            );
            let second = testing::second_route(&on.world);
            let archive = on.get(&format!("/api/{second}/archive")).await;
            assert_eq!(
                (archive.status, archive.json()),
                (200, json!({"messages": [], "before": null}))
            );
            let older = on.get("/api/dot/older?before=").await;
            assert_eq!(
                (older.status, older.json()),
                (200, json!({"messages": [], "before": ""}))
            );
            let first = on.get("/api/dot/updates").await.json();
            assert_eq!(first["changed"], json!(["dot", second.clone()]));
            assert_eq!(
                first["typing"],
                json!({"dot": false, second.clone(): false})
            );
            let removed = on
                .post(&format!("/api/dot/accounts/{second}/remove"), json!({}))
                .await;
            assert_eq!(
                (removed.status, removed.json()),
                (200, json!({"removed": true}))
            );
            let again = on
                .post(&format!("/api/dot/accounts/{second}/remove"), json!({}))
                .await;
            assert_eq!(
                again.error(),
                (409, super::super::accounts::NOT_HERE.into())
            );
            let status = on.get("/api/status").await.json();
            assert!(status["statuses"].get(&second).is_none());
        });
    }
}
