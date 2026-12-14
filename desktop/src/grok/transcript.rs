//! Grok transcript rows, as the window shows them.
//!
//! Three stages, each a port: the wire row parser from grokbot-core 0.5.1
//! (`transcript.js`, `agent-ref.js`, `agent-status.js`, `agents.js`,
//! `transcript-stream.js`; MIT, Copyright (c) 2026 Nuncio), then `cached_entry`
//! (`agent-hub/grok_nuncio.py`), which keeps only what is shown and stored, then
//! `grok_messages` (`agent-hub/inbox_server.py`), which builds the window's `Message`s.
//! The avatar is `agent-hub/grok_avatar.mjs`. Golden fixtures from the Python and JS
//! originals pin the output.

use std::collections::{HashMap, HashSet};

use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use base64::engine::DecodePaddingMode;
use base64::Engine;
use serde_json::{json, Map, Value};

// Python and JavaScript value rules.

/// Python's `str.strip()` whitespace.
pub(crate) fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// Python's `text.strip()`.
pub(crate) fn strip(text: &str) -> &str {
    text.trim_matches(py_space)
}

/// The length of `json.dumps(value, ensure_ascii=False).encode()`: Python's separators
/// are `", "` and `": "`.
pub(crate) fn py_dumps_len(value: &Value) -> usize {
    match value {
        Value::Array(items) => {
            2 + items.iter().map(py_dumps_len).sum::<usize>() + 2 * items.len().saturating_sub(1)
        }
        Value::Object(map) => {
            2 + map
                .iter()
                .map(|(key, value)| {
                    Value::String(key.clone()).to_string().len() + 2 + py_dumps_len(value)
                })
                .sum::<usize>()
                + 2 * map.len().saturating_sub(1)
        }
        other => other.to_string().len(),
    }
}

/// `value.strip()[:limit] if isinstance(value, str) else ''`.
pub fn clean_text(value: Option<&Value>, limit: usize) -> String {
    match value {
        Some(Value::String(text)) => text.trim_matches(py_space).chars().take(limit).collect(),
        _ => String::new(),
    }
}

/// Python's `bool(value)`.
pub fn py_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// JavaScript's `Boolean(value)`: objects and arrays are always true.
pub(crate) fn js_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn obj(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

fn text<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key).and_then(Value::as_str)
}

/// A string that is a non-empty string, as Python's `isinstance(v, str) and v`.
fn non_empty<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    text(map, key).filter(|t| !t.is_empty())
}

/// Python's `int(value)` for a seq: an int, a float (cut), or a decimal string.
pub fn py_int(value: &Value) -> Option<i128> {
    match value {
        Value::Bool(b) => Some(i128::from(*b)),
        Value::Number(n) => n
            .as_i64()
            .map(i128::from)
            .or_else(|| n.as_u64().map(i128::from))
            .or_else(|| {
                n.as_f64()
                    .filter(|f| f.is_finite())
                    .map(|f| f.trunc() as i128)
            }),
        Value::String(s) => {
            let s = s.trim_matches(py_space);
            let (negative, digits) = match s.as_bytes().first() {
                Some(b'-') => (true, &s[1..]),
                Some(b'+') => (false, &s[1..]),
                _ => (false, s),
            };
            let valid = !digits.is_empty()
                && !digits.starts_with('_')
                && !digits.ends_with('_')
                && !digits.contains("__")
                && digits.bytes().all(|b| b.is_ascii_digit() || b == b'_');
            if !valid {
                return None;
            }
            let number: i128 = digits.replace('_', "").parse().ok()?;
            Some(if negative { -number } else { number })
        }
        _ => None,
    }
}

/// An ASCII digit string, as Python's `s.isascii() and s.isdigit()`.
pub fn digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// Two int64 digit strings compared as numbers.
pub fn compare_seq(a: &str, b: &str) -> std::cmp::Ordering {
    let a = a.trim_start_matches('0');
    let b = b.trim_start_matches('0');
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

// The wire row parser (grokbot-core `transcript.js`).

/// grokbot-core's card types: `send-message` types that wait on the owner.
pub const CARD_TYPES: [&str; 15] = [
    "widget",
    "secret-request",
    "auto-review-approval",
    "local-tool-permission",
    "connector",
    "scm-connect",
    "connector-grant",
    "user-form",
    "credential-request",
    "virtual-card-approval",
    "cookie-origin-approval",
    "meeting-join-consent",
    "mobile-tool-permission",
    "appearance-picker",
    "email-offer",
];

/// A protocol break the SDK throws for: a seq or generation that is not an int64.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadRow;

/// `parseInt64`: missing is "0"; a digit string or a safe non-negative integer.
pub fn parse_int64(value: Option<&Value>) -> Result<String, BadRow> {
    match value {
        None | Some(Value::Null) => Ok("0".into()),
        Some(Value::String(s)) if s.is_empty() => Ok("0".into()),
        Some(Value::String(s)) if digits(s) => {
            let trimmed = s.trim_start_matches('0');
            Ok(if trimmed.is_empty() { "0" } else { trimmed }.to_string())
        }
        Some(Value::Number(n)) => match (n.as_u64(), n.as_f64()) {
            (Some(n), _) if n < (1 << 53) => Ok(n.to_string()),
            (None, Some(f)) if f.fract() == 0.0 && (0.0..9_007_199_254_740_992.0).contains(&f) => {
                Ok((f as u64).to_string())
            }
            _ => Err(BadRow),
        },
        _ => Err(BadRow),
    }
}

/// Node's lenient `Buffer.from(text, "base64")`: other characters are skipped.
pub(crate) fn loose_base64(text: &str) -> Vec<u8> {
    const LOOSE: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    let mut kept: String = text
        .chars()
        .take_while(|c| *c != '=')
        .filter_map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '+' | '/' => Some(c),
            '-' => Some('+'),
            '_' => Some('/'),
            _ => None,
        })
        .collect();
    if kept.len() % 4 == 1 {
        kept.pop();
    }
    LOOSE.decode(kept).unwrap_or_default()
}

/// `readNumber`: a number, or a digit string as a number.
fn read_number(body: &Map<String, Value>, key: &str) -> Option<Value> {
    match body.get(key)? {
        Value::Number(n) => Some(Value::Number(n.clone())),
        Value::String(s) if digits(s) => s
            .parse::<u64>()
            .ok()
            .map(Value::from)
            .or_else(|| s.parse::<f64>().ok().map(Value::from)),
        _ => None,
    }
}

/// `parseAgentRef`: `{id, name}` (id may be missing) or a bare name.
fn agent_ref_of(value: Option<&Value>) -> Option<Value> {
    match value? {
        Value::String(name) if !name.is_empty() => Some(json!({ "name": name })),
        Value::Object(map) => {
            let id = non_empty(map, "id");
            let name = non_empty(map, "name").or(id)?;
            let mut out = Map::new();
            if let Some(id) = id {
                out.insert("id".into(), json!(id));
            }
            out.insert("name".into(), json!(name));
            Some(Value::Object(out))
        }
        _ => None,
    }
}

fn stamp(body: &Map<String, Value>, out: &mut Map<String, Value>) {
    if let Some(request) = text(body, "requestId") {
        out.insert("requestId".into(), json!(request));
    }
    if let Some(time) = read_number(body, "timestampMs") {
        out.insert("timestampMs".into(), time);
    }
    if body.get("isStreaming") == Some(&Value::Bool(true)) {
        out.insert("isStreaming".into(), json!(true));
    }
}

fn parse_reply(message: &Map<String, Value>) -> Option<Value> {
    let kind = text(message, "type")?;
    let field = |key: &str| text(message, key).unwrap_or("").to_string();
    match kind {
        // Reply cards (buttons under a text reply) are not shown, so they are not parsed.
        "text" => Some(json!({"type": kind, "content": field("content")})),
        "attachment" => {
            Some(json!({"type": kind, "url": field("url"), "fileName": field("file_name")}))
        }
        "visualization" => Some(
            json!({"type": kind, "title": field("title"), "documentSha256": field("documentSha256")}),
        ),
        _ => None,
    }
}

fn closed_by_body(card: &str, body: &Map<String, Value>) -> bool {
    match card {
        "widget" => {
            js_truthy(body.get("respondedValue"))
                || js_truthy(body.get("widgetDismissed"))
                || js_truthy(body.get("widgetSkipped"))
        }
        "secret-request" => js_truthy(body.get("secretProvided")),
        "user-form" => {
            !matches!(body.get("formResolution"), None | Some(Value::Null))
                || body.get("widgetDismissed") == Some(&Value::Bool(true))
        }
        "credential-request" => matches!(
            text(body, "credentialResolution"),
            Some("approved" | "denied" | "failed")
        ),
        "appearance-picker" => js_truthy(body.get("respondedValue")),
        "email-offer" => {
            js_truthy(body.get("respondedValue"))
                || obj(body.get("message"))
                    .and_then(|m| m.get("replaced"))
                    .is_some_and(|r| r == &Value::Bool(true))
        }
        _ => false,
    }
}

fn open_card(card: &str, message: &Map<String, Value>, body: &Map<String, Value>) -> bool {
    if closed_by_body(card, body) {
        return false;
    }
    let status = text(message, "status").or_else(|| {
        message
            .values()
            .filter_map(Value::as_object)
            .find_map(|holder| text(holder, "status"))
    });
    status.is_none_or(|status| status == "pending")
}

fn parse_body(body: &Map<String, Value>, base: Map<String, Value>) -> Value {
    let unknown = |base: Map<String, Value>| {
        let mut out = base;
        out.insert("kind".into(), json!("unknown"));
        out.insert("raw".into(), Value::Object(body.clone()));
        Value::Object(out)
    };
    match text(body, "kind") {
        Some("message") => {
            let mut out = base.clone();
            stamp(body, &mut out);
            let content = json!(text(body, "content").unwrap_or(""));
            match text(body, "role") {
                Some("user") => {
                    out.insert("kind".into(), json!("user-message"));
                    out.insert("content".into(), content);
                    if let Some(nonce) = text(body, "clientNonce") {
                        out.insert("clientNonce".into(), json!(nonce));
                    }
                    if let Some(from) = agent_ref_of(body.get("fromAgent")) {
                        out.insert("fromAgent".into(), from);
                    }
                }
                Some("assistant") => {
                    out.insert("kind".into(), json!("assistant-message"));
                    out.insert("content".into(), content);
                    if let Some(to) = agent_ref_of(body.get("toAgent")) {
                        out.insert("toAgent".into(), to);
                    }
                    if let Some(kind) = obj(body.get("toAgent")).and_then(|to| text(to, "kind")) {
                        out.insert("toAgentKind".into(), json!(kind));
                    }
                }
                _ => return unknown(base),
            }
            Value::Object(out)
        }
        Some("send-message") => {
            let Some(message) = obj(body.get("message")) else {
                return unknown(base);
            };
            let mut out = base.clone();
            stamp(body, &mut out);
            if let Some(reply) = parse_reply(message) {
                out.insert("kind".into(), json!("reply"));
                out.insert("reply".into(), reply);
                if let Some(author) = agent_ref_of(body.get("author")) {
                    out.insert("author".into(), author);
                }
                return Value::Object(out);
            }
            let Some(card) = text(message, "type").filter(|t| CARD_TYPES.contains(t)) else {
                return unknown(base);
            };
            out.insert("kind".into(), json!("card"));
            out.insert("cardType".into(), json!(card));
            out.insert("message".into(), Value::Object(message.clone()));
            out.insert("open".into(), json!(open_card(card, message, body)));
            Value::Object(out)
        }
        _ => unknown(base),
    }
}

/// `parseTranscriptEntry`: one wire row. Unknown kinds become `unknown`; a bad seq fails.
pub fn parse_entry(raw: &Value) -> Result<Value, BadRow> {
    let row = raw.as_object().ok_or(BadRow)?;
    let seq = parse_int64(row.get("seq"))?;
    let updated = parse_int64(row.get("updatedSeq").or(row.get("seq")))?;
    let mut base = Map::new();
    base.insert("seq".into(), json!(seq));
    base.insert("updatedSeq".into(), json!(updated));
    base.insert("entryId".into(), json!(text(row, "entryId").unwrap_or("")));
    base.insert(
        "entryKind".into(),
        json!(text(row, "entryKind").unwrap_or("")),
    );
    let body = text(row, "body");
    if let (None, Some(hash)) = (body, text(row, "blobHash")) {
        base.insert("kind".into(), json!("blob"));
        base.insert("blobHash".into(), json!(hash));
        return Ok(Value::Object(base));
    }
    let decoded = body
        .and_then(|b64| serde_json::from_slice::<Value>(&loose_base64(b64)).ok())
        .filter(Value::is_object);
    match decoded {
        Some(Value::Object(body)) => Ok(parse_body(&body, base)),
        _ => {
            base.insert("kind".into(), json!("unknown"));
            base.insert("raw".into(), raw.clone());
            Ok(Value::Object(base))
        }
    }
}

/// `parseTranscriptEntries`: every row, sorted by seq. A list that is not a list is empty.
pub fn parse_entries(rows: Option<&Value>) -> Result<Vec<Value>, BadRow> {
    let mut parsed = rows
        .and_then(Value::as_array)
        .map(|rows| rows.iter().map(parse_entry).collect::<Result<Vec<_>, _>>())
        .transpose()?
        .unwrap_or_default();
    parsed.sort_by(|a, b| compare_seq(seq_of(a), seq_of(b)));
    Ok(parsed)
}

pub fn seq_of(entry: &Value) -> &str {
    entry.get("seq").and_then(Value::as_str).unwrap_or("0")
}

pub fn updated_seq_of(entry: &Value) -> &str {
    entry
        .get("updatedSeq")
        .and_then(Value::as_str)
        .unwrap_or_else(|| seq_of(entry))
}

/// `transcriptCursor`: resumes after every row of the page, never behind `floor`.
pub fn cursor(agent: &str, generation: &str, entries: &[Value], floor: &str) -> Value {
    let mut top = floor.to_string();
    for entry in entries {
        let seq = updated_seq_of(entry);
        if compare_seq(seq, &top).is_gt() {
            top = seq.to_string();
        }
    }
    json!({"agentId": agent, "generation": generation, "afterUpdatedSeq": top, "sessionId": ""})
}

// Bots and their live state.

/// One bot (or room) of `ListGrokBotAgents`.
#[derive(Debug, Clone, PartialEq)]
pub struct Agent {
    pub agent_id: String,
    pub name: String,
    pub is_bot: bool,
    /// The row as sent, for its avatar.
    pub raw: Map<String, Value>,
}

fn uuid_like(text: &str) -> bool {
    let parts: Vec<&str> = text.split('-').collect();
    parts.len() == 5
        && parts
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(part, size)| part.len() == size && part.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// A `ListGrokBotAgents` reply. A row is a bot when its kind is the wire's
/// `GROK_BOT_AGENT_KIND_AGENT` or the CLI's parsed `agent` (Clovy's extra-account probe
/// once compared the raw row with `agent` and so found no bots). Odd rows are dropped
/// instead of failing the roster. None when the reply has no list.
pub fn parse_agents(raw: &Value) -> Option<Vec<Agent>> {
    let rows = match raw.as_object()?.get("agents") {
        None => return Some(Vec::new()),
        Some(Value::Array(rows)) => rows,
        Some(_) => return None,
    };
    Some(
        rows.iter()
            .filter_map(Value::as_object)
            .filter_map(|row| {
                let is_bot = match text(row, "kind")? {
                    "GROK_BOT_AGENT_KIND_AGENT" | "agent" => true,
                    "GROK_BOT_AGENT_KIND_ROOM" | "room" => false,
                    _ => return None,
                };
                let agent_id = text(row, "agentId").filter(|id| uuid_like(id))?;
                Some(Agent {
                    agent_id: agent_id.to_ascii_lowercase(),
                    name: text(row, "name").unwrap_or("").to_string(),
                    is_bot,
                    raw: row.clone(),
                })
            })
            .collect(),
    )
}

/// `parseLiveStatus` reduced to what the window shows: waiting, working or idle.
pub fn activity(live: Option<&Value>, running: bool) -> &'static str {
    let empty = Map::new();
    let live = obj(live).unwrap_or(&empty);
    let awaiting = match live.get("awaiting") {
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Object(_)) => true,
        _ => false,
    };
    let hand_off = non_empty(live, "boxHandoffRequestId").is_some();
    let yes = |key: &str| live.get(key) == Some(&Value::Bool(true));
    if awaiting || hand_off {
        "waiting"
    } else if running
        || yes("isRunning")
        || yes("isComposingMessage")
        || yes("isRetrying")
        || yes("hasRunningSubagents")
    {
        "working"
    } else {
        "idle"
    }
}

/// A `ListGrokBotAgentStatuses` reply, as each bot's activity.
pub fn statuses(raw: &Value) -> Vec<(String, &'static str)> {
    raw.get("statuses")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter_map(|status| {
            let agent = non_empty(status, "agentId")?;
            let running = status.get("isRunning") == Some(&Value::Bool(true));
            Some((agent.to_string(), activity(status.get("live"), running)))
        })
        .collect()
}

/// One `WatchGrokBotTranscripts` event (`parseStreamFrame`).
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Connected,
    Rows {
        agent: String,
        entries: Vec<Value>,
    },
    AgentState {
        agent: String,
        activity: &'static str,
    },
    CursorTooOld {
        agent: String,
    },
    Cleared {
        agent: String,
        generation: String,
    },
    Other,
}

/// The events of one stream frame: a single-key object.
pub fn frame_events(frame: &Value) -> Result<Vec<Event>, BadRow> {
    let Some((kind, payload)) = frame
        .as_object()
        .and_then(|o| o.iter().next())
        .and_then(|(k, v)| Some((k.as_str(), v.as_object()?)))
    else {
        return Ok(vec![Event::Other]);
    };
    let agent = || text(payload, "agentId").unwrap_or("").to_string();
    Ok(match kind {
        "connected" => vec![Event::Connected],
        "rows" => vec![Event::Rows {
            agent: agent(),
            entries: parse_entries(payload.get("entries"))?,
        }],
        "agentState" => {
            let live = match payload.get("live") {
                Some(Value::Array(items)) => items.clone(),
                None => Vec::new(),
                Some(item) => vec![item.clone()],
            };
            live.iter()
                .filter_map(Value::as_object)
                .filter_map(|item| {
                    let agent = non_empty(item, "agentId")?.to_string();
                    let live = Value::Object(item.clone());
                    Some(Event::AgentState {
                        agent,
                        activity: activity(Some(&live), false),
                    })
                })
                .collect()
        }
        "cursorTooOld" => vec![Event::CursorTooOld { agent: agent() }],
        "cleared" => vec![Event::Cleared {
            agent: agent(),
            generation: parse_int64(payload.get("newGeneration"))?,
        }],
        _ => vec![Event::Other],
    })
}

// The avatar (`grok_avatar.mjs`).

pub const SHAPES: [&str; 8] = [
    "blob", "pebble", "squircle", "tablet", "wedge", "hex", "cloud", "teardrop",
];
pub const COLORS: [(&str, &str); 10] = [
    ("brown", "#936439"),
    ("red", "#ff263c"),
    ("orange", "#ff6700"),
    ("yellow", "#ff9800"),
    ("green", "#00c972"),
    ("cyan", "#00bca6"),
    ("blue", "#1084fe"),
    ("violet", "#9159fe"),
    ("magenta", "#ff309b"),
    ("gray", "#777777"),
];

fn imul(a: u32, b: u32) -> u32 {
    a.wrapping_mul(b)
}

/// The Grok sidebar's shape and color for a bot: the set ones, else its defaults.
pub fn avatar(agent: &str, shape: Option<&str>, color: Option<&str>) -> Value {
    let mut hash: u32 = 2_166_136_261;
    for unit in agent.encode_utf16() {
        hash = imul(hash ^ u32::from(unit), 16_777_619);
    }
    let mixed = imul(hash ^ (hash >> 16), 73_244_475);
    let shape_seed = imul(mixed ^ (mixed >> 13), 3_266_489_909);
    let shape = shape
        .filter(|s| SHAPES.contains(s))
        .unwrap_or(SHAPES[((shape_seed ^ (shape_seed >> 16)) % 8) as usize]);
    let seed = hash.wrapping_add(1_831_565_813);
    let step = imul(seed ^ (seed >> 15), 1 | seed);
    let color_seed = step.wrapping_add(imul(step ^ (step >> 7), 61 | step)) ^ step;
    let fraction = f64::from(color_seed ^ (color_seed >> 14)) / 4_294_967_296.0;
    let default = COLORS[(fraction * COLORS.len() as f64).floor() as usize].1;
    let color = match color {
        Some("black") => "#000",
        Some(name) => COLORS
            .iter()
            .find(|(key, _)| *key == name)
            .map_or(default, |(_, hex)| hex),
        None => default,
    };
    json!({"shape": shape, "color": color})
}

/// The avatar of a `ListGrokBotAgents` row.
pub fn row_avatar(row: &Map<String, Value>) -> Option<Value> {
    Some(avatar(
        text(row, "agentId")?,
        text(row, "avatarShape"),
        text(row, "avatarColor"),
    ))
}

// `cached_entry` (`grok_nuncio.py`).

fn bot_file(value: Option<&Value>) -> String {
    let path = match value {
        Some(Value::String(path)) => path.strip_prefix("file://").unwrap_or(path),
        _ => return String::new(),
    };
    let Some(rest) = path.strip_prefix("/home/box/agent-data/agents/") else {
        return String::new();
    };
    let parts: Vec<&str> = rest.split('/').collect();
    let ok = parts.len() == 3
        && !parts[0].is_empty()
        && matches!(parts[1], "assets" | "attachments")
        && !matches!(parts[2], "" | "." | "..");
    if ok {
        path.to_string()
    } else {
        String::new()
    }
}

fn agent_ref(value: Option<&Value>) -> Option<Value> {
    let map = obj(value)?;
    let id = clean_text(map.get("id"), 100);
    let name = clean_text(map.get("name"), 100);
    (!id.is_empty() && !name.is_empty()).then(|| json!({"id": id, "name": name}))
}

fn cached_raw(raw: Option<&Value>) -> Option<Value> {
    let raw = obj(raw)?;
    let kind = raw.get("kind");
    let kind_is = |name: &str| kind.and_then(Value::as_str) == Some(name);
    if kind_is("voice-call") {
        if let Some(call) = obj(raw.get("call")) {
            let duration = match call.get("durationMs") {
                Some(Value::Number(n)) if n.as_f64().is_some_and(|f| f >= 0.0) => {
                    Value::Number(n.clone())
                }
                _ => json!(0),
            };
            let empty = Map::new();
            let conversation = obj(raw.get("conversation")).unwrap_or(&empty);
            let turns: Vec<Value> = conversation
                .get("turns")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_object)
                .filter_map(|turn| {
                    let speaker =
                        text(turn, "speaker").filter(|s| matches!(*s, "user" | "assistant"))?;
                    let said = clean_text(turn.get("text"), 2000);
                    (!said.is_empty()).then(|| json!({"speaker": speaker, "text": said}))
                })
                .take(80)
                .collect();
            return Some(json!({"kind": "voice-call", "call": {
                "durationMs": duration, "ending": clean_text(call.get("ending"), 40)},
                "conversation": {"turns": turns}}));
        }
    }
    if kind_is("event") {
        if let Some(event) = obj(raw.get("event")) {
            let name = clean_text(event.get("automationName"), 200);
            if text(event, "type") == Some("automation-changed") && !name.is_empty() {
                return Some(
                    json!({"kind": "event", "event": {"type": "automation-changed",
                    "action": clean_text(event.get("action"), 40), "automationName": name}}),
                );
            }
        }
    }
    let notice = clean_text(raw.get("text"), 2000);
    if kind_is("notice") && !notice.is_empty() {
        return Some(json!({"kind": "notice", "text": notice}));
    }
    let name = clean_text(raw.get("file_name"), 255);
    if kind_is("user-attachment") && !name.is_empty() {
        let mut out = Map::new();
        out.insert("kind".into(), json!("user-attachment"));
        out.insert("file_name".into(), json!(name));
        if !clean_text(raw.get("clientNonce"), 200).is_empty() {
            out.insert("clientNonce".into(), raw["clientNonce"].clone());
        }
        let path = bot_file(raw.get("file_path"));
        if !path.is_empty() {
            out.insert("file_path".into(), json!(path));
        }
        return Some(Value::Object(out));
    }
    None
}

fn owner_card(card: &str, message: &Map<String, Value>) -> String {
    match card {
        "connector" => {
            let name = clean_text(message.get("connector"), 80);
            format!("Connect {}", if name.is_empty() { "an app" } else { &name })
        }
        "scm-connect" => "Connect a code host".into(),
        "secret-request" => "Add a secret".into(),
        "user-form" => "Fill in a secure form".into(),
        "credential-request" => "Use a saved login".into(),
        "virtual-card-approval" => "Approve a virtual card purchase".into(),
        "cookie-origin-approval" => "Let it use your browser's logins".into(),
        "meeting-join-consent" => "Check in before it joins a meeting".into(),
        "connector-grant" => "Allow a connector for this turn".into(),
        "appearance-picker" => "Pick a look for it".into(),
        "email-offer" => "Take an email address of its own".into(),
        _ => "It needs you in its app".into(),
    }
}

/// Python's `value.get(key) or []` iterated as a list of dicts.
fn dicts<'a>(map: &'a Map<String, Value>, key: &str) -> Vec<&'a Map<String, Value>> {
    map.get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .collect()
}

fn widget_question(widget: &Map<String, Value>) -> Map<String, Value> {
    let options: Vec<Value> = dicts(widget, "options")
        .into_iter()
        .filter_map(|option| {
            let label = clean_text(option.get("label"), 200);
            let value = clean_text(option.get("value"), 1000);
            let value = if value.is_empty() {
                label.clone()
            } else {
                value
            };
            (!label.is_empty()).then(|| json!({"label": label, "value": value}))
        })
        .take(12)
        .collect();
    let prompt = clean_text(widget.get("prompt"), 1000);
    let mut out = Map::new();
    out.insert(
        "prompt".into(),
        json!(if prompt.is_empty() {
            "Question".into()
        } else {
            prompt
        }),
    );
    out.insert("options".into(), Value::Array(options));
    out.insert(
        "multiSelect".into(),
        json!(widget.get("multiSelect") == Some(&Value::Bool(true))),
    );
    out.insert(
        "allowCustom".into(),
        json!(widget.get("allowCustom") == Some(&Value::Bool(true))),
    );
    out
}

fn cached_ask(card: Option<&str>, message: Option<&Value>) -> Value {
    let empty = Map::new();
    let message = obj(message).unwrap_or(&empty);
    let card = card.unwrap_or("");
    if let (true, Some(widget)) = (card == "widget", obj(message.get("widget"))) {
        if py_truthy(widget.get("ruleChange")) {
            return json!({"type": "owner", "text": "It proposes a change to your approval rules"});
        }
        let mut ask = Map::new();
        ask.insert("type".into(), json!("question"));
        ask.extend(widget_question(widget));
        let steps: Vec<Value> = dicts(widget, "steps")
            .into_iter()
            .map(|step| Value::Object(widget_question(step)))
            .take(8)
            .collect();
        if !steps.is_empty() {
            ask.insert("steps".into(), Value::Array(steps));
        }
        return Value::Object(ask);
    }
    if let (true, Some(approval)) = (card == "auto-review-approval", obj(message.get("approval"))) {
        let copy = obj(approval.get("summaryCopy"));
        if copy.and_then(|c| text(c, "kind")) == Some("phone_call") {
            return json!({"type": "owner", "text": "Place a phone call"});
        }
        if text(approval, "surface") == Some("bot_share") {
            return json!({"type": "owner", "text": "Share this bot as a template"});
        }
        let title = ["cardDescription", "summary", "reason"]
            .iter()
            .map(|key| clean_text(approval.get(*key), 300))
            .find(|title| !title.is_empty())
            .unwrap_or_else(|| "Approval needed".into());
        return json!({"type": "approval", "title": title,
                      "target": clean_text(approval.get("cardTarget"), 300)});
    }
    if let (true, Some(ask)) = (card == "local-tool-permission", obj(message.get("ask"))) {
        let title = clean_text(ask.get("action"), 300);
        return json!({"type": "approval",
                      "title": if title.is_empty() { "Mac permission".into() } else { title },
                      "target": clean_text(ask.get("target"), 300)});
    }
    json!({"type": "owner", "text": owner_card(card, message)})
}

fn cached_card(card: Option<&str>, message: Option<&Value>) -> Option<Value> {
    let empty = Map::new();
    let message = obj(message).unwrap_or(&empty);
    let card = card?;
    if let (true, Some(widget)) = (card == "widget", obj(message.get("widget"))) {
        let prompt = clean_text(widget.get("prompt"), 1000);
        if !prompt.is_empty() {
            let options: Vec<Value> = dicts(widget, "options")
                .into_iter()
                .map(|option| clean_text(option.get("label"), 200))
                .filter(|label| !label.is_empty())
                .take(12)
                .map(|label| json!({ "label": label }))
                .collect();
            return Some(json!({"type": card, "widget": {"prompt": prompt, "options": options}}));
        }
    }
    if let (true, Some(approval)) = (card == "auto-review-approval", obj(message.get("approval"))) {
        let title = Some(clean_text(approval.get("cardDescription"), 300))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| clean_text(approval.get("summary"), 300));
        if !title.is_empty() {
            return Some(json!({"type": card, "approval": {"cardDescription": title,
                "cardTarget": clean_text(approval.get("cardTarget"), 300),
                "status": clean_text(approval.get("status"), 40)}}));
        }
    }
    None
}

fn non_blank(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|text| !text.trim_matches(py_space).is_empty())
}

/// `cached_entry`: a row reduced to what Clovy shows. Applying it twice changes nothing.
/// None for a row that is not shown (and is never stored).
pub fn cached_entry(entry: &Value, attachment_name: Option<&str>) -> Option<Value> {
    let entry = entry.as_object()?;
    let kind = entry.get("kind")?;
    let mut row = Map::new();
    for key in ["seq", "entryId", "kind", "timestampMs"] {
        if let Some(value) = entry.get(key) {
            row.insert(key.into(), value.clone());
        }
    }
    let attachment_name = attachment_name
        .filter(|name| !name.is_empty())
        .map(|name| json!(name))
        .or_else(|| {
            entry
                .get("attachmentName")
                .filter(|name| py_truthy(Some(name)))
                .cloned()
        });
    let kind = kind.as_str().unwrap_or("");
    if matches!(kind, "user-message" | "assistant-message") && non_blank(entry.get("content")) {
        row.insert("content".into(), entry["content"].clone());
        for key in ["fromAgent", "toAgent"] {
            if let Some(agent) = agent_ref(entry.get(key)) {
                row.insert(key.into(), agent);
            }
        }
        if py_truthy(entry.get("clientNonce")) {
            row.insert("clientNonce".into(), entry["clientNonce"].clone());
        }
        if let Some(name) = attachment_name {
            row.insert("attachmentName".into(), name);
        }
        return Some(Value::Object(row));
    }
    let empty = Map::new();
    let reply = obj(entry.get("reply")).unwrap_or(&empty);
    if kind == "reply" && non_blank(reply.get("content")) {
        row.insert("reply".into(), json!({"content": reply["content"]}));
        return Some(Value::Object(row));
    }
    let file_name = clean_text(reply.get("fileName"), 255);
    if kind == "reply" && text(reply, "type") == Some("attachment") && !file_name.is_empty() {
        let mut kept = Map::new();
        kept.insert("type".into(), json!("attachment"));
        kept.insert("fileName".into(), json!(file_name));
        let source = reply
            .get("path")
            .filter(|p| py_truthy(Some(p)))
            .or(reply.get("url"));
        let path = bot_file(source);
        if !path.is_empty() {
            kept.insert("path".into(), json!(path));
        }
        row.insert("reply".into(), Value::Object(kept));
        return Some(Value::Object(row));
    }
    if kind == "card" && py_truthy(entry.get("open")) {
        let ask = match entry.get("ask") {
            Some(Value::Object(ask)) if ask.get("type").is_some_and(Value::is_string) => {
                Value::Object(ask.clone())
            }
            _ => cached_ask(
                entry.get("cardType").and_then(Value::as_str),
                entry.get("message"),
            ),
        };
        row.insert("open".into(), json!(true));
        row.insert(
            "cardType".into(),
            json!(clean_text(entry.get("cardType"), 60)),
        );
        row.insert("ask".into(), ask);
        return Some(Value::Object(row));
    }
    if kind == "card" {
        if let Some(card) = cached_card(
            entry.get("cardType").and_then(Value::as_str),
            entry.get("message"),
        ) {
            row.insert("cardType".into(), card["type"].clone());
            row.insert("message".into(), card);
            return Some(Value::Object(row));
        }
        return None;
    }
    if kind == "unknown" {
        let raw = cached_raw(entry.get("raw"))?;
        row.insert("raw".into(), raw);
        return Some(Value::Object(row));
    }
    None
}

// `grok_messages` (`inbox_server.py`).

/// How long a positional card stays open: until the bot posts another row.
const POSITIONAL: [&str; 2] = ["connector", "scm-connect"];
const BOT_ROWS: [&str; 3] = ["reply", "card", "assistant-message"];

fn automation_action(action: Option<&Value>) -> &'static str {
    match action.and_then(Value::as_str) {
        Some("created") => "Created",
        Some("updated") => "Updated",
        Some("deleted") => "Deleted",
        Some("disabled") => "Paused",
        Some("enabled") => "Resumed",
        _ => "Changed",
    }
}

/// Python's `x or y` over a dict's values: the first truthy one, else the last.
fn first_truthy(values: &[Option<&Value>]) -> Value {
    values
        .iter()
        .find(|v| py_truthy(**v))
        .or(values.last())
        .and_then(|v| v.cloned())
        .unwrap_or(Value::Null)
}

fn or_empty(value: Option<&Value>) -> Map<String, Value> {
    value
        .filter(|v| py_truthy(Some(v)))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// `grok_event`: the text and event of a row that is not a chat message.
fn grok_event(row: &Map<String, Value>) -> Option<(Value, Value)> {
    let kind = text(row, "kind").unwrap_or("");
    if kind == "card" && py_truthy(row.get("open")) {
        let ask = row.get("ask").and_then(Value::as_object)?;
        let ask_type = ask.get("type").and_then(Value::as_str)?;
        let said = first_truthy(&[ask.get("prompt"), ask.get("title"), ask.get("text")]);
        let mut event = ask.clone();
        event.insert("type".into(), json!("ask"));
        event.insert("ask".into(), json!(ask_type));
        return Some((said, Value::Object(event)));
    }
    let raw = or_empty(row.get("raw"));
    let message = or_empty(row.get("message"));
    let reply = or_empty(row.get("reply"));
    if text(&reply, "type") == Some("attachment") {
        if let Some(name) = text(&reply, "fileName") {
            return Some((json!(name), json!({"type": "file", "name": name})));
        }
    }
    if kind == "card" {
        if let Some(widget) = obj(message.get("widget")) {
            if let Some(prompt) = non_empty(widget, "prompt") {
                let options: Vec<&str> = dicts(widget, "options")
                    .into_iter()
                    .filter_map(|option| text(option, "label"))
                    .collect();
                return Some((
                    json!(prompt),
                    json!({"type": "choice", "prompt": prompt, "options": options}),
                ));
            }
        }
        if let Some(approval) = obj(message.get("approval")) {
            if let Some(title) = non_empty(approval, "cardDescription") {
                return Some((
                    json!(title),
                    json!({"type": "approval", "title": title,
                           "target": approval.get("cardTarget").cloned().unwrap_or(json!("")),
                           "status": approval.get("status").cloned().unwrap_or(json!(""))}),
                ));
            }
        }
    }
    let raw_kind = text(&raw, "kind");
    if raw_kind == Some("voice-call") {
        if let Some(call) = obj(raw.get("call")) {
            let empty = Map::new();
            let conversation = obj(raw.get("conversation")).unwrap_or(&empty);
            let turns = conversation
                .get("turns")
                .filter(|t| py_truthy(Some(t)))
                .cloned()
                .unwrap_or(json!([]));
            return Some((
                json!("Voice call"),
                json!({"type": "call",
                       "durationMs": call.get("durationMs").cloned().unwrap_or(json!(0)),
                       "ending": call.get("ending").cloned().unwrap_or(json!("")),
                       "turns": turns}),
            ));
        }
    }
    if raw_kind == Some("event") {
        if let Some(event) = obj(raw.get("event")) {
            if let Some(name) = non_empty(event, "automationName") {
                let action = automation_action(event.get("action"));
                return Some((
                    json!(format!("{action} automation {name}")),
                    json!({"type": "automation", "action": action, "name": name}),
                ));
            }
        }
    }
    if raw_kind == Some("notice") {
        if let Some(said) = text(&raw, "text") {
            return Some((json!(said), json!({"type": "notice"})));
        }
    }
    None
}

/// `datetime.fromtimestamp(ms / 1000, timezone.utc).isoformat()`.
pub fn iso_time(ms: &Value) -> Option<String> {
    let micros: i128 = match ms {
        Value::Number(n) => match n.as_i64() {
            Some(ms) => i128::from(ms) * 1000,
            None => (n.as_f64()? * 1000.0).round() as i128,
        },
        _ => return None,
    };
    let seconds = micros.div_euclid(1_000_000);
    let fraction = micros.rem_euclid(1_000_000);
    let days = seconds.div_euclid(86_400) as i64;
    let rest = seconds.rem_euclid(86_400) as i64;
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    if !(1..=9999).contains(&year) {
        return None;
    }
    let clock = format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    );
    Some(if fraction == 0 {
        format!("{clock}+00:00")
    } else {
        format!("{clock}.{fraction:06}+00:00")
    })
}

const MIDDLE_DOT: &str = " \u{b7} ";

fn run_end(text: &str, from: usize, stop: impl Fn(char) -> bool) -> usize {
    text[from..]
        .char_indices()
        .find(|(_, c)| stop(*c))
        .map_or(text.len(), |(at, _)| from + at)
}

/// Candidate ends of a 1+ run starting at `from`, longest first.
fn ends(text: &str, from: usize, max: usize) -> Vec<usize> {
    let mut out: Vec<usize> = text[from..max]
        .char_indices()
        .skip(1)
        .map(|(at, _)| from + at)
        .collect();
    if max > from {
        out.push(max);
    }
    out.reverse();
    out
}

fn job(text: &str, at: usize) -> Option<usize> {
    let rest = text[at..].strip_prefix(" \u{b7} Job: ")?;
    let start = text.len() - rest.len();
    let hex = rest.get(..8)?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let tail = &rest[8..];
    let tail = tail.strip_prefix(']')?;
    tail.starts_with([' ', '\t']).then_some(start + 8 + 2)
}

fn after_runtime(text: &str, at: usize) -> Option<usize> {
    let from = at + text[at..].strip_prefix("Runtime: ").map(|_| 9)?;
    let stop = |c: char| matches!(c, '\u{b7}' | ']' | '\r' | '\n');
    let max = run_end(text, from, stop);
    for end in ends(text, from, max) {
        if let Some(rest) = text[end..].strip_prefix(" \u{b7} Session: ") {
            let word = text.len() - rest.len();
            let word_max = run_end(text, word, |c| {
                !(c.is_alphanumeric() || c == '_' || c == '-')
            });
            for word_end in ends(text, word, word_max) {
                if !text[word_end..].starts_with(':') {
                    continue;
                }
                let value = word_end + 1;
                let value_max = run_end(text, value, stop);
                for value_end in ends(text, value, value_max) {
                    if let Some(done) = job(text, value_end) {
                        return Some(done);
                    }
                }
            }
        }
        if let Some(done) = job(text, end) {
            return Some(done);
        }
    }
    None
}

/// The length of a leading grokbot message tag (`NUNCIO_HEADER`), if `text` has one.
pub fn header_len(text: &str) -> Option<usize> {
    if !text.starts_with('[') {
        return None;
    }
    if let Some(rest) = text[1..].strip_prefix("Project: ") {
        let from = text.len() - rest.len();
        let max = run_end(text, from, |c| matches!(c, ']' | '\r' | '\n'));
        let mut lazy = ends(text, from, max);
        lazy.reverse();
        for end in lazy {
            if text[end..].starts_with(MIDDLE_DOT) {
                if let Some(done) = after_runtime(text, end + MIDDLE_DOT.len()) {
                    return Some(done);
                }
            }
        }
    }
    after_runtime(text, 1)
}

/// The key a value has in Python's dicts and sets of nonces.
fn key_of(value: Option<&Value>) -> String {
    value.map_or_else(|| "None".into(), Value::to_string)
}

/// `grok_messages`: transcript rows (stored or as parsed) as the window's messages.
/// `route` turns a bot's agentId into its route.
pub fn grok_messages(entries: &[Value], route: Option<&dyn Fn(&str) -> String>) -> Vec<Value> {
    let rows: Vec<Map<String, Value>> = entries
        .iter()
        .filter_map(|entry| cached_entry(entry, None))
        .filter_map(|row| row.as_object().cloned())
        .collect();
    let entry_id = |row: &Map<String, Value>| row.get("entryId").cloned().unwrap_or(Value::Null);
    let mut files: HashMap<String, Vec<Value>> = HashMap::new();
    let mut file_ids: HashMap<String, Vec<Value>> = HashMap::new();
    let batch = |row: &Map<String, Value>, raw: &Map<String, Value>| {
        raw.get("clientNonce")
            .filter(|n| py_truthy(Some(n)))
            .map_or_else(|| key_of(Some(&entry_id(row))), |n| key_of(Some(n)))
    };
    for row in &rows {
        let raw = or_empty(row.get("raw"));
        if text(&raw, "kind") == Some("user-attachment") {
            let key = batch(row, &raw);
            files
                .entry(key.clone())
                .or_default()
                .push(raw.get("file_name").cloned().unwrap_or(Value::Null));
            file_ids.entry(key).or_default().push(entry_id(row));
        }
    }
    let kind_of = |row: &Map<String, Value>| text(row, "kind").unwrap_or("").to_string();
    let passed: HashSet<String> = rows
        .iter()
        .enumerate()
        .filter(|(index, row)| {
            kind_of(row) == "card"
                && py_truthy(row.get("open"))
                && text(row, "cardType").is_some_and(|c| POSITIONAL.contains(&c))
                && rows[index + 1..]
                    .iter()
                    .any(|later| BOT_ROWS.contains(&kind_of(later).as_str()))
        })
        .map(|(_, row)| key_of(Some(&entry_id(row))))
        .collect();
    let claimed: HashSet<String> = rows
        .iter()
        .filter(|row| kind_of(row) == "user-message")
        .map(|row| key_of(row.get("clientNonce")))
        .collect();
    let mut output = Vec::new();
    for row in &rows {
        let kind = kind_of(row);
        let timestamp = row
            .get("timestampMs")
            .filter(|t| !t.is_null())
            .and_then(iso_time)
            .map_or(Value::Null, Value::String);
        let raw = or_empty(row.get("raw"));
        let id = entry_id(row);
        if text(&raw, "kind") == Some("user-attachment") {
            let key = batch(row, &raw);
            let first = file_ids.get(&key).and_then(|ids| ids.first());
            if claimed.contains(&key) || first != Some(&id) {
                continue;
            }
            let names = files[&key].clone();
            output.push(json!({"text": names[0], "id": id, "self": true,
                "timestamp": timestamp, "seq": row.get("seq").cloned().unwrap_or(Value::Null),
                "attachment": true, "attachmentName": names[0], "attachmentNames": names,
                "attachmentIds": file_ids[&key]}));
            continue;
        }
        if passed.contains(&key_of(Some(&id))) {
            continue;
        }
        let outgoing = kind == "user-message" && !py_truthy(row.get("fromAgent"));
        let mut said = if matches!(kind.as_str(), "user-message" | "assistant-message") {
            row.get("content").cloned()
        } else {
            or_empty(row.get("reply")).get("content").cloned()
        };
        let mut event = None;
        if !py_truthy(said.as_ref()) {
            if let Some((found, described)) = grok_event(row) {
                said = Some(found);
                event = Some(described);
            }
        }
        let Some(said) = said
            .as_ref()
            .and_then(Value::as_str)
            .filter(|s| !s.trim_matches(py_space).is_empty())
        else {
            continue;
        };
        let mut item = Map::new();
        item.insert("text".into(), json!(said));
        item.insert("id".into(), id.clone());
        item.insert("self".into(), json!(outgoing));
        item.insert("timestamp".into(), timestamp);
        if let Some(seq) = row.get("seq").filter(|s| !s.is_null()) {
            item.insert("seq".into(), seq.clone());
        }
        if let Some(event) = event {
            item.insert("event".into(), event);
        }
        for (key, field) in [("fromAgent", "from"), ("toAgent", "to")] {
            if let Some(agent) = row.get(key).filter(|a| py_truthy(Some(a))) {
                let agent_id = agent.get("id").and_then(Value::as_str).unwrap_or("");
                let shown = route.map_or_else(|| json!(agent_id), |route| json!(route(agent_id)));
                item.insert(
                    field.into(),
                    json!({"id": shown, "name": agent.get("name").cloned().unwrap_or(Value::Null)}),
                );
            }
        }
        if outgoing {
            if let Some(cut) = header_len(said) {
                let display = &said[cut..];
                if !display.is_empty() {
                    item.insert("displayText".into(), json!(display));
                }
            }
            let nonce = row.get("clientNonce");
            if py_truthy(nonce) {
                item.insert("clientNonce".into(), nonce.cloned().unwrap_or(Value::Null));
            }
            let key = key_of(nonce);
            let batch_names = files.get(&key).cloned().unwrap_or_default();
            let names = if !batch_names.is_empty() {
                batch_names
            } else if let Some(name) = row.get("attachmentName").filter(|n| py_truthy(Some(n))) {
                vec![name.clone()]
            } else {
                Vec::new()
            };
            if !names.is_empty() {
                item.insert("attachment".into(), json!(true));
                item.insert("attachmentName".into(), names[0].clone());
                let ids = file_ids.get(&key).cloned().unwrap_or_default();
                let count = names.len();
                item.insert("attachmentNames".into(), Value::Array(names));
                if ids.len() == count {
                    item.insert("attachmentIds".into(), Value::Array(ids));
                }
            }
        }
        output.push(Value::Object(item));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(agent: &str) -> String {
        if agent == "main" {
            "grok".into()
        } else {
            format!("grok-{agent}")
        }
    }

    #[test]
    fn the_mapper_matches_the_python_original_on_every_fixture() {
        let golden: Value = serde_json::from_str(include_str!("fixtures/messages.json")).unwrap();
        for (name, case) in golden.as_object().unwrap() {
            let input = case["input"].as_array().unwrap();
            let cached: Vec<Value> = input.iter().filter_map(|e| cached_entry(e, None)).collect();
            assert_eq!(
                Value::Array(cached.clone()),
                case["cached"],
                "cached rows of {name}"
            );
            let again: Vec<Value> = cached
                .iter()
                .filter_map(|e| cached_entry(e, None))
                .collect();
            assert_eq!(again, cached, "cached_entry is idempotent on {name}");
            let messages = grok_messages(input, Some(&route));
            assert_eq!(
                Value::Array(messages),
                case["messages"],
                "messages of {name}"
            );
            let from_cache = grok_messages(&cached, Some(&route));
            assert_eq!(
                Value::Array(from_cache),
                case["messages"],
                "messages from cache of {name}"
            );
        }
    }

    #[test]
    fn stored_rows_keep_no_private_data() {
        let golden: Value = serde_json::from_str(include_str!("fixtures/messages.json")).unwrap();
        let cached = golden["private"]["cached"].to_string();
        for secret in ["PRIVATE", "secret value", "/private"] {
            assert!(!cached.contains(secret), "{secret}");
        }
    }

    #[test]
    fn the_wire_parser_matches_grokbot_core() {
        let golden: Value = serde_json::from_str(include_str!("fixtures/entries.json")).unwrap();
        let parsed = parse_entries(Some(&golden["rows"])).unwrap();
        assert_eq!(Value::Array(parsed), golden["parsed"]);
    }

    #[test]
    fn a_bad_seq_fails_the_page_as_the_sdk_does() {
        assert_eq!(parse_entries(Some(&json!([{"seq": "-1"}]))), Err(BadRow));
        assert_eq!(parse_entries(Some(&json!([{"seq": 1.5}]))), Err(BadRow));
        assert_eq!(parse_entries(Some(&json!([7]))), Err(BadRow));
        assert_eq!(parse_entries(Some(&json!({"no": "list"}))), Ok(vec![]));
        assert_eq!(compare_seq("10", "9"), std::cmp::Ordering::Greater);
        assert_eq!(
            compare_seq("18446744073709551616", "9"),
            std::cmp::Ordering::Greater
        );
    }

    #[test]
    fn only_leading_nuncio_headers_are_cut_from_outgoing_text() {
        let caption = "[First draft] Here is the follow-up.\n\nSecond line.";
        for header in [
            "[Runtime: Codex \u{b7} Session: codex:session-1 \u{b7} Job: abc12345] ",
            "[Project: Agent Hub \u{b7} Runtime: Codex \u{b7} Job: abc12345] ",
        ] {
            let raw = format!("{header}{caption}");
            let both = grok_messages(
                &[
                    json!({"kind": "user-message", "entryId": "sent", "clientNonce": "nonce", "content": raw}),
                    json!({"kind": "assistant-message", "entryId": "reply", "content": raw}),
                ],
                None,
            );
            assert_eq!(both[0]["text"], json!(raw));
            assert_eq!(both[0]["displayText"], json!(caption));
            assert_eq!(both[0]["clientNonce"], json!("nonce"));
            assert!(both[1].get("displayText").is_none());
        }
        let ordinary = "[Runtime: 15 minutes] How long is left?";
        let plain = grok_messages(
            &[json!({"kind": "user-message", "entryId": "plain", "content": ordinary})],
            None,
        );
        assert_eq!(plain[0]["text"], json!(ordinary));
        assert!(plain[0].get("displayText").is_none());
        assert_eq!(header_len("[Runtime: A \u{b7} Job: abcdefgh] x"), None);
        assert_eq!(header_len("[Runtime: A \u{b7} Job: abcdef12]x"), None);
        assert_eq!(header_len("[Runtime: A \u{b7} Job: abcdef12]\tx"), Some(30));
    }

    #[test]
    fn timestamps_read_as_python_writes_them() {
        assert_eq!(
            iso_time(&json!(1796355782760_i64)).as_deref(),
            Some("2026-12-04T03:43:02.760000+00:00")
        );
        assert_eq!(
            iso_time(&json!(1796355782000_i64)).as_deref(),
            Some("2026-12-04T03:43:02+00:00")
        );
        assert_eq!(
            iso_time(&json!(0)).as_deref(),
            Some("1970-01-01T00:00:00+00:00")
        );
        assert_eq!(
            iso_time(&json!(951782400000_i64)).as_deref(),
            Some("2000-02-29T00:00:00+00:00")
        );
        assert_eq!(iso_time(&json!("15")), None);
    }

    #[test]
    fn avatars_match_the_sidebar_defaults() {
        let golden = [
            ("", "hex", "#1084fe"),
            ("a", "wedge", "#1084fe"),
            ("11111111-1111-1111-1111-111111111111", "blob", "#ff6700"),
            ("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", "cloud", "#ff9800"),
            ("0f8c3d52-7a1e-4b9a-9c2d-3e4f5a6b7c8d", "tablet", "#1084fe"),
            ("research", "wedge", "#00c972"),
            ("main", "squircle", "#ff9800"),
            ("\u{e9}\u{6f22}\u{5b57}\u{1f642}", "pebble", "#1084fe"),
            ("ffffffff-ffff-ffff-ffff-ffffffffffff", "hex", "#ff9800"),
            ("12345678-90ab-cdef-1234-567890abcdef", "tablet", "#ff6700"),
        ];
        for (id, shape, color) in golden {
            assert_eq!(
                avatar(id, None, None),
                json!({"shape": shape, "color": color}),
                "{id}"
            );
        }
        assert_eq!(
            avatar("main", Some("hex"), Some("black")),
            json!({"shape": "hex", "color": "#000"})
        );
        assert_eq!(
            avatar("main", Some("star"), Some("violet")),
            json!({"shape": "squircle", "color": "#9159fe"})
        );
    }

    #[test]
    fn the_roster_takes_both_kind_spellings_and_drops_rooms_and_odd_rows() {
        let raw = json!({"agents": [
            {"kind": "GROK_BOT_AGENT_KIND_AGENT", "agentId": "AAAAAAAA-aaaa-aaaa-aaaa-aaaaaaaaaaaa", "name": "Wire"},
            {"kind": "agent", "agentId": "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", "name": "Parsed"},
            {"kind": "GROK_BOT_AGENT_KIND_ROOM", "agentId": "cccccccc-cccc-cccc-cccc-cccccccccccc", "name": "Room"},
            {"kind": "GROK_BOT_AGENT_KIND_UNKNOWN", "agentId": "dddddddd-dddd-dddd-dddd-dddddddddddd"},
            {"kind": "agent", "agentId": "not-a-uuid"},
            "junk"
        ]});
        let agents = parse_agents(&raw).unwrap();
        let bots: Vec<(&str, &str)> = agents
            .iter()
            .filter(|a| a.is_bot)
            .map(|a| (a.agent_id.as_str(), a.name.as_str()))
            .collect();
        assert_eq!(
            bots,
            [
                ("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", "Wire"),
                ("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", "Parsed")
            ]
        );
        assert_eq!(agents.len(), 3);
        assert_eq!(parse_agents(&json!({})), Some(vec![]));
        assert_eq!(parse_agents(&json!({"agents": 3})), None);
        assert_eq!(parse_agents(&json!([])), None);
    }

    #[test]
    fn activity_is_waiting_working_or_idle() {
        let raw = json!({"statuses": [
            {"agentId": "a", "live": {"awaiting": {"reason": "x"}, "isRunning": true}},
            {"agentId": "b", "live": {"isComposingMessage": true}},
            {"agentId": "c", "isRunning": true},
            {"agentId": "d", "live": {"awaiting": ""}},
            {"agentId": "e", "live": {"boxHandoffRequestId": "r"}},
            {"live": {}}
        ]});
        assert_eq!(
            statuses(&raw),
            [
                ("a".into(), "waiting"),
                ("b".into(), "working"),
                ("c".into(), "working"),
                ("d".into(), "idle"),
                ("e".into(), "waiting")
            ]
        );
    }

    #[test]
    fn stream_frames_become_events() {
        let body = base64::engine::general_purpose::STANDARD
            .encode(r#"{"kind":"message","role":"assistant","content":"hi"}"#);
        let rows = json!({"rows": {"agentId": "a", "replay": true, "entries": [{"seq": "2", "entryId": "x", "body": body}]}});
        let Event::Rows { agent, entries } = &frame_events(&rows).unwrap()[0] else {
            panic!()
        };
        assert_eq!(agent, "a");
        assert_eq!(entries[0]["content"], json!("hi"));
        assert_eq!(
            frame_events(&json!({"agentState": {"snapshot": true, "live": {"agentId": "a", "isRunning": true}}})).unwrap(),
            [Event::AgentState { agent: "a".into(), activity: "working" }]
        );
        assert_eq!(
            frame_events(&json!({"cleared": {"agentId": "a", "newGeneration": "7"}})).unwrap(),
            [Event::Cleared {
                agent: "a".into(),
                generation: "7".into()
            }]
        );
        assert_eq!(
            frame_events(&json!({"cursorTooOld": {"agentId": "a"}})).unwrap(),
            [Event::CursorTooOld { agent: "a".into() }]
        );
        assert_eq!(
            frame_events(&json!({"connected": {"streamId": "s"}})).unwrap(),
            [Event::Connected]
        );
        assert_eq!(
            frame_events(&json!({"heartbeat": {}})).unwrap(),
            [Event::Other]
        );
        assert_eq!(frame_events(&json!("x")).unwrap(), [Event::Other]);
    }

    #[test]
    fn the_cursor_resumes_after_the_newest_update() {
        let entries = [
            json!({"seq": "3", "updatedSeq": "12"}),
            json!({"seq": "11"}),
        ];
        assert_eq!(
            cursor("a", "4", &entries, "5"),
            json!({"agentId": "a", "generation": "4", "afterUpdatedSeq": "12", "sessionId": ""})
        );
        assert_eq!(cursor("a", "4", &[], "5")["afterUpdatedSeq"], json!("5"));
    }

    #[test]
    fn python_int_reads_seqs_as_python_does() {
        assert_eq!(py_int(&json!("12")), Some(12));
        assert_eq!(py_int(&json!(" 1_000 ")), Some(1000));
        assert_eq!(py_int(&json!("-3")), Some(-3));
        assert_eq!(py_int(&json!(3.9)), Some(3));
        assert_eq!(py_int(&json!("1__0")), None);
        assert_eq!(py_int(&json!("x")), None);
        assert_eq!(py_int(&json!(null)), None);
    }
}
