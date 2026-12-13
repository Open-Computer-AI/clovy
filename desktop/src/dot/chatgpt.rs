//! The ChatGPT backend-api calls the Dot core makes with an account's own sign-in.
//!
//! Ports the call semantics of `DotChatGPT.do`/`attempt`/`request` and the room checks of
//! `session`/`verify`/`members` in `agent-hub/dot_chatgpt.py`. One difference: on a 401
//! Python re-read the bridge's sign-in; here the core renews it itself, through
//! [`Accounts::renew_rejected`], once.
//!
//! No error or log line carries a token.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use reqwest::Method;
use serde_json::{json, Value};

use super::accounts::{escape, read_limited, AccountError, Accounts, Credentials, ReadFailure};
use super::history::{self, Page};

pub const BACKEND: &str = "https://chatgpt.com/backend-api";
/// The bridge's request identity, which Agent Hub kept, so ChatGPT sees the same client.
pub const AGENT: &str = "BeeperDotsBridge/0.1";
/// A Dot's live socket must be ChatGPT's.
pub const WS_PREFIX: &str = "wss://ws.chatgpt.com/";
const MAX_RESPONSE: usize = 4 << 20;
const MAX_ERROR: usize = 4096;
const READ_RETRY_DELAY: Duration = Duration::from_secs(1);
const CURSOR_LIMIT: usize = 512;
const TEXT_LIMIT: usize = 10_000;
const DETAIL_LIMIT: usize = 300;

pub const NOT_FOUND: &str = "Dot room not found";
pub const UNVERIFIED: &str = "The Dot room could not be verified";
pub const TRANSPORT: &str = "ChatGPT transport failed; delivery may be unknown";
pub const UNEXPECTED: &str = "ChatGPT returned an unexpected response";
pub const TOO_LARGE: &str = "ChatGPT response exceeded the supported size";
pub const UNCONFIRMED: &str =
    "Dot delivery is unconfirmed. Check the conversation before retrying.";
pub const BAD_CURSOR: &str = "Invalid history cursor";
pub const BAD_TEXT: &str = "Enter a message between 1 and 10,000 characters.";

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// The room is not one of this account's Dot rooms. No call was made.
    NotFound,
    /// ChatGPT does not say this is the Dot's one-to-one room with the signed-in person.
    Unverified,
    SignIn(AccountError),
    /// ChatGPT answered with an error status. `detail` is ChatGPT's reason, never a token.
    Upstream {
        status: u16,
        detail: String,
    },
    Transport,
    Unexpected,
    TooLarge,
    /// A send may or may not have reached ChatGPT.
    Unconfirmed,
    BadCursor,
    BadText,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str(NOT_FOUND),
            Self::Unverified => f.write_str(UNVERIFIED),
            Self::SignIn(error) => error.fmt(f),
            Self::Upstream { status, detail } if detail.is_empty() => {
                write!(f, "ChatGPT returned HTTP {status}")
            }
            Self::Upstream { status, detail } => {
                write!(f, "ChatGPT returned HTTP {status}: {detail}")
            }
            Self::Transport => f.write_str(TRANSPORT),
            Self::Unexpected => f.write_str(UNEXPECTED),
            Self::TooLarge => f.write_str(TOO_LARGE),
            Self::Unconfirmed => f.write_str(UNCONFIRMED),
            Self::BadCursor => f.write_str(BAD_CURSOR),
            Self::BadText => f.write_str(BAD_TEXT),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    /// The HTTP status a window route answers this with.
    pub fn status(&self) -> u16 {
        match self {
            Self::NotFound => 404,
            Self::BadCursor | Self::BadText => 400,
            Self::SignIn(_) | Self::Unconfirmed => 409,
            Self::Unverified
            | Self::Upstream { .. }
            | Self::Transport
            | Self::Unexpected
            | Self::TooLarge => 502,
        }
    }
}

/// `GET /tbo/primary`'s profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub id: String,
    pub display_name: String,
    pub messaging_room_id: String,
    pub active_root_thread_id: String,
}

/// A room ChatGPT confirmed is the Dot's one-to-one room with the signed-in person.
#[derive(Debug, Clone)]
pub struct VerifiedRoom {
    /// ChatGPT's answer, members included.
    pub room: Value,
    pub dot_member: String,
    pub human_member: String,
    /// The saved room state, as `history::project_history` reads it.
    pub state: Value,
}

/// Where a page of messages starts.
#[derive(Debug, Clone, Copy)]
pub enum Cursor<'a> {
    Newest,
    Before(&'a str),
    After(&'a str),
    Around(&'a str),
}

/// A message ChatGPT took.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub id: String,
    pub request_id: String,
}

/// A request body: JSON, or bytes with their own content type (a multipart upload).
#[derive(Clone, Copy)]
pub enum Body<'a> {
    Json(&'a Value),
    Raw {
        content_type: &'a str,
        bytes: &'a [u8],
    },
}

/// A file ChatGPT keeps for a room: what `GET /messaging/rooms/<room>/files/<id>` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomFile {
    pub name: String,
    pub mime_type: String,
    pub download_url: String,
}

/// One account's backend-api.
pub struct ChatGpt {
    http: reqwest::Client,
    base: String,
    accounts: Arc<Accounts>,
    login: String,
    retry_delay: Duration,
}

/// A UUID v4 from random bytes.
pub fn request_id() -> String {
    let mut bytes = super::accounts::random_bytes(16);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

/// ChatGPT's reason from an error body, the way the bridge's `newHTTPError` reads it; dropped
/// if it could hold a token.
fn detail(raw: &[u8], credentials: &Credentials) -> String {
    let parsed: Value = serde_json::from_slice(raw).unwrap_or(Value::Null);
    let message = |value: Option<&Value>| {
        value
            .and_then(|v| v.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let found = match parsed.get("detail") {
        Some(Value::String(detail)) => detail.clone(),
        Some(detail @ Value::Object(_)) => message(Some(detail)),
        Some(Value::Null) => message(parsed.get("error")),
        Some(_) => String::new(),
        None => message(parsed.get("error")),
    };
    let found = history::strip(&found);
    if found.contains(&credentials.access_token) || found.contains("eyJ") {
        return String::new();
    }
    found.chars().take(DETAIL_LIMIT).collect()
}

impl ChatGpt {
    pub fn new(http: reqwest::Client, accounts: Arc<Accounts>, login: &str) -> Self {
        Self {
            http,
            base: BACKEND.into(),
            accounts,
            login: login.into(),
            retry_delay: READ_RETRY_DELAY,
        }
    }

    pub fn with_base(mut self, base: &str) -> Self {
        self.base = base.trim_end_matches('/').into();
        self
    }

    pub fn with_retry_delay(mut self, delay: Duration) -> Self {
        self.retry_delay = delay;
        self
    }

    pub fn login(&self) -> &str {
        &self.login
    }

    /// `do`: one more try, after a second, for a read that met a 502 to 504.
    async fn call(&self, method: Method, path: &str, body: Option<&Value>) -> Result<Value, Error> {
        let raw = self
            .call_raw(method, path, body.map(Body::Json), MAX_RESPONSE)
            .await?;
        serde_json::from_slice(&raw).map_err(|_| Error::Unexpected)
    }

    /// `call` for any body, answering the raw bytes (at most `limit`).
    async fn call_raw(
        &self,
        method: Method,
        path: &str,
        body: Option<Body<'_>>,
        limit: usize,
    ) -> Result<Vec<u8>, Error> {
        match self.attempt(&method, path, body, limit).await {
            Err(Error::Upstream {
                status: 502..=504, ..
            }) if method == Method::GET => {
                tokio::time::sleep(self.retry_delay).await;
                self.attempt(&method, path, body, limit).await
            }
            other => other,
        }
    }

    /// `attempt`: on a 401, renew once and try once more.
    async fn attempt(
        &self,
        method: &Method,
        path: &str,
        body: Option<Body<'_>>,
        limit: usize,
    ) -> Result<Vec<u8>, Error> {
        let credentials = self
            .accounts
            .credentials(&self.login)
            .await
            .map_err(Error::SignIn)?;
        match self.request(&credentials, method, path, body, limit).await {
            Err(Error::Upstream { status: 401, .. }) => {
                let renewed = self
                    .accounts
                    .renew_rejected(&self.login, &credentials.access_token)
                    .await
                    .map_err(Error::SignIn)?;
                self.request(&renewed, method, path, body, limit).await
            }
            other => other,
        }
    }

    async fn request(
        &self,
        credentials: &Credentials,
        method: &Method,
        path: &str,
        body: Option<Body<'_>>,
        limit: usize,
    ) -> Result<Vec<u8>, Error> {
        let mut request = self
            .http
            .request(method.clone(), format!("{}{path}", self.base))
            .header(
                AUTHORIZATION,
                format!("Bearer {}", credentials.access_token),
            )
            .header("ChatGPT-Account-Id", &credentials.account)
            .header("X-OpenAI-Expected-Account-Id", &credentials.account)
            .header(ACCEPT, "application/json")
            .header(USER_AGENT, AGENT);
        match body {
            Some(Body::Json(body)) => {
                request = request
                    .header(CONTENT_TYPE, "application/json")
                    .body(body.to_string());
            }
            Some(Body::Raw {
                content_type,
                bytes,
            }) => {
                request = request
                    .header(CONTENT_TYPE, content_type)
                    .body(bytes.to_vec());
            }
            None => {}
        }
        let response = request.send().await.map_err(|_| Error::Transport)?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let raw = read_limited(response, MAX_ERROR).await.unwrap_or_default();
            return Err(Error::Upstream {
                status,
                detail: detail(&raw, credentials),
            });
        }
        read_limited(response, limit)
            .await
            .map_err(|failure| match failure {
                ReadFailure::TooLarge => Error::TooLarge,
                ReadFailure::Transport => Error::Transport,
            })
    }

    /// `GET /tbo/primary`: the account's Dot.
    pub async fn primary(&self) -> Result<Profile, Error> {
        let answer = self.call(Method::GET, "/tbo/primary", None).await?;
        let profile = answer
            .get("profile")
            .filter(|p| p.is_object())
            .ok_or(Error::Unexpected)?;
        let profile = Profile {
            id: text(profile, "id").into(),
            display_name: text(profile, "display_name").into(),
            messaging_room_id: text(profile, "messaging_room_id").into(),
            active_root_thread_id: text(profile, "active_root_thread_id").into(),
        };
        if profile.id.is_empty() || profile.messaging_room_id.is_empty() {
            return Err(Error::Unexpected);
        }
        Ok(profile)
    }

    /// `session`: the saved Dot room `id` (its ChatGPT messaging room id), checked with
    /// ChatGPT. A room this account never linked is refused without a call.
    pub async fn room(&self, id: &str) -> Result<VerifiedRoom, Error> {
        let account = self.accounts.account(&self.login).map_err(Error::SignIn)?;
        let state = account
            .rooms
            .iter()
            .find(|(key, state)| {
                key.as_str() == id
                    || state
                        .pointer("/profile/messaging_room_id")
                        .and_then(Value::as_str)
                        == Some(id)
            })
            .map(|(_, state)| state.clone())
            .ok_or(Error::NotFound)?;
        let saved = |pointer: &str| {
            state
                .pointer(pointer)
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .map(String::from)
        };
        let (Some(dot_id), Some(messaging)) =
            (saved("/profile/id"), saved("/profile/messaging_room_id"))
        else {
            return Err(Error::Unverified);
        };
        let path = format!("/messaging/rooms/{}", escape(&messaging));
        let room = match self.call(Method::GET, &path, None).await {
            Ok(room) => room,
            Err(Error::SignIn(error)) => return Err(Error::SignIn(error)),
            Err(_) => return Err(Error::Unverified),
        };
        let credentials = self
            .accounts
            .credentials(&self.login)
            .await
            .map_err(Error::SignIn)?;
        let (dot, human) =
            members(&room, &dot_id, &messaging, &credentials).ok_or(Error::Unverified)?;
        if Some(&dot) != saved("/dot_member").as_ref()
            || Some(&human) != saved("/human_member").as_ref()
        {
            return Err(Error::Unverified);
        }
        Ok(VerifiedRoom {
            room,
            dot_member: dot,
            human_member: human,
            state,
        })
    }

    /// A page of `room`'s messages, read through `history::read_page`.
    pub async fn messages(
        &self,
        room: &str,
        cursor: Cursor<'_>,
        limit: usize,
    ) -> Result<Page, Error> {
        let mut query = format!("limit={}", limit.clamp(1, 100));
        let (name, at) = match cursor {
            Cursor::Newest => ("", ""),
            Cursor::Before(at) => ("before", at),
            Cursor::After(at) => ("after", at),
            Cursor::Around(at) => ("around", at),
        };
        if !name.is_empty() {
            if at.is_empty() || at.len() > CURSOR_LIMIT {
                return Err(Error::BadCursor);
            }
            query.push_str(&format!("&{name}={}", escape(at)));
        }
        let path = format!("/messaging/rooms/{}/messages?{query}", escape(room));
        let page = self.call(Method::GET, &path, None).await?;
        history::read_page(&page).map_err(|_| Error::Unexpected)
    }

    /// Sends `text` to `room`. Delivered only when ChatGPT answers the message id for our
    /// request id; anything less is `Unconfirmed`.
    pub async fn send(&self, room: &str, text: &str) -> Result<Sent, Error> {
        let length = text.trim().chars().count();
        if length == 0 || length > TEXT_LIMIT {
            return Err(Error::BadText);
        }
        self.post_message(room, json!({"content": {"text": text}}))
            .await
    }

    /// Sends a message body (`content` and any of `reply_to`, `message_metadata`) with a new
    /// request id, confirmed as [`ChatGpt::send`] confirms. Text may be empty only with files.
    pub async fn post_message(&self, room: &str, mut body: Value) -> Result<Sent, Error> {
        let text = body.pointer("/content/text").and_then(Value::as_str);
        let files = body
            .pointer("/content/attachments")
            .and_then(Value::as_array)
            .is_some_and(|files| !files.is_empty());
        let length = text.map_or(0, |text| text.trim().chars().count());
        if text.is_none() || length > TEXT_LIMIT || (length == 0 && !files) {
            return Err(Error::BadText);
        }
        let request_id = request_id();
        let Some(fields) = body.as_object_mut() else {
            return Err(Error::BadText);
        };
        fields.insert("request_id".into(), json!(request_id));
        fields.insert("idempotency_token".into(), json!(request_id));
        let path = format!("/messaging/rooms/{}/messages", escape(room));
        match self.call(Method::POST, &path, Some(&body)).await {
            Ok(answer) => {
                let id = self::text(&answer, "id");
                if id.is_empty() || self::text(&answer, "request_id") != request_id {
                    return Err(Error::Unconfirmed);
                }
                Ok(Sent {
                    id: id.into(),
                    request_id,
                })
            }
            Err(Error::Transport | Error::Unexpected | Error::TooLarge) => Err(Error::Unconfirmed),
            Err(Error::Upstream { status, .. }) if status >= 500 => Err(Error::Unconfirmed),
            Err(error) => Err(error),
        }
    }

    /// `POST /messaging/rooms/<room>/files`: uploads one file as multipart field `file` and
    /// answers its file id.
    pub async fn upload(
        &self,
        room: &str,
        name: &str,
        mime: &str,
        bytes: &[u8],
    ) -> Result<String, Error> {
        let boundary = format!("clovy-{}", super::accounts::random_hex(16));
        let quoted: String = name
            .chars()
            .map(|c| match c {
                '"' => "%22".to_string(),
                '\\' => "%5C".to_string(),
                c => c.to_string(),
            })
            .collect();
        let mut form = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{quoted}\"\r\nContent-Type: {mime}\r\n\r\n"
        )
        .into_bytes();
        form.extend_from_slice(bytes);
        form.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let content_type = format!("multipart/form-data; boundary={boundary}");
        let path = format!("/messaging/rooms/{}/files", escape(room));
        let body = Body::Raw {
            content_type: &content_type,
            bytes: &form,
        };
        let raw = self
            .call_raw(Method::POST, &path, Some(body), MAX_RESPONSE)
            .await?;
        let answer: Value = serde_json::from_slice(&raw).map_err(|_| Error::Unexpected)?;
        let id = text(&answer, "id");
        if id.is_empty() {
            return Err(Error::Unexpected);
        }
        Ok(id.into())
    }

    /// `GET /messaging/rooms/<room>/files/<file id>`.
    pub async fn file(&self, room: &str, file_id: &str) -> Result<RoomFile, Error> {
        let path = format!(
            "/messaging/rooms/{}/files/{}",
            escape(room),
            escape(file_id)
        );
        let answer = self.call(Method::GET, &path, None).await?;
        let found = RoomFile {
            name: text(&answer, "name").into(),
            mime_type: text(&answer, "mime_type").into(),
            download_url: text(&answer, "download_url").into(),
        };
        if found.download_url.is_empty() {
            return Err(Error::Unexpected);
        }
        Ok(found)
    }

    /// The bytes behind a file's `download_url`, at most `limit`. ChatGPT's own storage path
    /// (`/backend-api/estuary/...`) is read with this sign-in; any other address only when it
    /// is ChatGPT's signed file storage (`https://*.oaiusercontent.com`), with no sign-in.
    pub async fn download(&self, url: &str, limit: usize) -> Result<Vec<u8>, Error> {
        let estuary = format!("{}/estuary/", self.base);
        let path = if let Some(rest) = url.strip_prefix(&self.base) {
            url.starts_with(&estuary).then(|| rest.to_string())
        } else {
            url.strip_prefix("/backend-api/estuary/")
                .map(|rest| format!("/estuary/{rest}"))
        };
        if let Some(path) = path {
            return self.call_raw(Method::GET, &path, None, limit).await;
        }
        if !signed_storage(url) {
            return Err(Error::NotFound);
        }
        let response = self
            .http
            .get(url)
            .header(USER_AGENT, AGENT)
            .send()
            .await
            .map_err(|_| Error::Transport)?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(Error::Upstream {
                status,
                detail: String::new(),
            });
        }
        read_limited(response, limit)
            .await
            .map_err(|failure| match failure {
                ReadFailure::TooLarge => Error::TooLarge,
                ReadFailure::Transport => Error::Transport,
            })
    }

    /// `GET .../messages/<message>/elicitation?inspect=true`: the open request and the
    /// `request_fingerprint` an answer must echo.
    pub async fn elicitation(&self, room: &str, message: &str) -> Result<Value, Error> {
        let path = format!(
            "/messaging/rooms/{}/messages/{}/elicitation?inspect=true",
            escape(room),
            escape(message)
        );
        self.call(Method::GET, &path, None).await
    }

    /// `POST .../messages/<message>/elicitation/response`. Never repeated: an answer that
    /// may have arrived is not sent twice.
    pub async fn answer_elicitation(
        &self,
        room: &str,
        message: &str,
        body: &Value,
    ) -> Result<Value, Error> {
        let path = format!(
            "/messaging/rooms/{}/messages/{}/elicitation/response",
            escape(room),
            escape(message)
        );
        self.call(Method::POST, &path, Some(body)).await
    }

    /// `GET /celsius/ws/user`: the account's live socket, which must be ChatGPT's.
    pub async fn ws_url(&self) -> Result<String, Error> {
        let answer = self.call(Method::GET, "/celsius/ws/user", None).await?;
        let url = text(&answer, "websocket_url");
        let clean = url.len() > WS_PREFIX.len()
            && url.starts_with(WS_PREFIX)
            && url.bytes().all(|b| b.is_ascii_graphic());
        if !clean {
            return Err(Error::Unexpected);
        }
        Ok(url.into())
    }
}

/// `https://<anything>.oaiusercontent.com/...` with no user, password or port.
fn signed_storage(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.contains(['@', ':'])
        && host.len() > ".oaiusercontent.com".len()
        && host.to_ascii_lowercase().ends_with(".oaiusercontent.com")
        && url.bytes().all(|b| b.is_ascii_graphic())
}

/// `verify` + `members`: the one Dot and the one human, who must be the signed-in user.
fn members(
    room: &Value,
    dot_id: &str,
    messaging: &str,
    credentials: &Credentials,
) -> Option<(String, String)> {
    let is_dot_room = room.is_object()
        && text(room, "type") == "DM"
        && text(room, "app_source") == "chatgpt:messaging"
        && text(room, "id") == messaging
        && text(room, "aeon_id") == dot_id;
    if !is_dot_room {
        return None;
    }
    let all = room
        .get("members")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let verified_dot = all.iter().any(|member| {
        member.is_object()
            && text(member, "aeon_id") == dot_id
            && !text(member, "account_user_id").is_empty()
    });
    if !verified_dot {
        return None;
    }
    let (mut dot, mut human) = ("", "");
    for member in all.iter().filter(|m| m.is_object()) {
        let aeon = text(member, "aeon_id");
        if aeon == dot_id {
            dot = text(member, "account_user_id");
        } else if aeon.is_empty() {
            if !human.is_empty() {
                return None;
            }
            human = text(member, "account_user_id");
        }
    }
    if dot.is_empty() || human.is_empty() || all.len() != 2 {
        return None;
    }
    if human != credentials.user && human != credentials.account_user {
        return None;
    }
    Some((dot.into(), human.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dot::accounts::{test_client, Account, Endpoints, Kind, Vault};
    use crate::dot::fake::{dead_origin, token, Fake, MemorySecrets, Reply, Seen};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    const NOW: i64 = 1_800_000_000;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn state() -> Value {
        json!({"profile": {"id": "dot-1", "messaging_room_id": "room-1"},
               "dot_member": "dot-user", "human_member": "U",
               "linked": "2026-12-01T10:00:00Z", "baseline": "m-0"})
    }

    fn good_room() -> Value {
        json!({"id": "room-1", "type": "DM", "app_source": "chatgpt:messaging", "aeon_id": "dot-1",
               "members": [{"aeon_id": "dot-1", "account_user_id": "dot-user"},
                           {"aeon_id": "", "account_user_id": "U"}]})
    }

    struct Setup {
        client: ChatGpt,
        access: String,
    }

    fn setup(origin: &str) -> Setup {
        let accounts = Arc::new(Accounts::new(
            Vault::new(Arc::new(MemorySecrets::default())),
            test_client(),
            Endpoints {
                auth: origin.into(),
                chatgpt: origin.into(),
                codex_auth: PathBuf::new(),
            },
            Arc::new(|| NOW),
        ));
        let access = token("A", "U", NOW + 36_000, "old");
        let mut account = Account::new(Kind::Device, &access, Some("refresh-old".into())).unwrap();
        account.rooms.insert("room-1".into(), state());
        accounts.insert(account.clone()).unwrap();
        let client = ChatGpt::new(test_client(), accounts, &account.login)
            .with_base(&format!("{origin}/backend-api"))
            .with_retry_delay(Duration::from_millis(10));
        Setup { client, access }
    }

    fn failed<T>(result: Result<T, Error>) -> Error {
        match result {
            Ok(_) => panic!("expected an error"),
            Err(error) => error,
        }
    }

    fn backend(seen: &[Seen]) -> Vec<&Seen> {
        seen.iter()
            .filter(|s| s.path().starts_with("/backend-api"))
            .collect()
    }

    #[test]
    fn every_call_carries_the_accounts_sign_in() {
        let fake = Fake::queue(vec![Reply::json(
            200,
            json!({"profile": {"id": "dot-1", "display_name": "Dot", "messaging_room_id": "room-1",
                               "active_root_thread_id": "thread-1", "status": "ok"}}),
        )]);
        let setup = setup(&fake.origin);
        let profile = runtime().block_on(setup.client.primary()).unwrap();
        assert_eq!(
            profile,
            Profile {
                id: "dot-1".into(),
                display_name: "Dot".into(),
                messaging_room_id: "room-1".into(),
                active_root_thread_id: "thread-1".into(),
            }
        );
        let seen = &fake.seen()[0];
        assert_eq!(
            (seen.method.as_str(), seen.target.as_str()),
            ("GET", "/backend-api/tbo/primary")
        );
        let bearer = format!("Bearer {}", setup.access);
        assert_eq!(seen.header("authorization"), Some(bearer.as_str()));
        assert_eq!(seen.header("chatgpt-account-id"), Some("A"));
        assert_eq!(seen.header("x-openai-expected-account-id"), Some("A"));
        assert_eq!(seen.header("accept"), Some("application/json"));
        assert_eq!(seen.header("user-agent"), Some(AGENT));
        // A profile without its room is not a Dot.
        let fake = Fake::queue(vec![Reply::json(200, json!({"profile": {"id": "dot-1"}}))]);
        let setup = self::setup(&fake.origin);
        assert_eq!(
            runtime().block_on(setup.client.primary()),
            Err(Error::Unexpected)
        );
    }

    #[test]
    fn a_401_renews_once_and_retries_once() {
        let fresh = token("A", "U", NOW + 72_000, "new");
        let answered = fresh.clone();
        let calls = AtomicUsize::new(0);
        let fake = Fake::new(move |seen| match seen.path() {
            "/oauth/token" => Reply::json(200, json!({"access_token": answered})),
            _ if calls.fetch_add(1, Ordering::SeqCst) == 0 => Reply::json(401, json!({})),
            _ => Reply::json(
                200,
                json!({"websocket_url": "wss://ws.chatgpt.com/socket?x=1"}),
            ),
        });
        let setup = setup(&fake.origin);
        let url = runtime().block_on(setup.client.ws_url()).unwrap();
        assert_eq!(url, "wss://ws.chatgpt.com/socket?x=1");
        let seen = fake.seen();
        let paths: Vec<&str> = seen.iter().map(Seen::path).collect();
        assert_eq!(
            paths,
            [
                "/backend-api/celsius/ws/user",
                "/oauth/token",
                "/backend-api/celsius/ws/user"
            ]
        );
        let bearer = format!("Bearer {fresh}");
        assert_eq!(seen[2].header("authorization"), Some(bearer.as_str()));
        // Still refused after renewing: one renewal, one retry, then the error.
        let fresh = token("A", "U", NOW + 72_000, "new");
        let fake = Fake::new(move |seen| match seen.path() {
            "/oauth/token" => Reply::json(200, json!({"access_token": fresh})),
            _ => Reply::json(401, json!({"detail": "Unauthorized"})),
        });
        let setup = self::setup(&fake.origin);
        let error = runtime().block_on(setup.client.ws_url()).unwrap_err();
        assert_eq!(
            error,
            Error::Upstream {
                status: 401,
                detail: "Unauthorized".into()
            }
        );
        assert_eq!(backend(&fake.seen()).len(), 2);
        assert_eq!(fake.seen().len(), 3);
    }

    #[test]
    fn a_read_that_meets_a_gateway_error_is_tried_once_more() {
        let fake = Fake::queue(vec![
            Reply::json(503, json!({})),
            Reply::json(200, json!({"websocket_url": "wss://ws.chatgpt.com/a"})),
        ]);
        let setup = setup(&fake.origin);
        assert!(runtime().block_on(setup.client.ws_url()).is_ok());
        assert_eq!(fake.seen().len(), 2);
        let fake = Fake::queue(vec![
            Reply::json(503, json!({})),
            Reply::json(502, json!({})),
        ]);
        let setup = self::setup(&fake.origin);
        assert!(matches!(
            runtime().block_on(setup.client.ws_url()),
            Err(Error::Upstream { status: 502, .. })
        ));
        assert_eq!(fake.seen().len(), 2);
        // A send is never repeated.
        let fake = Fake::queue(vec![Reply::json(503, json!({}))]);
        let setup = self::setup(&fake.origin);
        assert_eq!(
            runtime().block_on(setup.client.send("room-1", "hi")),
            Err(Error::Unconfirmed)
        );
        assert_eq!(fake.seen().len(), 1);
    }

    #[test]
    fn only_a_verified_dot_room_of_the_account_is_used() {
        let fake = Fake::queue(vec![Reply::json(200, good_room())]);
        let setup = setup(&fake.origin);
        let rt = runtime();
        let room = rt.block_on(setup.client.room("room-1")).unwrap();
        assert_eq!(
            (room.dot_member.as_str(), room.human_member.as_str()),
            ("dot-user", "U")
        );
        assert_eq!(room.state, state());
        assert_eq!(fake.seen()[0].target, "/backend-api/messaging/rooms/room-1");
        // A room the account never linked: refused with no call.
        let fake = Fake::queue(vec![]);
        let setup = self::setup(&fake.origin);
        assert_eq!(
            rt.block_on(setup.client.room("room-2")).unwrap_err(),
            Error::NotFound
        );
        assert_eq!(Error::NotFound.status(), 404);
        assert!(fake.seen().is_empty());
        let edits: Vec<fn(&mut Value)> = vec![
            |r| r["type"] = json!("GROUP"),
            |r| r["app_source"] = json!("chatgpt:other"),
            |r| r["id"] = json!("room-9"),
            |r| r["aeon_id"] = json!("dot-9"),
            |r| {
                r["members"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"aeon_id": "dot-2", "account_user_id": "x"}))
            },
            |r| r["members"][1]["account_user_id"] = json!("someone-else"),
            |r| r["members"][0]["account_user_id"] = json!("other-dot"),
            |r| r["members"][0] = json!({"aeon_id": "", "account_user_id": "U"}),
            |r| r["members"] = json!([{"aeon_id": "dot-1", "account_user_id": "dot-user"}]),
            |r| *r = json!([]),
        ];
        for edit in edits {
            let mut answer = good_room();
            edit(&mut answer);
            let fake = Fake::queue(vec![Reply::json(200, answer.clone())]);
            let setup = self::setup(&fake.origin);
            assert_eq!(
                rt.block_on(setup.client.room("room-1")).unwrap_err(),
                Error::Unverified,
                "{answer}"
            );
        }
        // ChatGPT failing is also "could not be verified".
        let fake = Fake::queue(vec![Reply::json(404, json!({}))]);
        let setup = self::setup(&fake.origin);
        let error = rt.block_on(setup.client.room("room-1")).unwrap_err();
        assert_eq!(
            (error.to_string().as_str(), error.status()),
            (UNVERIFIED, 502)
        );
    }

    #[test]
    fn messages_reads_a_page_from_a_cursor() {
        let target = Mutex::new(Vec::new());
        let seen_targets = Arc::new(target);
        let log = seen_targets.clone();
        let fake = Fake::new(move |seen| {
            log.lock().unwrap().push(seen.target.clone());
            Reply::json(
                200,
                json!({"items": [{"id": "m-1", "created_at": "2026-12-01T10:00:01.120Z",
                                   "content": {"text": "hi"}}],
                       "prev_cursor": "m-0"}),
            )
        });
        let setup = setup(&fake.origin);
        let rt = runtime();
        let page = rt
            .block_on(setup.client.messages("room-1", Cursor::Before("m/1"), 32))
            .unwrap();
        assert_eq!(page.prev, "m-0");
        assert_eq!(
            page.items[0]["_created"][2],
            json!("2026-12-01T10:00:01.12Z")
        );
        rt.block_on(setup.client.messages("room-1", Cursor::Newest, 32))
            .unwrap();
        rt.block_on(setup.client.messages("room-1", Cursor::Around("m-1"), 5))
            .unwrap();
        rt.block_on(setup.client.messages("room-1", Cursor::After("m-1"), 500))
            .unwrap();
        assert_eq!(
            *seen_targets.lock().unwrap(),
            vec![
                "/backend-api/messaging/rooms/room-1/messages?limit=32&before=m%2F1",
                "/backend-api/messaging/rooms/room-1/messages?limit=32",
                "/backend-api/messaging/rooms/room-1/messages?limit=5&around=m-1",
                "/backend-api/messaging/rooms/room-1/messages?limit=100&after=m-1",
            ]
        );
        let long = "x".repeat(513);
        for cursor in [Cursor::Before(&long), Cursor::Before("")] {
            assert_eq!(
                failed(rt.block_on(setup.client.messages("room-1", cursor, 32))),
                Error::BadCursor
            );
        }
        assert_eq!(seen_targets.lock().unwrap().len(), 4);
        // A page that is not one is refused.
        let fake = Fake::queue(vec![Reply::json(
            200,
            json!({"items": [{"created_at": "nope"}]}),
        )]);
        let setup = self::setup(&fake.origin);
        assert_eq!(
            failed(rt.block_on(setup.client.messages("room-1", Cursor::Newest, 32))),
            Error::Unexpected
        );
    }

    #[test]
    fn send_posts_the_text_with_one_request_id_and_returns_the_message_id() {
        let fake = Fake::new(|seen| {
            let body: Value = serde_json::from_str(&seen.body).unwrap();
            Reply::json(
                200,
                json!({"id": "m-9", "request_id": body["request_id"], "account_user_id": "U"}),
            )
        });
        let setup = setup(&fake.origin);
        let rt = runtime();
        let sent = rt
            .block_on(setup.client.send("room-1", "Hello Dot"))
            .unwrap();
        assert_eq!(sent.id, "m-9");
        let seen = &fake.seen()[0];
        assert_eq!(
            (seen.method.as_str(), seen.target.as_str()),
            ("POST", "/backend-api/messaging/rooms/room-1/messages")
        );
        assert_eq!(seen.header("content-type"), Some("application/json"));
        let body: Value = serde_json::from_str(&seen.body).unwrap();
        assert_eq!(
            body,
            json!({"content": {"text": "Hello Dot"}, "request_id": sent.request_id,
                   "idempotency_token": sent.request_id})
        );
        let id = &sent.request_id;
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert!(id.chars().all(|c| c == '-' || c.is_ascii_hexdigit()));
        assert_ne!(request_id(), request_id());
        // An answer for another request is not a confirmation.
        let fake = Fake::queue(vec![Reply::json(
            200,
            json!({"id": "m-9", "request_id": "other"}),
        )]);
        let setup = self::setup(&fake.origin);
        assert_eq!(
            rt.block_on(setup.client.send("room-1", "hi")),
            Err(Error::Unconfirmed)
        );
        assert_eq!(Error::Unconfirmed.to_string(), UNCONFIRMED);
        // A refusal is a refusal, not "unconfirmed".
        let fake = Fake::queue(vec![Reply::json(400, json!({"detail": "Too long"}))]);
        let setup = self::setup(&fake.origin);
        assert_eq!(
            rt.block_on(setup.client.send("room-1", "hi")),
            Err(Error::Upstream {
                status: 400,
                detail: "Too long".into()
            })
        );
        let fake = Fake::queue(vec![]);
        let setup = self::setup(&fake.origin);
        for text in ["", "   ", &"x".repeat(10_001)] {
            assert_eq!(
                rt.block_on(setup.client.send("room-1", text)),
                Err(Error::BadText)
            );
        }
        assert!(fake.seen().is_empty());
    }

    #[test]
    fn the_socket_address_must_be_chatgpts() {
        let rt = runtime();
        for (answer, ok) in [
            (
                json!({"websocket_url": "wss://ws.chatgpt.com/v1?ticket=t"}),
                true,
            ),
            (
                json!({"websocket_url": "wss://ws.chatgpt.com.evil.example/"}),
                false,
            ),
            (json!({"websocket_url": "ws://ws.chatgpt.com/"}), false),
            (json!({"websocket_url": "wss://ws.chatgpt.com/"}), false),
            (json!({"websocket_url": "wss://ws.chatgpt.com/a b"}), false),
            (json!({}), false),
        ] {
            let fake = Fake::queue(vec![Reply::json(200, answer.clone())]);
            let setup = setup(&fake.origin);
            let result = rt.block_on(setup.client.ws_url());
            assert_eq!(result.is_ok(), ok, "{answer}");
            if !ok {
                assert_eq!(result.unwrap_err(), Error::Unexpected);
            }
        }
    }

    #[test]
    fn no_error_carries_a_token() {
        let rt = runtime();
        let mut seen = Vec::new();
        let access = token("A", "U", NOW + 36_000, "old");
        let echoes = [
            json!({"detail": format!("bad token {access}")}),
            json!({"detail": {"message": format!("Bearer {access}")}}),
            json!({"error": {"message": "eyJhbGciOi.leak"}}),
            json!({"detail": "plain reason"}),
        ];
        for echo in echoes {
            let fake = Fake::queue(vec![Reply::json(400, echo)]);
            let setup = setup(&fake.origin);
            assert_eq!(setup.access, access);
            seen.push(rt.block_on(setup.client.primary()).unwrap_err());
        }
        assert_eq!(
            seen[3].to_string(),
            "ChatGPT returned HTTP 400: plain reason"
        );
        assert_eq!(seen[0].to_string(), "ChatGPT returned HTTP 400");
        let setup = setup(&dead_origin());
        seen.push(rt.block_on(setup.client.primary()).unwrap_err());
        seen.push(rt.block_on(setup.client.send("room-1", "hi")).unwrap_err());
        assert_eq!(seen[4], Error::Transport);
        // A sign-in ChatGPT ended.
        let fake = Fake::new(|seen| match seen.path() {
            "/oauth/token" => Reply::json(
                401,
                json!({"error": "invalid_grant", "refresh": "refresh-old"}),
            ),
            _ => Reply::json(401, json!({})),
        });
        let setup = self::setup(&fake.origin);
        seen.push(rt.block_on(setup.client.primary()).unwrap_err());
        assert_eq!(seen.last(), Some(&Error::SignIn(AccountError::NeedsSignIn)));
        for error in &seen {
            for text in [error.to_string(), format!("{error:?}")] {
                for secret in [access.as_str(), "sig-", "refresh-", "eyJ"] {
                    assert!(!text.contains(secret), "{text}");
                }
            }
        }
    }
}
