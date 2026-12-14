//! What Wajo sends and how Clovy reads it: the chat row and event mappers, run frames,
//! the NDJSON line splitter, session checks and the texts the window shows. A port of
//! the pure parts of Agent Hub's Wajo Fo bridge; nothing here makes a call.

use serde_json::{json, Map, Value};

use crate::grok::transcript::{py_truthy, strip};

pub const LOGIN: &str = "https://login.wajo.ai";
pub const AGENT: &str = "https://agent.api.wajo.ai";
pub const USER: &str = "https://user.api.wajo.ai";

/// The most of one reply Clovy reads.
pub const MAX_RESPONSE: usize = 16 * 1024 * 1024;

pub const SIGN_IN_FIRST: &str = "Sign in to Fo in Settings.";
pub const EXPIRED: &str = "Your Fo sign-in expired. Sign in again in Settings.";
pub const DECLINED: &str = "Fo declined access to that request.";
pub const UNREACHABLE: &str = "Could not reach Fo. Check your connection.";
pub const LARGE_REPLY: &str = "Fo sent an unexpectedly large reply.";
pub const UNREADABLE: &str = "Fo sent a reply Clovy could not read.";
pub const NO_REFRESH: &str = "Could not refresh Fo sign-in. Check your connection.";
pub const LARGE_EXCHANGE: &str = "Fo returned an unexpectedly large response.";
pub const UNUSABLE_SESSION: &str = "Fo did not return a usable session. Try again.";
pub const BAD_CALLBACK: &str = "Fo did not return a usable sign-in. Try again.";
pub const START_AGAIN: &str = "Start Fo sign-in again from Clovy.";
pub const KEYCHAIN_SAVE: &str = "Could not save the Fo sign-in in Keychain.";
pub const KEYCHAIN_VERIFY: &str = "Could not verify the saved Fo sign-in in Keychain.";
pub const KEYCHAIN_LARGE: &str = "Fo sign-in payload is too large for Keychain.";
pub const FILE_SAVE: &str = "Could not save the Fo sign-in.";
pub const BAD_ROUTE: &str = "Choose iMessage or your Fo account.";
pub const NOT_LINKED: &str = "That Fo account is not linked.";
pub const NO_AGENT: &str = "Fo did not say which agent to talk to.";
pub const NO_NEW_CHAT: &str = "Fo did not start a new chat.";
pub const BUSY: &str = "Fo is still replying. Wait for it to finish, then send again.";
pub const CHAT_DECLINED: &str = "Fo declined access to that chat.";
pub const TOO_MANY: &str = "Fo is receiving too many messages. Try again in a moment.";
pub const NOT_ACCEPTED: &str = "Fo did not accept the message. Check the chat before retrying.";
pub const SEND_UNREACHABLE: &str = "Could not reach Fo. Check the chat before retrying.";
pub const CONNECTOR: &str =
    "The connector could not complete this request. Check the conversation before retrying a send.";

/// Messages Wajo writes into a chat as you, for Fo's own context. Fo's apps hide them.
pub const INJECTED: [&str; 12] = [
    "[Scheduled action firing now]",
    "[Recurring scheduled run]",
    "[CONNECTED: ",
    "[ESCALATION ",
    "The outbound phone call you placed",
    "[MESSAGE FROM ANOTHER FO]",
    "Directive from the user's private sidebar about this thread:",
    "Firsthand report from this agent's own linked call session:",
    "(system) I have provided the credential or OAuth grant for connector ",
    "(system) I have connected OAuth for connector ",
    "(system) I've saved my login for ",
    "(system) I've connected my payment card",
];
const ATTACHMENT_NOTE: &str = "[Attachments uploaded in this turn.";

/// A failure the window shows, with its HTTP status (Agent Hub's `FoError`, 409 by default).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoError {
    pub status: u16,
    pub text: String,
}

impl FoError {
    pub fn new(status: u16, text: impl Into<String>) -> Self {
        Self {
            status,
            text: text.into(),
        }
    }

    /// The default status, 409.
    pub fn conflict(text: impl Into<String>) -> Self {
        Self::new(409, text)
    }
}

/// `SESSION`: `[A-Za-z0-9_-]{1,200}`.
pub fn session_id(text: &str) -> bool {
    (1..=200).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `CHAT_ROUTE`: `fo-<session>`, giving the session.
pub fn chat_session(route: &str) -> Option<&str> {
    route.strip_prefix("fo-").filter(|bare| session_id(bare))
}

pub fn chat_id(session: &str) -> String {
    format!("fo-{session}")
}

/// One top-level Fo chat as Clovy lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chat {
    pub id: String,
    pub name: String,
    pub pinned: bool,
    pub kind: &'static str,
    pub at: String,
    /// Only on chats made here, as Agent Hub kept them.
    pub account_id: Option<String>,
}

impl Chat {
    pub fn to_json(&self) -> Value {
        let mut row = json!({"id": self.id, "name": self.name, "pinned": self.pinned,
                             "kind": self.kind, "at": self.at});
        if let Some(account) = &self.account_id {
            row["accountId"] = json!(account);
        }
        row
    }

    /// The row tagged with the account that lists it.
    pub fn tagged(&self, account: &str, name: &str) -> Value {
        let mut row = self.to_json();
        row["accountId"] = json!(account);
        if !name.is_empty() {
            row["accountName"] = json!(name);
        }
        row
    }
}

fn text_of(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or("")
}

/// `chat_row`: None for system chats, call parts and rows without a usable id.
pub fn chat_row(row: &Value, pinned: bool) -> Option<Chat> {
    let session = text_of(row.get("sessionId"));
    if !session_id(session) || py_truthy(row.get("system")) || py_truthy(row.get("parentSessionId"))
    {
        return None;
    }
    let name = strip(text_of(row.get("sessionName")));
    let name = if name.is_empty() {
        "Untitled chat"
    } else {
        name
    };
    let kind = match text_of(row.get("channel")) {
        "SESSION_CHANNEL_SMS" => "sms",
        "SESSION_CHANNEL_EMAIL" => "email",
        "SESSION_CHANNEL_VOICE" => "call",
        _ => "chat",
    };
    Some(Chat {
        id: chat_id(session),
        name: name.chars().take(120).collect(),
        pinned: pinned || py_truthy(row.get("pinned")),
        kind,
        at: text_of(row.get("lastActivityAt")).to_string(),
        account_id: None,
    })
}

/// One message as the window reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub text: String,
    pub id: Value,
    pub mine: bool,
    pub timestamp: Value,
}

impl Message {
    pub fn to_json(&self) -> Value {
        json!({"text": self.text, "id": self.id, "self": self.mine, "timestamp": self.timestamp})
    }
}

/// Removes a trailing `\s*[Attachments uploaded in this turn.…]\s*` note.
fn without_attachment_note(text: &str) -> String {
    let Some(at) = text.find(ATTACHMENT_NOTE) else {
        return text.to_string();
    };
    let tail = text.trim_end_matches(char::is_whitespace);
    if !tail.ends_with(']') || tail.len() - 1 < at + ATTACHMENT_NOTE.len() {
        return text.to_string();
    }
    text[..at].trim_end_matches(char::is_whitespace).to_string()
}

/// `history_messages`: user and Fo text from a chat's events, in order, without tool
/// chatter, errors or the messages Wajo writes as you.
pub fn history_messages(events: Option<&Value>) -> Vec<Message> {
    let mut rows = Vec::new();
    for event in events.and_then(Value::as_array).into_iter().flatten() {
        let author = text_of(event.get("author"));
        let id = event.get("id").cloned().unwrap_or(Value::Null);
        if !matches!(author, "user" | "assistant")
            || !py_truthy(Some(&id))
            || py_truthy(event.get("error"))
        {
            continue;
        }
        let mut text = text_of(event.get("text")).to_string();
        if author == "user" {
            let trimmed = strip(&text);
            if INJECTED.iter().any(|prefix| trimmed.starts_with(prefix)) {
                continue;
            }
            text = without_attachment_note(&text);
        }
        let names: Vec<&str> = event
            .get("fileRefs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|file| file.get("filename").and_then(Value::as_str))
            .filter(|name| !name.is_empty())
            .collect();
        if !names.is_empty() {
            let mut lines = Vec::new();
            if !strip(&text).is_empty() {
                lines.push(strip(&text).to_string());
            }
            lines.extend(names.iter().map(|name| format!("Attached: {name}")));
            text = lines.join("\n");
        }
        if strip(&text).is_empty() {
            continue;
        }
        rows.push(Message {
            text,
            id,
            mine: author == "user",
            timestamp: event.get("createdAt").cloned().unwrap_or(Value::Null),
        });
    }
    rows
}

/// `frame_of`: one NDJSON frame, unwrapped from `{"result": …}`; an empty frame for any
/// JSON that is not an object; None for a line that is not JSON.
pub fn frame_of(line: &[u8]) -> Option<Map<String, Value>> {
    let value: Value = serde_json::from_slice(line).ok()?;
    let value = match value {
        Value::Object(mut outer) => match outer.remove("result") {
            Some(Value::Object(inner)) => inner,
            Some(other) => {
                outer.insert("result".into(), other);
                outer
            }
            None => outer,
        },
        _ => Map::new(),
    };
    Some(value)
}

/// What a frame does to the reply so far.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Go,
    /// The run is over (or turned elsewhere): stop reading.
    Stop,
}

/// Stops before changing anything on an `error` or `steered` frame.
pub fn stops_first(frame: &Map<String, Value>) -> bool {
    frame.contains_key("error") || frame.contains_key("steered")
}

/// Applies one frame (that did not [`stops_first`]) to `reply`.
pub fn apply(frame: &Map<String, Value>, reply: &mut String) -> Step {
    let text = |key: &str| {
        frame
            .get(key)
            .and_then(Value::as_object)
            .and_then(|part| part.get("text"))
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    };
    if frame.contains_key("reset") {
        reply.clear();
    } else if let Some(delta) = text("textDelta") {
        reply.push_str(delta);
    } else if let Some(whole) = text("textFinal") {
        *reply = whole.to_string();
    }
    match frame.get("runDone") {
        None => Step::Go,
        Some(Value::Object(done)) => {
            let status = match done.get("status") {
                None | Some(Value::Null) | Some(Value::Bool(false)) => String::new(),
                Some(Value::String(text)) => text.clone(),
                Some(other) if !py_truthy(Some(other)) => String::new(),
                Some(other) => other.to_string(),
            };
            let status = status.to_lowercase();
            let status = status.strip_prefix("agent_run_status_").unwrap_or(&status);
            if status == "running" {
                Step::Go
            } else {
                Step::Stop
            }
        }
        Some(_) => Step::Stop,
    }
}

/// Splits a byte stream into lines, each trimmed; blank lines are dropped.
#[derive(Default)]
pub struct Lines {
    held: Vec<u8>,
}

impl Lines {
    /// The lines `chunk` completes. None once one line grows past [`MAX_RESPONSE`].
    pub fn push(&mut self, chunk: &[u8]) -> Option<Vec<Vec<u8>>> {
        self.held.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(end) = self.held.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.held.drain(..=end).collect();
            if let Some(line) = trimmed(&line) {
                out.push(line);
            }
        }
        (self.held.len() <= MAX_RESPONSE).then_some(out)
    }

    /// The last line, when the stream ends without a newline.
    pub fn finish(&mut self) -> Option<Vec<u8>> {
        trimmed(&std::mem::take(&mut self.held))
    }
}

fn trimmed(line: &[u8]) -> Option<Vec<u8>> {
    let start = line.iter().position(|b| !b.is_ascii_whitespace())?;
    let end = line.iter().rposition(|b| !b.is_ascii_whitespace())?;
    Some(line[start..=end].to_vec())
}

/// `expiry`: Unix seconds of an ISO 8601 time with a zone; None without one.
pub fn expiry(text: &str) -> Option<f64> {
    let text = text.replace('Z', "+00:00");
    let at = crate::dot::history::instant(&json!(text)).ok()??;
    Some(at.seconds as f64 + at.nanos as f64 / 1e9)
}

/// One Fo sign-in: the four fields Wajo returns and Clovy keeps.
#[derive(Clone, PartialEq, Eq)]
pub struct Session {
    pub wajo_token: String,
    pub refresh_token: String,
    pub user_id: String,
    pub expires_at: String,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl Session {
    /// A saved session: an object with the four fields as strings.
    pub fn from_value(value: &Value) -> Option<Self> {
        let field = |key: &str| value.get(key)?.as_str().map(String::from);
        Some(Self {
            wajo_token: field("wajo_token")?,
            refresh_token: field("refresh_token")?,
            user_id: field("user_id")?,
            expires_at: field("session_expires_at")?,
        })
    }

    /// Compact JSON in Agent Hub's field order, as it saved sessions.
    pub fn to_json_text(&self) -> String {
        let s = |text: &str| Value::String(text.into()).to_string();
        format!(
            "{{\"wajo_token\":{},\"refresh_token\":{},\"user_id\":{},\"session_expires_at\":{}}}",
            s(&self.wajo_token),
            s(&self.refresh_token),
            s(&self.user_id),
            s(&self.expires_at)
        )
    }

    pub fn expires(&self) -> Option<f64> {
        expiry(&self.expires_at)
    }

    /// Wajo's exchange reply as a session, or None when it is not a usable one: tokens and
    /// user id non-empty without whitespace, an expiry with a zone still ahead of `now`.
    pub fn validated(value: &Value, now: f64) -> Option<Self> {
        let session = Self::from_value(value.as_object().map(|_| value)?)?;
        let tight = |text: &str| !text.is_empty() && !text.chars().any(char::is_whitespace);
        let fine = tight(&session.wajo_token)
            && tight(&session.refresh_token)
            && tight(&session.user_id)
            && session.expires().is_some_and(|at| at > now);
        fine.then_some(session)
    }
}

/// `urlencode` of one value (`quote_plus`).
pub fn form_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Unix milliseconds as RFC 3339 UTC with milliseconds.
pub fn iso_ms(ms: i64) -> String {
    let whole = crate::dot::chatgpt::rfc3339(ms.div_euclid(1000));
    format!(
        "{}.{:03}Z",
        whole.trim_end_matches('Z'),
        ms.rem_euclid(1000)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(rows: &[Message]) -> Vec<(String, bool, String)> {
        rows.iter()
            .map(|row| {
                (
                    row.id.as_str().unwrap_or("").to_string(),
                    row.mine,
                    row.text.clone(),
                )
            })
            .collect()
    }

    #[test]
    fn history_keeps_conversation_text_only() {
        let events = json!([
            {"id": "1", "author": "user", "text": "Book a table", "createdAt": "a"},
            {"id": "2", "author": "assistant", "text": "Done, 8pm.", "createdAt": "b"},
            {"id": "3", "author": "user", "text": "[Scheduled action firing now] remind"},
            {"id": "4", "author": "tool", "text": "internal"},
            {"id": "5", "author": "assistant", "text": "oops", "error": "failed"},
            {"id": "6", "author": "user", "text": "Here [Attachments uploaded in this turn. a.pdf]",
             "fileRefs": [{"filename": "a.pdf"}]},
            {"author": "user", "text": "no id"},
            {"id": "7", "author": "assistant", "text": "   "},
        ]);
        let rows = history_messages(Some(&events));
        assert_eq!(
            ids(&rows),
            vec![
                ("1".into(), true, "Book a table".into()),
                ("2".into(), false, "Done, 8pm.".into()),
                ("6".into(), true, "Here\nAttached: a.pdf".into()),
            ]
        );
        assert_eq!(rows[0].timestamp, json!("a"));
        assert_eq!(
            rows[0].to_json(),
            json!({"text": "Book a table", "id": "1", "self": true, "timestamp": "a"})
        );
        let none = history_messages(Some(&json!([{"id": "8", "author": "user", "text": "x"}])));
        assert_eq!(none[0].timestamp, Value::Null);
    }

    #[test]
    fn every_injected_message_is_hidden_and_only_a_trailing_attachment_note_goes() {
        for prefix in INJECTED {
            let events = json!([{"id": "1", "author": "user", "text": format!("  {prefix}rest")}]);
            assert!(history_messages(Some(&events)).is_empty(), "{prefix}");
        }
        // Fo saying it is not hidden.
        let events = json!([{"id": "1", "author": "assistant", "text": "[CONNECTED: x"}]);
        assert_eq!(history_messages(Some(&events)).len(), 1);
        assert_eq!(
            without_attachment_note("Hi [Attachments uploaded in this turn. a] \n"),
            "Hi"
        );
        assert_eq!(
            without_attachment_note("Hi [Attachments uploaded in this turn. a] then more"),
            "Hi [Attachments uploaded in this turn. a] then more"
        );
        assert_eq!(
            without_attachment_note("[Attachments uploaded in this turn.]"),
            ""
        );
        // Only the note: nothing left, and no file names, so the message is dropped.
        let events = json!([{"id": "1", "author": "user",
                             "text": "[Attachments uploaded in this turn. x]"}]);
        assert!(history_messages(Some(&events)).is_empty());
    }

    #[test]
    fn rows_skip_system_chats_and_call_parts_and_say_how_they_reached_fo() {
        let row = |value: Value| chat_row(&value, false);
        assert_eq!(row(json!({"sessionId": "sys", "system": true})), None);
        assert_eq!(
            row(json!({"sessionId": "kid", "parentSessionId": "r-1"})),
            None
        );
        assert_eq!(row(json!({"sessionId": "bad id"})), None);
        assert_eq!(row(json!({"sessionId": 5})), None);
        let found = row(
            json!({"sessionId": "a", "sessionName": "  ", "channel": "SESSION_CHANNEL_SMS",
                               "lastActivityAt": "2026-12-06T10:00:00Z", "pinned": true}),
        )
        .unwrap();
        assert_eq!(
            found.to_json(),
            json!({"id": "fo-a", "name": "Untitled chat", "pinned": true, "kind": "sms",
                   "at": "2026-12-06T10:00:00Z"})
        );
        for (channel, kind) in [
            ("SESSION_CHANNEL_EMAIL", "email"),
            ("SESSION_CHANNEL_VOICE", "call"),
            ("SESSION_CHANNEL_UNSPECIFIED", "chat"),
            ("SESSION_CHANNEL_FAX", "chat"),
        ] {
            assert_eq!(
                row(json!({"sessionId": "a", "channel": channel}))
                    .unwrap()
                    .kind,
                kind
            );
        }
        let long = row(json!({"sessionId": "a", "sessionName": "é".repeat(300)})).unwrap();
        assert_eq!(long.name.chars().count(), 120);
        assert!(chat_row(&json!({"sessionId": "a"}), true).unwrap().pinned);
        assert_eq!(chat_session("fo-Ab_c-1"), Some("Ab_c-1"));
        assert_eq!(chat_session("fo-"), None);
        assert_eq!(chat_session(&format!("fo-{}", "a".repeat(201))), None);
        assert_eq!(chat_session("fo"), None);
    }

    #[test]
    fn frames_may_be_wrapped_in_result() {
        assert_eq!(
            Value::Object(frame_of(br#"{"result": {"textDelta": {"text": "Hi"}}}"#).unwrap()),
            json!({"textDelta": {"text": "Hi"}})
        );
        assert_eq!(
            Value::Object(frame_of(br#"{"runDone": {}}"#).unwrap()),
            json!({"runDone": {}})
        );
        assert_eq!(frame_of(b"[1]").unwrap(), Map::new());
        assert_eq!(frame_of(b"not json"), None);
    }

    #[test]
    fn run_frames_build_the_reply_and_say_when_to_stop() {
        let frame = |text: &str| frame_of(text.as_bytes()).unwrap();
        let mut reply = String::new();
        assert_eq!(apply(&frame(r#"{"started": {}}"#), &mut reply), Step::Go);
        apply(&frame(r#"{"textDelta": {"text": "On "}}"#), &mut reply);
        apply(&frame(r#"{"textDelta": {"text": ""}}"#), &mut reply);
        apply(&frame(r#"{"textDelta": {"text": "it."}}"#), &mut reply);
        assert_eq!(reply, "On it.");
        apply(&frame(r#"{"reset": {}}"#), &mut reply);
        assert_eq!(reply, "");
        apply(&frame(r#"{"textFinal": {"text": "Done."}}"#), &mut reply);
        assert_eq!(reply, "Done.");
        let running = frame(r#"{"runDone": {"status": "AGENT_RUN_STATUS_RUNNING"}}"#);
        assert_eq!(apply(&running, &mut reply), Step::Go);
        for done in [
            r#"{"runDone": {"status": "AGENT_RUN_STATUS_COMPLETED"}}"#,
            r#"{"runDone": {}}"#,
            r#"{"runDone": true}"#,
        ] {
            assert_eq!(apply(&frame(done), &mut reply), Step::Stop, "{done}");
        }
        assert!(stops_first(&frame(r#"{"error": null}"#)));
        assert!(stops_first(&frame(r#"{"steered": {}}"#)));
    }

    #[test]
    fn lines_are_split_across_chunks() {
        let mut lines = Lines::default();
        assert_eq!(lines.push(b"{\"a\":").unwrap(), Vec::<Vec<u8>>::new());
        assert_eq!(
            lines.push(b"1}\r\n\n  \n{\"b\"").unwrap(),
            vec![b"{\"a\":1}".to_vec()]
        );
        assert_eq!(lines.finish(), Some(b"{\"b\"".to_vec()));
        assert_eq!(lines.finish(), None);
    }

    #[test]
    fn sessions_need_four_tight_fields_and_a_zoned_future_expiry() {
        let now = 1_800_000_000.0;
        let good = json!({"wajo_token": "a", "refresh_token": "r", "user_id": "u",
                          "session_expires_at": "2099-01-01T00:00:00Z", "extra": 1});
        let session = Session::validated(&good, now).unwrap();
        assert_eq!(
            session.to_json_text(),
            r#"{"wajo_token":"a","refresh_token":"r","user_id":"u","session_expires_at":"2099-01-01T00:00:00Z"}"#
        );
        assert!(!format!("{session:?}").contains("\"a\""));
        for (key, value) in [
            ("wajo_token", json!("")),
            ("refresh_token", json!("a b")),
            ("user_id", json!(5)),
            ("session_expires_at", json!("2099-01-01T00:00:00")),
            ("session_expires_at", json!("2020-01-01T00:00:00Z")),
            ("session_expires_at", json!("soon")),
        ] {
            let mut bad = good.clone();
            bad[key] = value;
            assert_eq!(Session::validated(&bad, now), None, "{key}");
        }
        assert_eq!(Session::validated(&json!([1]), now), None);
        assert_eq!(expiry("2027-01-15T08:00:10Z"), Some(1_800_000_010.0));
        assert_eq!(expiry("2027-01-15T09:00:10+01:00"), Some(1_800_000_010.0));
        assert_eq!(expiry("2027-01-15T08:00:10"), None);
    }

    #[test]
    fn small_helpers_match_python() {
        assert_eq!(form_encode("a b/+="), "a+b%2F%2B%3D");
        assert_eq!(iso_ms(1_800_000_000_123), "2027-01-15T08:00:00.123Z");
    }
}
