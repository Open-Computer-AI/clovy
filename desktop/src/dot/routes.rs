//! The window's Dot routes, answered by the core. Every request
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

pub(crate) fn full(bytes: Bytes) -> Body {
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
const NATIVE_ONLY: &str = "Start Dot sign-in from the desktop app.";
const NO_AVATAR: &str = "The Dot avatar is unavailable.";
const NO_KEPT: &str = "Your own character is not available.";
const NO_ENGINE_FILE: &str = "Character engine asset is not available.";
const NO_CHARACTER: &str = "That character is not available.";
/// The frame page that draws a character, and every file it loads, may only reach the
/// window's own origin.
const ENGINE_CSP: &str = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; \
    style-src 'self'; connect-src 'self'; worker-src 'self'; \
    img-src 'self' data: blob:; base-uri 'none'; frame-ancestors 'self'";
const CHARACTER_CACHE: &str = "private, max-age=300";
const BAD_AUDIO: &str = "The audio payload could not be decoded.";
const NO_AUDIO: &str = "No audio was recorded.";
const LONG_AUDIO: &str = "The recording is too long. Try a shorter clip.";
const NO_TRANSCRIBER: &str = "Connect a Dot (ChatGPT) or Grok account to transcribe speech.";
/// `/api/transcribe` takes up to 16 MiB of JSON.
const TRANSCRIBE_LIMIT: usize = 16 << 20;
/// The sign-in steps the Tauri shell sends with the process secret.
const NATIVE: [&str; 9] = [
    "start",
    "finish",
    "local",
    "import",
    "device/start",
    "device/status",
    "device/cancel",
    "device/open",
    "window/closed",
];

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
    /// `POST /api/dot/native/<step>`: a sign-in step from the Tauri shell.
    Native(String),
    Inspector(String),
    Wake(String),
    Pause(String),
    WorkingStatus(String),
    Computer(String),
    Voice(String, String),
    Profile(String),
    KeptCharacter(String),
    Avatar(String, String),
    /// `POST /api/transcribe`: ChatGPT first, then Agent Hub (which has Grok).
    Transcribe,
    /// `GET /api/dot-character/entry`: the 3D engine's frame and the preset characters.
    CharacterEntry,
    /// `GET /api/dot-character/<rel>`: one of the 3D engine's files, for the frame.
    EngineFile(String),
    /// `GET /api/dot-characters/<name>.png`: a preset character's portrait.
    Portrait(String),
}

/// A preset character's name in its portrait's path: 1 to 40 of `a-z`, `0-9` and `_`.
fn character_name(name: &str) -> bool {
    (1..=40).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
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
    if path == "/api/transcribe" {
        return post.then_some(Claim::Transcribe);
    }
    if let Some(rel) = path.strip_prefix("/api/dot-character/") {
        return get.then(|| match rel {
            "entry" => Claim::CharacterEntry,
            rel => Claim::EngineFile(rel.into()),
        });
    }
    if let Some(name) = path
        .strip_prefix("/api/dot-characters/")
        .and_then(|rest| rest.strip_suffix(".png"))
        .filter(|name| character_name(name))
    {
        return get.then(|| Claim::Portrait(name.into()));
    }
    if let Some(step) = path
        .strip_prefix("/api/dot/native/")
        .filter(|step| NATIVE.contains(step))
    {
        return post.then(|| Claim::Native(step.into()));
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
    if let Some(key) = action.strip_prefix("avatar/") {
        let hex = key.len() == 64 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        return (get && hex).then(|| Claim::Avatar(route, key.into()));
    }
    if let Some(step) = action.strip_prefix("voice/") {
        let known = matches!(step, "start" | "attach" | "stop");
        return (post && known).then(|| Claim::Voice(route, step.into()));
    }
    match (action, get, post) {
        ("archive", true, _) => Some(Claim::Archive(route)),
        ("older", true, _) => Some(Claim::Older(route)),
        ("card", _, true) => Some(Claim::Card(route)),
        ("file", _, true) => Some(Claim::File(route)),
        ("inspector", true, _) => Some(Claim::Inspector(route)),
        ("computer/wake", _, true) => Some(Claim::Wake(route)),
        ("pause", _, true) => Some(Claim::Pause(route)),
        ("working-status", true, _) => Some(Claim::WorkingStatus(route)),
        ("computer", _, true) => Some(Claim::Computer(route)),
        ("profile", true, _) | ("profile", _, true) => Some(Claim::Profile(route)),
        ("kept-character", true, _) => Some(Claim::KeptCharacter(route)),
        _ => None,
    }
}

/// A failure the window shows.
pub(crate) struct Refusal(pub(crate) u16, pub(crate) String);

impl From<DotError> for Refusal {
    fn from(error: DotError) -> Self {
        Self(error.status, error.text)
    }
}

pub(crate) fn refusal(status: u16, text: &str) -> Refusal {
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

pub(crate) fn error_reply(Refusal(status, text): Refusal) -> Reply {
    reply(status, &json!({ "error": text }))
}

/// A picture, with the headers Agent Hub's `respond` adds.
fn picture(kind: &'static str, image: Vec<u8>) -> Reply {
    let mut response = reply(200, &Value::Null);
    *response.body_mut() = Full::new(Bytes::from(image));
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(kind));
    response
}

/// A preset character's portrait, which the window may keep for five minutes.
fn portrait(image: Vec<u8>) -> Reply {
    let mut response = picture("image/png", image);
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static(CHARACTER_CACHE));
    response
}

/// One of the 3D engine's files, isolated as its frame needs (`SharedArrayBuffer` and
/// WebAssembly ask for cross-origin isolation).
fn engine_file(kind: &'static str, data: Vec<u8>) -> Reply {
    let mut response = picture(kind, data);
    let headers = response.headers_mut();
    headers.insert("cache-control", HeaderValue::from_static(CHARACTER_CACHE));
    headers.insert(
        "content-security-policy",
        HeaderValue::from_static(ENGINE_CSP),
    );
    headers.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        "cross-origin-embedder-policy",
        HeaderValue::from_static("require-corp"),
    );
    headers.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    response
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

/// Agent Hub's first rule: the request names the window's loopback address (or the core's
/// private one for Agent Hub).
fn loopback_host(request: &Request<Incoming>, public: u16, hub_port: u16) -> Result<(), Refusal> {
    let host = request.headers().get(HOST).and_then(|h| h.to_str().ok());
    let hosts = [
        format!("127.0.0.1:{public}"),
        format!("127.0.0.1:{hub_port}"),
    ];
    if host.is_some_and(|host| hosts.iter().any(|h| h == host)) {
        Ok(())
    } else {
        Err(refusal(403, WRONG_HOST))
    }
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |diff, (x, y)| diff | (x ^ y))
            == 0
}

type Hub = Client<HttpConnector, Empty<Bytes>>;
type HubWithBody = Client<HttpConnector, Full<Bytes>>;

/// The core's Dot routes, over a [`Service`].
pub struct DotCore {
    service: Arc<Service>,
    /// Write origins besides the window's own: the dev frontend.
    origins: Vec<String>,
    hub: Hub,
    hub_with_body: HubWithBody,
    session: tokio::sync::Mutex<(Option<String>, Option<Instant>)>,
    /// The process secret the Tauri shell sends as `X-Mossline-Native`.
    native_key: Option<String>,
    /// The core's Grok, which transcribes for Grok.
    grok: std::sync::OnceLock<Arc<crate::grok::service::Grok>>,
}

impl DotCore {
    pub fn new(
        service: Arc<Service>,
        origins: Vec<String>,
        native_key: Option<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            service,
            origins,
            hub: Client::builder(TokioExecutor::new()).build_http(),
            hub_with_body: Client::builder(TokioExecutor::new()).build_http(),
            session: tokio::sync::Mutex::new((None, None)),
            native_key: native_key.filter(|key| !key.is_empty()),
            grok: std::sync::OnceLock::new(),
        })
    }

    /// Transcribe for Grok with the core's Grok from now on.
    pub fn use_grok(&self, grok: Arc<crate::grok::service::Grok>) {
        let _ = self.grok.set(grok);
    }

    /// The write origins besides the window's own.
    pub fn origins(&self) -> &[String] {
        &self.origins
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
    pub(crate) async fn admit(
        &self,
        request: &Request<Incoming>,
        public: u16,
        hub_port: u16,
    ) -> Result<(), Refusal> {
        loopback_host(request, public, hub_port)?;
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

    /// The rules of a sign-in step from the Tauri shell: the loopback Host, then the process
    /// secret, refused with `refused`.
    pub(crate) fn admit_native(
        &self,
        request: &Request<Incoming>,
        public: u16,
        hub_port: u16,
        refused: &str,
    ) -> Result<(), Refusal> {
        loopback_host(request, public, hub_port)?;
        let given = request
            .headers()
            .get("x-mossline-native")
            .and_then(|key| key.to_str().ok())
            .unwrap_or("");
        match &self.native_key {
            Some(key) if same(key, given) => Ok(()),
            _ => Err(refusal(403, refused)),
        }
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

    /// How many Dots are ready now.
    pub fn ready_count(&self) -> usize {
        self.service.ready_count()
    }

    /// Answers a claimed route other than [`Claim::Status`].
    pub async fn answer(
        &self,
        request: Request<Incoming>,
        claim: Claim,
        public: u16,
        hub_port: u16,
    ) -> Reply {
        if let Claim::Native(step) = &claim {
            // The shell's sign-in steps carry the process secret instead of a session.
            return match self.native(request, step, public, hub_port).await {
                Ok(body) => reply(200, &body),
                Err(refused) => error_reply(refused),
            };
        }
        let service = &self.service;
        // The character frame and its engine files need only the loopback Host, as Agent
        // Hub served them: they are the ChatGPT app's own files, not the person's.
        match &claim {
            Claim::CharacterEntry => {
                return match loopback_host(&request, public, hub_port) {
                    Ok(()) => reply(200, &service.character_entry()),
                    Err(refused) => error_reply(refused),
                };
            }
            Claim::EngineFile(rel) => {
                return match loopback_host(&request, public, hub_port) {
                    Err(refused) => error_reply(refused),
                    Ok(()) => match service.engine_file(rel) {
                        Some((kind, data)) => engine_file(kind, data),
                        None => error_reply(refusal(404, NO_ENGINE_FILE)),
                    },
                };
            }
            _ => {}
        }
        if let Err(refused) = self.admit(&request, public, hub_port).await {
            return error_reply(refused);
        }
        match claim {
            Claim::Portrait(name) => {
                return match service.portrait(&name) {
                    Some(image) => portrait(image),
                    None => error_reply(refusal(404, NO_CHARACTER)),
                }
            }
            Claim::Avatar(route, key) => {
                return match service.avatar(&route, &key).await {
                    Some((kind, image)) => picture(kind, image),
                    None => error_reply(refusal(404, NO_AVATAR)),
                }
            }
            Claim::KeptCharacter(route) => {
                return match service.kept_picture(&route) {
                    Some((kind, image)) => picture(kind, image),
                    None => error_reply(refusal(404, NO_KEPT)),
                }
            }
            Claim::Transcribe => return self.transcribe(request, hub_port).await,
            _ => {}
        }
        match self.route(request, claim).await {
            Ok(body) => reply(200, &body),
            Err(refused) => error_reply(refused),
        }
    }

    /// `/api/dot/native/<step>`: the loopback Host, then the process secret.
    async fn native(
        &self,
        request: Request<Incoming>,
        step: &str,
        public: u16,
        hub_port: u16,
    ) -> Result<Value, Refusal> {
        self.admit_native(&request, public, hub_port, NATIVE_ONLY)?;
        let service = &self.service;
        Ok(match step {
            "start" => service.begin_window(),
            "finish" => {
                let body = read_body(request).await?;
                let none = Value::Null;
                let access = body.get("accessToken").unwrap_or(&none);
                let session = body.get("sessionToken").unwrap_or(&none);
                service.finish_window(access, session).await?
            }
            "local" => service.local(),
            "import" => service.import_local().await?,
            "device/start" => service.device_start().await?,
            "device/status" => service.device_status(),
            "device/open" => service.device_open().await,
            "device/cancel" => service.device_cancel(),
            "window/closed" => service.window_closed(),
            _ => return Err(refusal(404, "This inbox route does not exist.")),
        })
    }

    /// `POST /api/transcribe`: Agent Hub's checks and provider order. ChatGPT is asked here
    /// with a Dot account, Grok with the core's own Grok, else Agent Hub's, which gets the
    /// same body.
    async fn transcribe(&self, request: Request<Incoming>, hub_port: u16) -> Reply {
        let forwarded: Vec<_> = [HOST, COOKIE, ORIGIN, CONTENT_TYPE]
            .into_iter()
            .filter_map(|name| Some((name.clone(), request.headers().get(&name)?.clone())))
            .collect();
        let (raw, body) = match read_json(request, TRANSCRIBE_LIMIT).await {
            Ok(read) => read,
            Err(refused) => return error_reply(refused),
        };
        let text = |key: &str| body.get(key).and_then(Value::as_str);
        let agent = text("agent").unwrap_or("");
        let language = text("language").unwrap_or("en");
        let wav_text = text("wavBase64").unwrap_or("");
        let pcm_text = text("pcmBase64").unwrap_or("");
        let mut wav = Vec::new();
        if !wav_text.is_empty() {
            use base64::Engine;
            match base64::engine::general_purpose::STANDARD.decode(wav_text) {
                Ok(decoded) => wav = decoded,
                Err(_) => return error_reply(refusal(400, BAD_AUDIO)),
            }
        }
        if wav.is_empty() && pcm_text.is_empty() {
            return error_reply(refusal(400, NO_AUDIO));
        }
        if wav.len() > 12 << 20 || pcm_text.len() > 16 << 20 {
            return error_reply(refusal(413, LONG_AUDIO));
        }
        let grok = agent == "grok" || grok_route(agent);
        let route = is_route(agent).then_some(agent);
        let (service, wav) = (&self.service, &wav);
        let chatgpt = move || async move {
            if wav.is_empty() {
                return None;
            }
            Some(service.transcribe(route, wav, language).await)
        };
        if !grok {
            let error = match chatgpt().await {
                Some(Ok(found)) => return reply(200, &found),
                Some(Err(error)) => Some(error),
                None => None,
            };
            let answer = self
                .grok_transcribe(&forwarded, raw, hub_port, agent, pcm_text, language)
                .await;
            return match (answer.status().as_u16(), error) {
                (503, Some(error)) => error_reply(Refusal(503, error)),
                _ => answer,
            };
        }
        let answer = self
            .grok_transcribe(&forwarded, raw, hub_port, agent, pcm_text, language)
            .await;
        if answer.status().as_u16() != 503 {
            return answer;
        }
        let hub_error = reply_error(&answer).await;
        match chatgpt().await {
            Some(Ok(found)) => reply(200, &found),
            Some(Err(error)) if hub_error.as_deref().is_none_or(|e| e == NO_TRANSCRIBER) => {
                error_reply(Refusal(503, error))
            }
            _ => answer_with(503, hub_error.unwrap_or_else(|| NO_TRANSCRIBER.into())),
        }
    }

    /// Grok's half of `/api/transcribe`: the core's Grok when it has one (Agent Hub's
    /// `transcribe` for Grok), else the same request at Agent Hub.
    async fn grok_transcribe(
        &self,
        headers: &[(hyper::header::HeaderName, HeaderValue)],
        raw: Bytes,
        hub_port: u16,
        agent: &str,
        pcm: &str,
        language: &str,
    ) -> Reply {
        let Some(grok) = self.grok.get() else {
            return self.hub_transcribe(headers, raw, hub_port).await;
        };
        if pcm.is_empty() {
            return error_reply(refusal(503, NO_TRANSCRIBER));
        }
        let route = if agent == "grok" || grok_route(agent) {
            agent
        } else {
            "grok"
        };
        match grok.transcribe(pcm, route, language).await {
            Ok(found) => reply(200, &found),
            Err(crate::grok::service::GrokError(text)) => error_reply(Refusal(503, text)),
        }
    }

    /// The same request at Agent Hub, its reply read whole.
    async fn hub_transcribe(
        &self,
        headers: &[(hyper::header::HeaderName, HeaderValue)],
        raw: Bytes,
        hub_port: u16,
    ) -> Reply {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(format!("http://127.0.0.1:{hub_port}/api/transcribe"));
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let Ok(request) = request.body(Full::new(raw)) else {
            return error_reply(refusal(502, HUB_DOWN));
        };
        let asked = tokio::time::timeout(
            Duration::from_secs(120),
            self.hub_with_body.request(request),
        );
        let Ok(Ok(response)) = asked.await else {
            return error_reply(refusal(502, HUB_DOWN));
        };
        let (parts, body) = response.into_parts();
        match Limited::new(body, 1 << 20).collect().await {
            Ok(collected) => Response::from_parts(parts, Full::new(collected.to_bytes())),
            Err(_) => error_reply(refusal(502, HUB_DOWN)),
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
            Claim::Inspector(route) => Ok(service.inspector(&route).await),
            Claim::Wake(route) => {
                read_body(request).await?;
                Ok(service.wake(&route).await)
            }
            Claim::Pause(route) => {
                let body = read_body(request).await?;
                let paused = truthy(body.get("paused"));
                Ok(service.set_paused(&route, paused).await?)
            }
            Claim::WorkingStatus(route) => Ok(service.working_status(&route).await),
            Claim::Computer(route) => {
                let body = read_body(request).await?;
                Ok(service.computer(&route, body.get("offer")).await?)
            }
            Claim::Voice(route, step) => {
                let body = read_body(request).await?;
                Ok(service.voice(&route, &step, &body).await?)
            }
            Claim::Profile(route) => {
                if request.method() == Method::POST {
                    let body = read_body(request).await?;
                    Ok(service.editable_profile(&route, Some(&body)).await?)
                } else {
                    Ok(service.editable_profile(&route, None).await?)
                }
            }
            Claim::Native(_)
            | Claim::KeptCharacter(_)
            | Claim::Avatar(..)
            | Claim::Transcribe
            | Claim::CharacterEntry
            | Claim::EngineFile(_)
            | Claim::Portrait(_) => Err(refusal(404, "This inbox route does not exist.")),
        }
    }
}

/// `bool(value)`.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_none_or(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// `GROK_ROUTE`: `grok-` and a UUID in lowercase hex.
pub(crate) fn grok_route(agent: &str) -> bool {
    let Some(id) = agent.strip_prefix("grok-") else {
        return false;
    };
    let parts: Vec<&str> = id.split('-').collect();
    parts.len() == 5
        && parts.iter().zip([8, 4, 4, 4, 12]).all(|(part, size)| {
            part.len() == size && part.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

/// The `error` text of a JSON reply.
async fn reply_error(answer: &Reply) -> Option<String> {
    let bytes = answer.body().clone().collect().await.ok()?.to_bytes();
    let parsed: Value = serde_json::from_slice(&bytes).ok()?;
    parsed
        .get("error")
        .and_then(Value::as_str)
        .map(String::from)
}

fn answer_with(status: u16, text: String) -> Reply {
    error_reply(Refusal(status, text))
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
pub(crate) async fn read_body(request: Request<Incoming>) -> Result<Map<String, Value>, Refusal> {
    read_json(request, JSON_LIMIT).await.map(|(_, body)| body)
}

/// `read_body(max_bytes=limit)`, with the bytes read.
async fn read_json(
    request: Request<Incoming>,
    limit: usize,
) -> Result<(Bytes, Map<String, Value>), Refusal> {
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
    if !(1..=limit).contains(&size) || main != "application/json" {
        return Err(refusal(400, SMALL_JSON));
    }
    let raw = read_exact(request.into_body(), size)
        .await
        .ok_or_else(|| refusal(400, BAD_JSON))?;
    match serde_json::from_slice::<Value>(&raw) {
        Ok(Value::Object(body)) => Ok((raw, body)),
        Ok(_) => Err(refusal(400, NOT_OBJECT)),
        Err(_) => Err(refusal(400, BAD_JSON)),
    }
}

/// `read_attachment`: one `file` part and an optional UTF-8 `text` caption.
pub(crate) async fn read_attachment(
    request: Request<Incoming>,
) -> Result<(String, Upload), Refusal> {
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
            Some(Claim::Remove(other.clone()))
        );
        let avatar = "ab".repeat(32);
        let claimed = [
            (
                &get,
                "/api/dot/profile".to_string(),
                Claim::Profile("dot".into()),
            ),
            (
                &post,
                format!("/api/{other}/profile"),
                Claim::Profile(other.clone()),
            ),
            (
                &get,
                "/api/dot/inspector".into(),
                Claim::Inspector("dot".into()),
            ),
            (
                &post,
                "/api/dot/computer".into(),
                Claim::Computer("dot".into()),
            ),
            (
                &post,
                "/api/dot/computer/wake".into(),
                Claim::Wake("dot".into()),
            ),
            (&post, "/api/dot/pause".into(), Claim::Pause("dot".into())),
            (
                &get,
                "/api/dot/working-status".into(),
                Claim::WorkingStatus("dot".into()),
            ),
            (
                &post,
                "/api/dot/voice/start".into(),
                Claim::Voice("dot".into(), "start".into()),
            ),
            (
                &post,
                "/api/dot/voice/attach".into(),
                Claim::Voice("dot".into(), "attach".into()),
            ),
            (
                &post,
                "/api/dot/voice/stop".into(),
                Claim::Voice("dot".into(), "stop".into()),
            ),
            (
                &get,
                "/api/dot/kept-character".into(),
                Claim::KeptCharacter("dot".into()),
            ),
            (
                &get,
                format!("/api/dot/avatar/{avatar}"),
                Claim::Avatar("dot".into(), avatar.clone()),
            ),
            (&post, "/api/transcribe".into(), Claim::Transcribe),
            (
                &get,
                "/api/dot-character/entry".into(),
                Claim::CharacterEntry,
            ),
            (
                &get,
                "/api/dot-character/9f/frame.html".into(),
                Claim::EngineFile("9f/frame.html".into()),
            ),
            (
                &get,
                "/api/dot-character/".into(),
                Claim::EngineFile(String::new()),
            ),
            (
                &get,
                "/api/dot-characters/alfred_2.png".into(),
                Claim::Portrait("alfred_2".into()),
            ),
        ];
        for (method, path, wanted) in claimed {
            assert_eq!(claim(method, &path), Some(wanted), "{method} {path}");
        }
        for step in NATIVE {
            let path = format!("/api/dot/native/{step}");
            assert_eq!(claim(&post, &path), Some(Claim::Native(step.into())));
            assert_eq!(claim(&get, &path), None);
        }
        let upper = format!("/api/dot/avatar/{}", "AB".repeat(32));
        let short = format!("/api/dot/avatar/{}", "ab".repeat(31));
        for (method, path) in [
            (&get, "/api/messages/instinct"),
            (&get, "/api/messages/dot-1234"),
            (&post, "/api/dot/inspector"),
            (&get, "/api/dot/computer"),
            (&get, "/api/dot/voice/start"),
            (&post, "/api/dot/voice/hold"),
            (&get, upper.as_str()),
            (&get, short.as_str()),
            (&get, "/api/transcribe"),
            (&post, "/api/dot/native/other"),
            (&post, "/api/dot/activity"),
            (&get, "/api/dot/activity"),
            (&post, "/api/dot/sign-in/device/start"),
            (&post, "/api/dot-character/entry"),
            (&get, "/api/dot-characters/alfred/image"),
            (&get, "/api/dot-characters/Alfred.png"),
            (&get, "/api/dot-characters/.png"),
            (&post, "/api/dot-characters/alfred.png"),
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
    use crate::dot::service::{features, signin};
    use sha2::Digest;
    use signin::NO_LOCAL;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    const TOKEN: &str = "session-token-1234";
    const NATIVE_KEY: &str = "native-key-0123456789abcdef";
    const HUB_STATUS: &str = r#"{"statuses": {"instinct": {"label": "Connected", "detail": "", "ready": true}, "dot": {"label": "legacy"}}, "fo": null}"#;

    /// A stand-in Agent Hub: `/api/session` sets the cookie, `/api/status` answers
    /// [`HUB_STATUS`], anything else the 404 it gives for a Dot route. It keeps every
    /// request line it is sent.
    /// Request lines, and header lines, Agent Hub was sent.
    type Log = Arc<Mutex<Vec<String>>>;

    fn hub() -> (u16, Log, Log) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let headers = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let header_log = headers.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let log = log.clone();
                let header_log = header_log.clone();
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
                        header_log
                            .lock()
                            .unwrap()
                            .push(line.trim().to_ascii_lowercase());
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
                    } else if first.starts_with("POST /api/transcribe ") {
                        // Agent Hub has Grok only.
                        if String::from_utf8_lossy(&body).contains("\"pcmBase64\"") {
                            (
                                "200 OK",
                                String::new(),
                                r#"{"text": "from grok", "provider": "grok"}"#.to_string(),
                            )
                        } else {
                            (
                                "503 Service Unavailable",
                                String::new(),
                                format!(r#"{{"error": "{NO_TRANSCRIBER}"}}"#),
                            )
                        }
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
        (port, seen, headers)
    }

    struct Served {
        port: u16,
        hub: Arc<Mutex<Vec<String>>>,
        hub_headers: Arc<Mutex<Vec<String>>>,
        world: World,
        http: reqwest::Client,
    }

    fn serve(world: World) -> Served {
        let (hub_port, hub, hub_headers) = hub();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let core = DotCore::new(
            world.service.clone(),
            vec!["http://127.0.0.1:1421".into()],
            Some(NATIVE_KEY.into()),
        );
        crate::core::start_with(
            listener,
            hub_port,
            core,
            None,
            None,
            None,
            crate::slack::SlackCore::idle(),
        )
        .unwrap();
        Served {
            port,
            hub,
            hub_headers,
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
    fn character_routes_serve_the_chatgpt_apps_files() {
        use crate::dot::characters::testing::{appearance, asar, catalog_bytes};
        let rt = runtime();
        rt.block_on(async {
            let on = serve(testing::world(false, |_| None));
            let catalog = catalog_bytes(
                json!([{"id": "alfred", "title": "Alfred", "appearance": appearance("blob")}]),
                json!(["alfred"]),
            );
            asar(
                &on.world.dir.join("webview.asar"),
                &[
                    (
                        "webview/assets/orbit-character-ab12/runtime/orbit-characters.data",
                        &catalog,
                    ),
                    ("webview/assets/alfred.0123456789.png", b"alfred-png"),
                    (
                        "webview/assets/orbit-character-ab12/9f/frame.html",
                        b"<html>",
                    ),
                ],
            );
            // The frame and its files need only the loopback Host, no session.
            let bare = |path: &str| on.http.get(on.url(path));
            let entry = on.send(bare("/api/dot-character/entry")).await;
            assert_eq!(entry.status, 200);
            assert_eq!(
                entry.json(),
                json!({
                    "available": true,
                    "frameUrl": "/api/dot-character/9f/frame.html",
                    "characters": [{"id": "alfred", "title": "Alfred"}],
                    "appearances": {"alfred": appearance("blob")},
                })
            );
            assert_eq!(entry.headers["cache-control"], "no-store");
            let frame = on.send(bare("/api/dot-character/9f/frame.html")).await;
            assert_eq!((frame.status, frame.body.as_slice()), (200, &b"<html>"[..]));
            let headers = &frame.headers;
            assert_eq!(headers["content-type"], "text/html; charset=utf-8");
            assert_eq!(headers["cache-control"], CHARACTER_CACHE);
            assert_eq!(headers["content-security-policy"], ENGINE_CSP);
            assert!(ENGINE_CSP.contains("script-src 'self' 'wasm-unsafe-eval'; style-src"));
            assert_eq!(headers["cross-origin-opener-policy"], "same-origin");
            assert_eq!(headers["cross-origin-embedder-policy"], "require-corp");
            assert_eq!(headers["cross-origin-resource-policy"], "same-origin");
            assert_eq!(headers["x-content-type-options"], "nosniff");
            for missing in ["/api/dot-character/9f/missing.js", "/api/dot-character/"] {
                let got = on.send(bare(missing)).await;
                assert_eq!(got.error(), (404, NO_ENGINE_FILE.into()), "{missing}");
            }
            let elsewhere = on
                .send(bare("/api/dot-character/entry").header("host", "localhost:9"))
                .await;
            assert_eq!(elsewhere.error(), (403, WRONG_HOST.into()));
            // A portrait is the person's session's, as every other Dot route.
            let no_cookie = on.send(bare("/api/dot-characters/alfred.png")).await;
            assert_eq!(no_cookie.error(), (403, NO_SESSION.into()));
            let portrait = on.get("/api/dot-characters/alfred.png").await;
            assert_eq!(
                (portrait.status, portrait.body.as_slice()),
                (200, &b"alfred-png"[..])
            );
            assert_eq!(portrait.headers["content-type"], "image/png");
            assert_eq!(portrait.headers["cache-control"], CHARACTER_CACHE);
            let nobody = on.get("/api/dot-characters/nobody.png").await;
            assert_eq!(nobody.error(), (404, NO_CHARACTER.into()));
            // None of it went to Agent Hub beyond its session, or to ChatGPT.
            assert!(on
                .hub
                .lock()
                .unwrap()
                .iter()
                .all(|line| line.starts_with("GET /api/session ")));
            assert!(on.world.fake.seen().is_empty());
        });
    }

    #[test]
    fn without_the_chatgpt_app_no_character_is_offered() {
        let rt = runtime();
        rt.block_on(async {
            let on = serve(testing::world(false, |_| None));
            let entry = on.get("/api/dot-character/entry").await;
            assert_eq!(
                entry.json(),
                json!({"available": false, "frameUrl": null, "characters": [], "appearances": {}})
            );
            let frame = on.get("/api/dot-character/9f/frame.html").await;
            assert_eq!(frame.error(), (404, NO_ENGINE_FILE.into()));
        });
    }

    #[test]
    fn claimed_routes_keep_agent_hubs_request_rules() {
        let rt = runtime();
        rt.block_on(async {
            let on = serve(testing::world(false, |_| None));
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
            // Routes the core does not serve stay with Agent Hub.
            let activity = on.get("/api/dot/activity").await;
            assert_eq!(
                activity.error(),
                (404, "This inbox route does not exist.".into())
            );
            assert_eq!(activity.headers["x-hub"], "yes");
        });
    }

    #[test]
    fn status_adds_every_dot_account_to_agent_hubs_reply() {
        let rt = runtime();
        rt.block_on(async {
            let on = serve(testing::world(true, |_| None));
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
            }));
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
            }));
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
            }));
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
            let on = serve(testing::world(false, move |seen| {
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
            }));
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
                    return Some(Answer { status: 200, headers: vec![], body: b"%PDF-1.7 bytes".to_vec() });
                }
                None
            }));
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
            let on = serve(testing::world(true, |seen| {
                seen.path()
                    .ends_with("/messages")
                    .then(|| Answer::json(200, json!({"items": []})))
            }));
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

    // Sign-in, as the Tauri shell sends it.

    impl Served {
        async fn native(&self, step: &str, body: Value) -> Got {
            self.native_with(step, body, Some(NATIVE_KEY)).await
        }

        async fn native_with(&self, step: &str, body: Value, key: Option<&str>) -> Got {
            let mut request = self
                .http
                .post(self.url(&format!("/api/dot/native/{step}")))
                .header("content-type", "application/json")
                .body(body.to_string());
            if let Some(key) = key {
                request = request.header("x-mossline-native", key);
            }
            self.send(request).await
        }

        async fn wait_device(&self, until: &str) -> Value {
            let started = Instant::now();
            loop {
                let status = self.native("device/status", json!({})).await.json();
                if status["state"] == until || started.elapsed() > Duration::from_secs(5) {
                    return status;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }

    /// A third ChatGPT account, `C` (user `W`), whose Dot is `aeon-C` in room `room-C`.
    fn third_access() -> String {
        crate::dot::fake::token("C", "W", testing::NOW + 300_000, "C")
    }

    fn third_login() -> String {
        crate::dot::accounts::login_id(&third_access()).unwrap()
    }

    /// ChatGPT for account `C`: its primary Dot (when `has_dot`) and that Dot's room.
    fn third_dot(seen: &Seen, has_dot: bool) -> Option<Answer> {
        let mine = seen
            .header("authorization")
            .is_some_and(|auth| auth.contains(&third_access()));
        match seen.path() {
            "/backend-api/tbo/primary" if mine && has_dot => Some(Answer::json(
                200,
                json!({"profile": {"id": "aeon-C", "messaging_room_id": "room-C",
                                   "active_root_thread_id": "thread-C"}}),
            )),
            "/backend-api/tbo/primary" if mine => {
                Some(Answer::json(404, json!({"detail": "none"})))
            }
            "/backend-api/messaging/rooms/room-C" => {
                Some(Answer::json(200, testing::room_answer("C", "W")))
            }
            "/backend-api/messaging/rooms/room-C/messages" => Some(Answer::json(
                200,
                json!({"items": [testing::row("m-2", "2026-12-01T10:00:02Z", "dot-C", json!({"text": "b"})),
                                 testing::row("m-1", "2026-12-01T10:00:01Z", "dot-C", json!({"text": "a"}))]}),
            )),
            _ => None,
        }
    }

    fn write_codex_auth(world: &World, access: &str) {
        let encode = |value: Value| {
            use base64::Engine;
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.to_string())
        };
        let id_token = format!(
            "{}.{}.sig",
            encode(json!({"alg": "none"})),
            encode(json!({"email": "c@example.com"}))
        );
        let auth = json!({"auth_mode": "chatgpt", "tokens": {
            "access_token": access, "id_token": id_token,
            "oauth_provenance": {"client_id": crate::dot::accounts::CLIENT_ID}}});
        std::fs::write(world.dir.join("codex-auth.json"), auth.to_string()).unwrap();
    }

    fn links(world: &World) -> Value {
        std::fs::read(world.dir.join("links.json"))
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or(json!({}))
    }

    #[test]
    fn test_dot_sign_in_native_routes_require_the_process_secret() {
        let rt = runtime();
        rt.block_on(async {
            let on = serve(testing::world(false, |_| None));
            for step in NATIVE {
                for key in [None, Some("wrong"), Some("")] {
                    let got = on.native_with(step, json!({}), key).await;
                    assert_eq!(got.error(), (403, NATIVE_ONLY.into()), "{step} {key:?}");
                }
            }
            // A page's own session and origin do not stand in for the secret.
            let page = on.post("/api/dot/native/local", json!({})).await;
            assert_eq!(page.error(), (403, NATIVE_ONLY.into()));
            let wrong_host = on
                .send(
                    on.http
                        .post(on.url("/api/dot/native/window/closed"))
                        .header("host", "localhost:9")
                        .header("x-mossline-native", NATIVE_KEY)
                        .header("content-type", "application/json")
                        .body("{}"),
                )
                .await;
            assert_eq!(wrong_host.error(), (403, WRONG_HOST.into()));
            let closed = on.native("window/closed", json!({})).await;
            assert_eq!((closed.status, closed.json()), (200, json!({"ok": true})));
            // The shell's steps never asked Agent Hub, and nothing reached ChatGPT.
            assert!(on.hub.lock().unwrap().is_empty());
            assert!(on.world.fake.seen().is_empty());
        });
    }

    #[test]
    fn local_offers_only_a_sign_in_that_is_not_linked() {
        let rt = runtime();
        rt.block_on(async {
            let on = serve(testing::world(false, |_| None));
            assert_eq!(on.native("local", json!({})).await.json(), json!({}));
            write_codex_auth(&on.world, &third_access());
            assert_eq!(
                on.native("local", json!({})).await.json(),
                json!({"email": "c@example.com", "linked": false})
            );
            let linked = crate::dot::fake::token("A", "U", testing::NOW + 300_000, "A2");
            write_codex_auth(&on.world, &linked);
            assert_eq!(
                on.native("local", json!({})).await.json(),
                json!({"email": "c@example.com", "linked": true})
            );
            // A token that runs out within a day is not offered.
            let short = crate::dot::fake::token("C", "W", testing::NOW + 3_600, "C");
            write_codex_auth(&on.world, &short);
            assert_eq!(on.native("local", json!({})).await.json(), json!({}));
        });
    }

    #[test]
    fn import_signs_in_with_the_mac_and_records_it() {
        let rt = runtime();
        rt.block_on(async {
            let on = serve(testing::world(false, |seen| third_dot(seen, true)));
            let refused = on.native("import", json!({})).await;
            assert_eq!(refused.error(), (400, NO_LOCAL.into()));
            write_codex_auth(&on.world, &third_access());
            let got = on.native("import", json!({})).await;
            assert_eq!(
                (got.status, got.json()),
                (200, json!({"loginId": third_login(), "added": true}))
            );
            let account = on.world.accounts.account(&third_login()).unwrap();
            assert_eq!(account.kind, crate::dot::accounts::Kind::Mac);
            let room = &account.rooms["room-C"];
            assert_eq!(
                room["profile"],
                json!({"id": "aeon-C", "messaging_room_id": "room-C"})
            );
            assert_eq!(room["dot_member"], "dot-C");
            assert_eq!(room["human_member"], "W");
            assert_eq!(room["baseline"], "m-2");
            assert_eq!(room["linked"], crate::dot::chatgpt::rfc3339(testing::NOW));
            assert_eq!(
                links(&on.world),
                json!({ third_login(): {"source": "mac", "linkedAt": testing::NOW} })
            );
            let route = crate::dot::service::route_of(&third_login(), Some(&on.world.logins[0]));
            let status = on.get("/api/status").await.json();
            assert_eq!(status["statuses"][&route]["dotNumber"], json!(2));
            // Linking it again keeps the account and says it is not new.
            let again = on.native("import", json!({})).await;
            assert_eq!(again.json()["added"], json!(false));
            // Forgetting it drops its link record.
            let removed = on
                .post(&format!("/api/dot/accounts/{route}/remove"), json!({}))
                .await;
            assert_eq!(removed.status, 200);
            assert_eq!(links(&on.world), json!({}));
        });
    }

    /// OpenAI's device-code steps: codes `CODE-1`, `CODE-2`, ...; the grant once
    /// `approved` is set; and `C`'s tokens for it.
    struct Device {
        codes: AtomicUsize,
        polls: AtomicUsize,
        approved: std::sync::atomic::AtomicBool,
        start: Mutex<Option<Answer>>,
        grant: Mutex<Option<Answer>>,
    }

    fn device() -> Arc<Device> {
        Arc::new(Device {
            codes: AtomicUsize::new(0),
            polls: AtomicUsize::new(0),
            approved: std::sync::atomic::AtomicBool::new(false),
            start: Mutex::new(None),
            grant: Mutex::new(None),
        })
    }

    fn device_answer(device: &Device, seen: &Seen, has_dot: bool) -> Option<Answer> {
        match seen.path() {
            "/api/accounts/deviceauth/usercode" => {
                if let Some(answer) = device.start.lock().unwrap().clone() {
                    return Some(answer);
                }
                let n = device.codes.fetch_add(1, Ordering::SeqCst) + 1;
                Some(Answer::json(
                    200,
                    json!({"device_auth_id": format!("dev-{n}"), "user_code": format!("CODE-{n}"), "interval": "1"}),
                ))
            }
            "/api/accounts/deviceauth/token" => {
                device.polls.fetch_add(1, Ordering::SeqCst);
                if let Some(answer) = device.grant.lock().unwrap().clone() {
                    return Some(answer);
                }
                if !device.approved.load(Ordering::SeqCst) {
                    return Some(Answer::json(403, json!({"error": "pending"})));
                }
                Some(Answer::json(
                    200,
                    json!({"authorization_code": "auth-code", "code_verifier": "verifier"}),
                ))
            }
            "/oauth/token" => Some(Answer::json(
                200,
                json!({"access_token": third_access(), "refresh_token": "refresh-C"}),
            )),
            _ => third_dot(seen, has_dot),
        }
    }

    fn device_world(has_dot: bool) -> (Served, Arc<Device>) {
        let steps = device();
        let answer = steps.clone();
        let world = testing::world(false, move |seen| device_answer(&answer, seen, has_dot));
        (serve(world), steps)
    }

    #[test]
    fn device_sign_in_runs_end_to_end() {
        let rt = runtime();
        rt.block_on(async {
            let (on, steps) = device_world(true);
            assert_eq!(
                on.native("device/status", json!({})).await.json(),
                json!({"state": "idle"})
            );
            let started = on.native("device/start", json!({})).await;
            assert_eq!(
                (started.status, started.json()),
                (
                    200,
                    json!({"code": "CODE-1", "url": crate::dot::accounts::DEVICE_PAGE})
                )
            );
            let opener = if cfg!(target_os = "macos") {
                "/usr/bin/open"
            } else {
                "xdg-open"
            };
            assert_eq!(
                *on.world.ran.0.lock().unwrap(),
                vec![vec![
                    opener.to_string(),
                    crate::dot::accounts::DEVICE_PAGE.to_string()
                ]]
            );
            assert_eq!(
                on.native("device/status", json!({})).await.json(),
                json!({"state": "pending", "code": "CODE-1"})
            );
            let opened = on.native("device/open", json!({})).await.json();
            assert_eq!(opened["state"], "pending");
            assert_eq!(on.world.ran.0.lock().unwrap().len(), 2);
            steps.approved.store(true, Ordering::SeqCst);
            assert_eq!(
                on.wait_device("linked").await,
                json!({"state": "linked", "added": true})
            );
            let account = on.world.accounts.account(&third_login()).unwrap();
            assert_eq!(account.kind, crate::dot::accounts::Kind::Device);
            assert_eq!(links(&on.world)[third_login()]["source"], "device");
            // The code was sent as OpenAI's device page expects it.
            let exchanged = on
                .world
                .fake
                .seen()
                .into_iter()
                .find(|seen| seen.path() == "/oauth/token")
                .unwrap();
            assert!(exchanged.body.contains("grant_type=authorization_code"));
            assert!(exchanged.body.contains("code=auth-code"));
            assert!(exchanged.body.contains("code_verifier=verifier"));
            // Open does nothing once it is linked.
            assert_eq!(
                on.native("device/open", json!({})).await.json()["state"],
                "linked"
            );
            assert_eq!(on.world.ran.0.lock().unwrap().len(), 2);
        });
    }

    #[test]
    fn a_device_sign_in_whose_dot_cannot_be_found_is_not_kept() {
        let rt = runtime();
        rt.block_on(async {
            let (on, steps) = device_world(false);
            steps.approved.store(true, Ordering::SeqCst);
            on.native("device/start", json!({})).await;
            assert_eq!(
                on.wait_device("failed").await,
                json!({"state": "failed", "detail": crate::dot::service::signin::NO_DOT})
            );
            assert!(!on.world.accounts.logins().unwrap().contains(&third_login()));
            assert_eq!(links(&on.world), json!({}));
        });
    }

    #[test]
    fn a_second_start_replaces_the_first_and_cancel_stops_polling() {
        let rt = runtime();
        rt.block_on(async {
            let (on, steps) = device_world(true);
            on.native("device/start", json!({})).await;
            let second = on.native("device/start", json!({})).await.json();
            assert_eq!(second["code"], "CODE-2");
            assert_eq!(
                on.native("device/status", json!({})).await.json(),
                json!({"state": "pending", "code": "CODE-2"})
            );
            assert_eq!(
                on.native("device/cancel", json!({})).await.json(),
                json!({"state": "idle"})
            );
            tokio::time::sleep(Duration::from_millis(60)).await;
            let polls = steps.polls.load(Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(steps.polls.load(Ordering::SeqCst), polls);
            // Open only reopens a code still waiting.
            let ran = on.world.ran.0.lock().unwrap().len();
            assert_eq!(
                on.native("device/open", json!({})).await.json(),
                json!({"state": "idle"})
            );
            assert_eq!(on.world.ran.0.lock().unwrap().len(), ran);
            // Approving after a cancel links nothing.
            steps.approved.store(true, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(60)).await;
            assert!(!on.world.accounts.logins().unwrap().contains(&third_login()));
        });
    }

    #[test]
    fn a_device_code_expires_after_15_minutes() {
        let rt = runtime();
        rt.block_on(async {
            let (on, _) = device_world(true);
            on.native("device/start", json!({})).await;
            on.world.clock.fetch_add(15 * 60 - 1, Ordering::SeqCst);
            assert_eq!(
                on.native("device/status", json!({})).await.json()["state"],
                "pending"
            );
            on.world.clock.fetch_add(1, Ordering::SeqCst);
            assert_eq!(
                on.native("device/status", json!({})).await.json(),
                json!({"state": "expired"})
            );
            assert_eq!(
                on.native("device/open", json!({})).await.json(),
                json!({"state": "expired"})
            );
        });
    }

    #[test]
    fn device_failures_are_said_in_python_words() {
        let rt = runtime();
        rt.block_on(async {
            let (on, steps) = device_world(true);
            *steps.start.lock().unwrap() = Some(Answer::json(400, json!({"error": "off"})));
            let off = on.native("device/start", json!({})).await;
            assert_eq!(off.error(), (400, crate::dot::accounts::DEVICE_OFF.into()));
            *steps.start.lock().unwrap() = Some(Answer::json(502, json!({})));
            let down = on.native("device/start", json!({})).await;
            assert_eq!(down.error(), (400, crate::dot::accounts::NETWORK.into()));
            *steps.start.lock().unwrap() = None;
            *steps.grant.lock().unwrap() = Some(Answer::json(400, json!({"error": "bad"})));
            on.native("device/start", json!({})).await;
            assert_eq!(
                on.wait_device("failed").await,
                json!({"state": "failed", "detail": crate::dot::accounts::REFUSED})
            );
        });
    }

    #[test]
    fn the_chatgpt_window_holds_off_other_sign_ins_and_links_a_web_account() {
        let rt = runtime();
        rt.block_on(async {
            let on = serve(testing::world(false, |seen| third_dot(seen, true)));
            write_codex_auth(&on.world, &third_access());
            let no_window = on
                .native(
                    "finish",
                    json!({"accessToken": third_access(), "sessionToken": "sess"}),
                )
                .await;
            assert_eq!(no_window.error(), (409, signin::START_AGAIN.into()));
            assert_eq!(
                on.native("start", json!({})).await.json(),
                json!({"ok": true})
            );
            let held = on.native("import", json!({})).await;
            assert_eq!(held.error(), (409, signin::WINDOW.into()));
            let held = on.native("device/start", json!({})).await;
            assert_eq!(held.error(), (409, signin::WINDOW.into()));
            for bad in [
                json!({}),
                json!({"accessToken": 5, "sessionToken": "s"}),
                json!({"accessToken": third_access(), "sessionToken": ""}),
                json!({"accessToken": "x".repeat(24_000), "sessionToken": "s"}),
            ] {
                let got = on.native("finish", bad).await;
                assert_eq!(got.error(), (409, signin::NOT_RENEWABLE.into()));
            }
            // A token that is not ChatGPT's keeps the window's sign-in open.
            let wrong = on
                .native(
                    "finish",
                    json!({"accessToken": "not-a-token", "sessionToken": "sess"}),
                )
                .await;
            assert_eq!(wrong.error(), (409, signin::NOT_RENEWABLE.into()));
            let finished = on
                .native(
                    "finish",
                    json!({"accessToken": third_access(), "sessionToken": "sess"}),
                )
                .await;
            assert_eq!(
                (finished.status, finished.json()),
                (200, json!({"ok": true}))
            );
            let account = on.world.accounts.account(&third_login()).unwrap();
            assert_eq!(account.kind, crate::dot::accounts::Kind::Web);
            // The window's sign-ins are not recorded as Mac or device links.
            assert_eq!(links(&on.world), json!({}));
            // The window is no longer open.
            let again = on.native("import", json!({})).await;
            assert_eq!(again.json()["added"], json!(false));
            // Closing a window ends its hold too.
            on.native("start", json!({})).await;
            on.native("window/closed", json!({})).await;
            assert_eq!(on.native("import", json!({})).await.status, 200);
            // The hold lasts 15 minutes.
            on.native("start", json!({})).await;
            on.world.clock.fetch_add(15 * 60, Ordering::SeqCst);
            assert_eq!(on.native("import", json!({})).await.status, 200);
        });
    }

    /// ChatGPT for account `A` when it signs in again: its Dot, and a refusal to renew.
    fn first_again(seen: &Seen) -> Option<Answer> {
        match seen.path() {
            "/oauth/token" => Some(Answer::json(401, json!({"error": "invalid_grant"}))),
            "/backend-api/tbo/primary" => Some(Answer::json(
                200,
                json!({"profile": {"id": "aeon-A", "messaging_room_id": "room-A"}}),
            )),
            "/backend-api/messaging/rooms/room-A/messages" => {
                Some(Answer::json(200, json!({"items": []})))
            }
            _ => None,
        }
    }

    fn first_access() -> String {
        crate::dot::fake::token("A", "U", testing::NOW + 36_000, "A")
    }

    #[test]
    fn a_new_sign_in_clears_an_account_that_needed_signing_in() {
        let rt = runtime();
        rt.block_on(async {
            let on = serve(testing::world(false, first_again));
            let login = on.world.logins[0].clone();
            let _ = on
                .world
                .accounts
                .renew_rejected(&login, &first_access())
                .await;
            assert_eq!(
                on.world.accounts.status(&login).unwrap(),
                crate::dot::accounts::Status::NeedsSignIn
            );
            // Offered again, though it is linked.
            let again = crate::dot::fake::token("A", "U", testing::NOW + 300_000, "A2");
            write_codex_auth(&on.world, &again);
            assert_eq!(
                on.native("local", json!({})).await.json()["linked"],
                json!(false)
            );
            let got = on.native("import", json!({})).await;
            assert_eq!(
                (got.status, got.json()),
                (200, json!({"loginId": login, "added": false}))
            );
            assert_eq!(
                on.world.accounts.status(&login).unwrap(),
                crate::dot::accounts::Status::SignedIn
            );
            assert_eq!(
                on.native("local", json!({})).await.json()["linked"],
                json!(true)
            );
            // Its room and what it already knew are kept.
            let account = on.world.accounts.account(&login).unwrap();
            assert_eq!(account.rooms.len(), 1);
            assert_eq!(account.rooms["room-A"]["baseline"], "base-A");
        });
    }

    // Dot's computer, calls, profile and pictures.

    const VIEW_OFFER: &str = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=inactive\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=recvonly\r\n";
    const CALL_OFFER_SDP: &str = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=sendrecv\r\n";

    fn primary_a(thread: &str, dot: &str) -> Answer {
        Answer::json(
            200,
            json!({"profile": {"id": dot, "messaging_room_id": "room-A", "active_root_thread_id": thread}}),
        )
    }

    #[test]
    fn working_status_inspector_wake_and_pause_answer_the_contracts_shapes() {
        let rt = runtime();
        rt.block_on(async {
            let patched = Arc::new(Mutex::new(Vec::new()));
            let log = patched.clone();
            let on = serve(
                testing::world(false, move |seen| {
                    let tbo = "/backend-api/tbo/aeon-A";
                    let path = seen.path();
                    Some(match (seen.method.as_str(), path.strip_prefix(tbo)?) {
                        ("GET", "/activity/header") => Answer::json(200, json!({"text": " Browsing ", "short_text": "  ",
                            "should_shimmer_dot_name": true, "revision": 3})),
                        ("GET", "/environment/status") => Answer::json(200, json!({"status": "offline"})),
                        ("POST", "/environment/wake") => Answer::json(200, json!({})),
                        ("GET", "") => Answer::json(200, json!({"name": "Dot A", "is_paused": 1,
                            "devices": [{"id": "d1", "hostname": "Mac", "connected": true}, {"name": "Pi"}, "junk"]})),
                        ("GET", "/activity") => Answer::json(500, json!({})),
                        ("GET", "/tasks") => Answer::json(200, json!({"runs": [{"task_id": 7, "summary": "Book",
                            "state": "Done", "created_at": "2026-12-01"}, {}]})),
                        ("POST", "/pause") => Answer::json(200, json!({})),
                        ("POST", "/resume") => Answer::json(404, json!({})),
                        ("PATCH", "") => {
                            log.lock().unwrap().push(seen.body.clone());
                            Answer::json(200, json!({}))
                        }
                        _ => return None,
                    })
                }),
            );
            assert_eq!(
                on.get("/api/dot/working-status").await.json(),
                json!({"text": "Browsing", "shimmer": true, "revision": 3})
            );
            let inspector = on.get("/api/dot/inspector").await.json();
            assert_eq!(
                inspector,
                json!({"computerStatus": "offline", "paused": true,
                       "activityItems": [
                           {"id": "7", "title": "Book", "status": "Done", "detail": "", "at": "2026-12-01"},
                           {"id": "1", "title": "Task", "status": "Completed", "detail": "", "at": ""}],
                       "devices": [{"id": "d1", "name": "Mac", "status": "Connected"},
                                   {"id": "1", "name": "Pi", "status": "No access"}],
                       "profile": {"name": "Dot A", "instructions": ""}})
            );
            assert_eq!(on.post("/api/dot/computer/wake", json!({})).await.json(), json!({"status": "waking"}));
            assert_eq!(on.post("/api/dot/pause", json!({"paused": true})).await.json(), json!({"paused": true}));
            assert_eq!(on.post("/api/dot/pause", json!({"paused": false})).await.json(), json!({"paused": false}));
            assert_eq!(*patched.lock().unwrap(), vec![r#"{"is_paused":false}"#.to_string()]);
            // A route with no Dot.
            let none = format!("dot-{}", "0".repeat(24));
            assert_eq!(on.get(&format!("/api/{none}/working-status")).await.json(), json!({}));
            assert_eq!(
                on.get(&format!("/api/{none}/inspector")).await.json(),
                json!({"computerStatus": "unavailable", "activityItems": [], "paused": false,
                       "devices": [], "profile": {}})
            );
            assert_eq!(
                on.post(&format!("/api/{none}/computer/wake"), json!({})).await.json(),
                json!({"status": "unavailable"})
            );
            assert_eq!(
                on.post(&format!("/api/{none}/pause"), json!({"paused": true})).await.error(),
                (409, features::CONNECT_PAUSE.into())
            );
        });
    }

    #[test]
    fn failed_pause_and_status_reads_fall_back_as_python_does() {
        let rt = runtime();
        rt.block_on(async {
            let on = serve(testing::world(false, |_| None));
            assert_eq!(on.get("/api/dot/working-status").await.json(), json!({}));
            assert_eq!(
                on.post("/api/dot/computer/wake", json!({})).await.json(),
                json!({"status": "unknown"})
            );
            assert_eq!(
                on.get("/api/dot/inspector").await.json()["computerStatus"],
                "unknown"
            );
            assert_eq!(
                on.post("/api/dot/pause", json!({"paused": true}))
                    .await
                    .error(),
                (409, features::PAUSE_FAILED.into())
            );
        });
    }

    #[test]
    fn the_cloud_browser_takes_a_view_only_offer_for_the_same_dot() {
        let rt = runtime();
        rt.block_on(async {
            let primary = Arc::new(Mutex::new(primary_a("thread-1", "aeon-A")));
            let viewer = Arc::new(Mutex::new(Answer::bytes(
                200,
                "application/sdp",
                b"v=0\r\nanswer\r\n",
            )));
            let statuses = Arc::new(AtomicUsize::new(0));
            let (p, v, count) = (primary.clone(), viewer.clone(), statuses.clone());
            let on = serve(testing::world(false, move |seen| match seen.path() {
                "/backend-api/tbo/primary" => Some(p.lock().unwrap().clone()),
                "/backend-api/tbo/aeon-A/environment/status" => {
                    let n = count.fetch_add(1, Ordering::SeqCst);
                    let state = if n == 0 {
                        "offline"
                    } else if n == 1 {
                        "starting"
                    } else {
                        "connected"
                    };
                    Some(Answer::json(200, json!({"status": state})))
                }
                "/backend-api/tbo/aeon-A/environment/wake" => Some(Answer::json(200, json!({}))),
                "/realtime/cua" => Some(v.lock().unwrap().clone()),
                _ => None,
            }));
            for (body, text) in [
                (json!({}), features::BROWSER_OFFER),
                (json!({"offer": 5}), features::BROWSER_OFFER),
                (json!({"offer": "v=1"}), features::BROWSER_OFFER),
                (
                    json!({"offer": VIEW_OFFER.replace("a=inactive", "a=sendrecv")}),
                    features::BROWSER_FAILED,
                ),
            ] {
                assert_eq!(
                    on.post("/api/dot/computer", body).await.error(),
                    (409, text.into())
                );
            }
            let got = on
                .post("/api/dot/computer", json!({"offer": VIEW_OFFER}))
                .await;
            assert_eq!(
                (got.status, got.json()),
                (200, json!({"answer": "v=0\r\nanswer\r\n"}))
            );
            let asked = on
                .world
                .fake
                .seen()
                .into_iter()
                .find(|s| s.path() == "/realtime/cua")
                .unwrap();
            assert_eq!(
                asked.target,
                "/realtime/cua?aeon_id=aeon-A&source=aeon&thread_id=thread-1"
            );
            assert_eq!(asked.header("content-type"), Some("application/sdp"));
            assert_eq!(asked.body, VIEW_OFFER);
            assert!(statuses.load(Ordering::SeqCst) >= 3);
            *viewer.lock().unwrap() = Answer::json(403, json!({"detail": "no"}));
            assert_eq!(
                on.post("/api/dot/computer", json!({"offer": VIEW_OFFER}))
                    .await
                    .error(),
                (
                    409,
                    "ChatGPT rejected the Dot viewer request (HTTP 403).".into()
                )
            );
            *viewer.lock().unwrap() = Answer::bytes(200, "text/plain", b"v=0\r\n");
            assert_eq!(
                on.post("/api/dot/computer", json!({"offer": VIEW_OFFER}))
                    .await
                    .error(),
                (409, features::BROWSER_FAILED.into())
            );
            // ChatGPT's primary Dot is another one now.
            *primary.lock().unwrap() = primary_a("thread-1", "aeon-Z");
            assert_eq!(
                on.post("/api/dot/computer", json!({"offer": VIEW_OFFER}))
                    .await
                    .error(),
                (409, features::BROWSER_FAILED.into())
            );
            let none = format!("dot-{}", "0".repeat(24));
            assert_eq!(
                on.post(
                    &format!("/api/{none}/computer"),
                    json!({"offer": VIEW_OFFER})
                )
                .await
                .error(),
                (409, features::CONNECT_BROWSER.into())
            );
        });
    }

    #[test]
    fn voice_calls_start_attach_and_stop_with_checked_ids() {
        let rt = runtime();
        rt.block_on(async {
            let started = Arc::new(Mutex::new(
                Answer::bytes(201, "application/sdp", b"v=0\r\ncall\r\n")
                    .header("location", "/v1/realtime/calls/rtc_abcdef123")
                    .header("openai-voice-attachment-owner", "server"),
            ));
            let s = started.clone();
            let on = serve(
                testing::world(false, move |seen| match seen.path() {
                    "/backend-api/tbo/primary" => Some(primary_a("thread-1", "aeon-A")),
                    "/backend-api/tbo/aeon-A/voice/calls" => Some(s.lock().unwrap().clone()),
                    "/backend-api/tbo/aeon-A/voice/calls/rtc_abcdef123/attach" => Some(Answer::json(200, json!({}))),
                    "/backend-api/tbo/aeon-A/voice/calls/rtc_abcdef123/stop" => Some(Answer::json(200, json!({}))),
                    "/backend-api/tbo/aeon-A/voice/calls/rtc_gonegone1/stop" => {
                        Some(Answer::json(409, json!({"detail": "Call  ended <already>"})))
                    }
                    _ => None,
                }),
            );
            for (step, body, text) in [
                ("start", json!({}), features::CALL_OFFER),
                ("start", json!({"offer": "v=1"}), features::CALL_OFFER),
                ("attach", json!({}), features::BAD_CALL),
                ("attach", json!({"callId": "rtc_short"}), features::BAD_CALL),
                ("stop", json!({"callId": "rtc_abcdef123", "durationMs": -1}), features::BAD_CALL),
                ("stop", json!({"callId": "rtc_abcdef123", "durationMs": "5"}), features::BAD_CALL),
            ] {
                let got = on.post(&format!("/api/dot/voice/{step}"), body).await;
                assert_eq!(got.error(), (409, text.into()), "{step}");
            }
            let one_way = on
                .post("/api/dot/voice/start", json!({"offer": CALL_OFFER_SDP.replace("sendrecv", "recvonly")}))
                .await;
            assert_eq!(
                one_way.error(),
                (409, "ChatGPT could not connect the call (a two-way audio offer is required).".into())
            );
            let got = on.post("/api/dot/voice/start", json!({"offer": CALL_OFFER_SDP})).await;
            assert_eq!(
                (got.status, got.json()),
                (200, json!({"answer": "v=0\r\ncall\r\n", "callId": "rtc_abcdef123", "attachmentOwner": "server"}))
            );
            let sent = on.world.fake.seen().into_iter().find(|s| s.path().ends_with("/voice/calls")).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&sent.body).unwrap(), json!({"sdp": CALL_OFFER_SDP}));
            let attached = on.post("/api/dot/voice/attach", json!({"callId": "rtc_abcdef123"})).await;
            assert_eq!((attached.status, attached.json()), (200, json!({"ok": true})));
            let stopped = on
                .post("/api/dot/voice/stop", json!({"callId": "rtc_abcdef123", "durationMs": 1500}))
                .await;
            assert_eq!(stopped.json(), json!({"ok": true}));
            let stop = on.world.fake.seen().into_iter().find(|s| s.path().ends_with("/stop")).unwrap();
            assert_eq!(stop.body, r#"{"client_duration_ms":1500}"#);
            let gone = on.post("/api/dot/voice/stop", json!({"callId": "rtc_gonegone1"})).await;
            assert_eq!(
                gone.error(),
                (409, "ChatGPT could not connect the call (HTTP 409: Call ended already).".into())
            );
            *started.lock().unwrap() = Answer::bytes(201, "application/sdp", b"v=0\r\n")
                .header("location", "https://evil.example/v1/realtime/calls/rtc_abcdef123");
            let bad = on.post("/api/dot/voice/start", json!({"offer": CALL_OFFER_SDP})).await;
            assert_eq!(
                bad.error(),
                (409, "ChatGPT could not connect the call (unexpected Dot voice call origin).".into())
            );
        });
    }

    fn snapshot() -> Vec<u8> {
        crate::dot::picture::encode_png(512, &vec![200; 512 * 512 * 4])
    }

    fn look(shape: &str) -> Value {
        json!({"schemaVersion": 1, "shape": shape, "hereCharacter": {"id": "alfred"}})
    }

    #[test]
    fn the_profile_reads_and_changes_dots_name_and_preset_character() {
        let rt = runtime();
        rt.block_on(async {
            let current = Arc::new(Mutex::new(json!({"display_name": "Dotty", "avatar": "cowboy", "avatar_type": "default"})));
            let changes = Arc::new(Mutex::new(Vec::<Value>::new()));
            let (c, log) = (current.clone(), changes.clone());
            let world = testing::world(false, move |seen| match (seen.method.as_str(), seen.path()) {
                ("GET", "/backend-api/tbo/aeon-A") => Some(Answer::json(200, c.lock().unwrap().clone())),
                ("PATCH", "/backend-api/tbo/aeon-A") => {
                    let change: Value = serde_json::from_str(&seen.body).unwrap();
                    log.lock().unwrap().push(change.clone());
                    let mut now = c.lock().unwrap();
                    for (key, value) in change.as_object().unwrap() {
                        now[key] = value.clone();
                    }
                    Some(Answer::json(200, now.clone()))
                }
                ("POST", "/backend-api/cloud-aeons/avatar-snapshots") => {
                    Some(Answer::json(200, json!({"snapshot": {"id": "snap-1"}})))
                }
                _ => None,
            });
            let catalog = crate::dot::characters::testing::catalog_bytes(
                json!([{"id": "alfred", "title": "Alfred", "appearance": look("blob")}]),
                json!(["alfred"]),
            );
            let portrait = snapshot();
            crate::dot::characters::testing::asar(
                &world.dir.join("webview.asar"),
                &[
                    ("webview/assets/orbit-character-abc123/runtime/orbit-characters.data", &catalog),
                    ("webview/assets/alfred.0123456789.png", &portrait),
                ],
            );
            let on = serve(world);
            let read = on.get("/api/dot/profile").await;
            assert_eq!(
                (read.status, read.json()),
                (200, json!({"name": "Dotty", "avatar": "cowboy", "avatars": ["sunglasses", "bow-tie",
                    "balancing-ball", "cowboy", "beanie", "mustache", "pirate", "feather", "monocle",
                    "party-hat", "bowler", "headphones"], "rendered": false, "character": null,
                    "characters": [{"id": "alfred", "title": "Alfred"}], "kept": false,
                    "appearance": null, "keptAppearance": null, "locked": false}))
            );
            for (body, text) in [
                (json!({}), features::NAME_OR_CHARACTER.to_string()),
                (json!({"name": 5}), features::NAME_OR_CHARACTER.into()),
                (json!({"name": null, "character": null}), features::NAME_OR_CHARACTER.into()),
                (json!({"name": "x".repeat(41)}), "Use a name of 1 to 40 characters.".into()),
                (json!({"character": "nobody"}), features::NO_PRESET.into()),
                (json!({"character": "kept"}), features::KEPT_GONE.into()),
            ] {
                assert_eq!(on.post("/api/dot/profile", body).await.error(), (409, text));
            }
            let renamed = on.post("/api/dot/profile", json!({"name": "  New   name "})).await;
            assert_eq!(renamed.json()["name"], "New name");
            let dressed = on.post("/api/dot/profile", json!({"character": "alfred"})).await.json();
            assert_eq!(dressed["character"], "alfred");
            assert_eq!(dressed["rendered"], true);
            assert_eq!(dressed["appearance"], look("blob"));
            assert_eq!(dressed["locked"], false);
            let sent = changes.lock().unwrap().clone();
            assert_eq!(sent[0], json!({"display_name": "New name"}));
            assert_eq!(sent[1]["avatar_type"], "rendered-interactive");
            assert_eq!(
                sent[1]["avatar_manifest"],
                json!({"schema_version": 1, "resource_bundle_id": "b0c8e5cd46036005caeb910fb296863b7f9d79761438d95e0828e06522dcc614",
                       "appearance": look("blob"), "snapshot": {"id": "snap-1"}})
            );
            let upload = on.world.fake.seen().into_iter()
                .find(|s| s.path() == "/backend-api/cloud-aeons/avatar-snapshots").unwrap();
            assert!(upload
                .header("content-type")
                .is_some_and(|kind| kind.starts_with("multipart/form-data; boundary=")));
            // The same character again changes nothing.
            on.post("/api/dot/profile", json!({"character": "alfred"})).await;
            assert_eq!(changes.lock().unwrap().len(), 2);
            // The status now carries the character ChatGPT draws.
            let status = on.get("/api/status").await.json();
            assert_eq!(status["statuses"]["dot"]["dotProfile"]["appearance"], look("blob"));
            // The person's own design is never replaced without a copy to put back.
            *current.lock().unwrap() = json!({"display_name": "Dotty", "avatar_type": "rendered-interactive",
                "avatar_manifest": {"appearance": look("own")}});
            let mine = on.post("/api/dot/profile", json!({"character": "alfred"})).await;
            assert_eq!(mine.error(), (409, features::CANNOT_KEEP.into()));
            assert_eq!(changes.lock().unwrap().len(), 2);
            // A rename still works on a design Clovy cannot keep, which shows as locked.
            let renamed = on.post("/api/dot/profile", json!({"name": "Mine"})).await.json();
            assert_eq!(renamed["name"], "Mine");
            assert_eq!(
                (renamed["locked"].clone(), renamed["character"].clone(), renamed["kept"].clone()),
                (json!(true), Value::Null, json!(false))
            );
            let none = format!("dot-{}", "0".repeat(24));
            assert_eq!(
                on.get(&format!("/api/{none}/profile")).await.error(),
                (409, features::CONNECT_EDIT.into())
            );
        });
    }

    #[test]
    fn pictures_need_the_current_key_and_a_kept_character() {
        let rt = runtime();
        rt.block_on(async {
            let on = serve(testing::world(false, |_| None));
            let avatar = on.get(&format!("/api/dot/avatar/{}", "ab".repeat(32))).await;
            assert_eq!(avatar.error(), (404, NO_AVATAR.into()));
            let kept = on.get("/api/dot/kept-character").await;
            assert_eq!(kept.error(), (404, NO_KEPT.into()));
            // A kept character, in Agent Hub's file and under its key.
            let key = crate::dot::service::sha256_hex(&format!("{}\0!matrix-A:mossline.localhost", on.world.logins[0]));
            let png = snapshot();
            let encoded = {
                use base64::Engine;
                base64::engine::general_purpose::STANDARD.encode(&png)
            };
            let kept_file = json!({ key: {"appearance": look("own"), "bundle": "", "type": "image/png",
                "picture": encoded}});
            std::fs::write(on.world.dir.join("clovy-kept-characters.json"), kept_file.to_string()).unwrap();
            let kept = on.get("/api/dot/kept-character").await;
            assert_eq!(kept.status, 200);
            assert_eq!(kept.headers["content-type"], "image/png");
            assert_eq!(kept.headers["cache-control"], "no-store");
            assert_eq!(kept.body, png);
        });
    }

    #[test]
    fn transcription_asks_chatgpt_first_then_agent_hub() {
        let rt = runtime();
        rt.block_on(async {
            let answers = Arc::new(Mutex::new(Answer::json(
                200,
                json!({"text": "  hello there "}),
            )));
            let a = answers.clone();
            let on = serve(testing::world(false, move |seen| {
                (seen.path() == "/backend-api/transcribe").then(|| a.lock().unwrap().clone())
            }));
            use base64::Engine;
            let wav = base64::engine::general_purpose::STANDARD.encode(b"RIFF....WAVE");
            for (body, status, text) in [
                (json!({"agent": "dot"}), 400, NO_AUDIO),
                (json!({"wavBase64": "@@@"}), 400, BAD_AUDIO),
                (json!({"wavBase64": ""}), 400, NO_AUDIO),
            ] {
                assert_eq!(
                    on.post("/api/transcribe", body).await.error(),
                    (status, text.into())
                );
            }
            let got = on
                .post(
                    "/api/transcribe",
                    json!({"agent": "dot", "wavBase64": wav, "language": "fr"}),
                )
                .await;
            assert_eq!(
                (got.status, got.json()),
                (200, json!({"text": "hello there", "provider": "chatgpt"}))
            );
            let sent = on
                .world
                .fake
                .seen()
                .into_iter()
                .find(|s| s.path() == "/backend-api/transcribe")
                .unwrap();
            assert!(sent.body.contains("filename=\"speech.wav\""));
            assert!(sent.body.contains("name=\"language\"\r\n\r\nfr"));
            // Another agent is transcribed with the first Dot account too.
            let other = on
                .post(
                    "/api/transcribe",
                    json!({"agent": "instinct", "wavBase64": wav}),
                )
                .await;
            assert_eq!(other.json()["provider"], "chatgpt");
            // ChatGPT failing: Agent Hub (Grok) is asked, and its 503 carries ChatGPT's reason.
            *answers.lock().unwrap() = Answer::json(500, json!({}));
            let failed = on
                .post("/api/transcribe", json!({"agent": "dot", "wavBase64": wav}))
                .await;
            assert_eq!(failed.status, 503);
            assert_ne!(failed.error().1, NO_TRANSCRIBER);
            let grok = on
                .post(
                    "/api/transcribe",
                    json!({"agent": "dot", "wavBase64": wav, "pcmBase64": "AAAA"}),
                )
                .await;
            assert_eq!(
                grok.json(),
                json!({"text": "from grok", "provider": "grok"})
            );
            // A Grok agent asks Agent Hub first.
            *answers.lock().unwrap() = Answer::json(200, json!({"text": "dot words"}));
            let grok_first = on
                .post(
                    "/api/transcribe",
                    json!({"agent": "grok", "wavBase64": wav, "pcmBase64": "AAAA"}),
                )
                .await;
            assert_eq!(grok_first.json()["provider"], "grok");
            let fallback = on
                .post(
                    "/api/transcribe",
                    json!({"agent": "grok", "wavBase64": wav}),
                )
                .await;
            assert_eq!(
                fallback.json(),
                json!({"text": "dot words", "provider": "chatgpt"})
            );
            let hub_calls = on
                .hub
                .lock()
                .unwrap()
                .iter()
                .filter(|l| l.starts_with("POST /api/transcribe"))
                .count();
            assert_eq!(hub_calls, 4);
            assert!(grok_route("grok-0123abcd-0123-4567-89ab-0123456789ab"));
            assert!(!grok_route("grok-0123ABCD-0123-4567-89ab-0123456789ab"));
        });
    }

    #[test]
    fn transcription_without_a_dot_account_says_so() {
        let rt = runtime();
        rt.block_on(async {
            let on = serve(testing::world(false, |_| None));
            on.post("/api/dot/accounts/dot/remove", json!({})).await;
            use base64::Engine;
            let wav = base64::engine::general_purpose::STANDARD.encode(b"RIFF");
            let got = on
                .post("/api/transcribe", json!({"agent": "dot", "wavBase64": wav}))
                .await;
            assert_eq!(got.error(), (503, features::NEEDS_ACCOUNT.into()));
        });
    }

    #[test]
    fn a_bug_report_names_the_cores_ready_dots_to_agent_hub() {
        let rt = runtime();
        rt.block_on(async {
            let on = serve(testing::world(true, |_| None));
            on.get("/api/status").await;
            let report = on
                .send(
                    on.http
                        .get(on.url("/api/report-bug/details"))
                        .header("x-clovy-dot-ready", "9")
                        .header("cookie", format!("inbox_session={TOKEN}")),
                )
                .await;
            assert_eq!(report.status, 404);
            let seen = on.hub_headers.lock().unwrap().clone();
            let sent: Vec<&String> = seen
                .iter()
                .filter(|h| h.starts_with("x-clovy-dot-ready:"))
                .collect();
            assert_eq!(sent, vec!["x-clovy-dot-ready: 2"]);
            // Other routes never carry it.
            on.hub_headers.lock().unwrap().clear();
            on.send(
                on.http
                    .get(on.url("/api/other"))
                    .header("x-clovy-dot-ready", "9"),
            )
            .await;
            assert!(!on
                .hub_headers
                .lock()
                .unwrap()
                .iter()
                .any(|h| h.starts_with("x-clovy-dot-ready")));
        });
    }
}
