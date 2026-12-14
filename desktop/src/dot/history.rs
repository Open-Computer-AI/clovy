//! Turns ChatGPT `messaging/rooms/<room>/messages` rows into the window's Message JSON.
//!
//! A port of the history half of the removed `agent-hub/dot_chatgpt.py`; the Python was the reference for
//! every rule here. Rows stay `serde_json::Value`, and a row read through [`read_page`] carries
//! `_created` as `[seconds, nanoseconds, text]` (or null), as the Python attaches its tuple.
//!
//! Python's `dict.get` returns None for a missing key and for a JSON null alike, so [`get`]
//! hides nulls; `in` tests on a dict are `contains_key`.

use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::sync::OnceLock;

pub const PAGE: usize = 32;

/// What Go's strings.Fields splits on (unicode.IsSpace). Python's str.split also splits on
/// \x1c to \x1f, which Go keeps, so a name with them is refused as Go refuses it.
pub const GO_WS: &str = "\t\n\x0b\x0c\r \u{85}\u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}";

type Obj = Map<String, Value>;

#[derive(Debug, Clone, PartialEq)]
pub struct Failure(pub String);

fn failure(text: &str) -> Failure {
    Failure(text.to_string())
}

/// `text.strip(GO_WS)`.
pub fn strip(text: &str) -> &str {
    text.trim_matches(|c| GO_WS.contains(c))
}

/// Python truthiness of a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_none_or(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn empty() -> &'static Obj {
    static EMPTY: OnceLock<Obj> = OnceLock::new();
    EMPTY.get_or_init(Map::new)
}

/// `obj.get(key)`: None when missing or null.
fn get<'a>(obj: &'a Obj, key: &str) -> Option<&'a Value> {
    obj.get(key).filter(|v| !v.is_null())
}

fn obj(value: Option<&Value>) -> Option<&Obj> {
    value.and_then(Value::as_object)
}

fn text_of(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or("")
}

fn row_obj(row: &Value) -> &Obj {
    row.as_object().unwrap_or_else(|| empty())
}

fn content_of(row: &Obj) -> &Obj {
    obj(get(row, "content")).unwrap_or_else(|| empty())
}

// Timestamps.

/// A ChatGPT timestamp as seconds, nanoseconds and the text as Go writes it.
#[derive(Debug, Clone, PartialEq)]
pub struct Instant {
    pub seconds: i64,
    pub nanos: i64,
    pub text: String,
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        _ => 28,
    }
}

fn digits(bytes: &[u8]) -> bool {
    bytes.iter().all(u8::is_ascii_digit)
}

/// `instant`: None for null and for Go's zero time; a Failure for anything else malformed.
pub fn instant(value: &Value) -> Result<Option<Instant>, Failure> {
    let invalid = || failure("invalid ChatGPT timestamp");
    if value.is_null() {
        return Ok(None);
    }
    let text = value.as_str().ok_or_else(invalid)?;
    if !text.is_ascii() {
        return Err(invalid());
    }
    let b = text.as_bytes();
    // YYYY-MM-DD[Tt]HH:MM:SS(.digits)?(Z|z|[+-]HH:MM), the whole string.
    if b.len() < 20
        || !(digits(&b[0..4])
            && b[4] == b'-'
            && digits(&b[5..7])
            && b[7] == b'-'
            && digits(&b[8..10]))
        || !(b[10] == b'T' || b[10] == b't')
        || !(digits(&b[11..13])
            && b[13] == b':'
            && digits(&b[14..16])
            && b[16] == b':'
            && digits(&b[17..19]))
    {
        return Err(invalid());
    }
    let mut at = 19;
    let mut fraction = "";
    if b[at] == b'.' {
        let start = at + 1;
        at = start;
        while at < b.len() && b[at].is_ascii_digit() {
            at += 1;
        }
        if at == start {
            return Err(invalid());
        }
        fraction = &text[start..at];
    }
    let offset = &text[at..];
    let ob = offset.as_bytes();
    let shift = match ob {
        [b'Z' | b'z'] => 0,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] if digits(&[*h1, *h2, *m1, *m2]) => {
            let hours = i64::from(h1 - b'0') * 10 + i64::from(h2 - b'0');
            let minutes = i64::from(m1 - b'0') * 10 + i64::from(m2 - b'0');
            (hours * 60 + minutes) * 60 * if *sign == b'+' { 1 } else { -1 }
        }
        _ => return Err(invalid()),
    };
    let num = |range: std::ops::Range<usize>| text[range].parse::<i64>().unwrap_or(0);
    let (year, month, day) = (num(0..4), num(5..7), num(8..10));
    let (hour, minute, second) = (num(11..13), num(14..16), num(17..19));
    if !(1..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return Err(invalid());
    }
    let seconds =
        days_from_civil(year, month, day) * 86400 + hour * 3600 + minute * 60 + second - shift;
    let fraction = &fraction[..fraction.len().min(9)];
    let nanos: i64 = format!("{fraction:0<9}").parse().unwrap_or(0);
    if seconds == -62135596800 && nanos == 0 && shift == 0 {
        return Ok(None); // Go's zero time
    }
    let kept = fraction.trim_end_matches('0');
    let mut written = format!(
        "{}-{}-{}T{}:{}:{}",
        &text[0..4],
        &text[5..7],
        &text[8..10],
        &text[11..13],
        &text[14..16],
        &text[17..19]
    );
    if !kept.is_empty() {
        written.push('.');
        written.push_str(kept);
    }
    written.push_str(if shift == 0 { "Z" } else { offset });
    Ok(Some(Instant {
        seconds,
        nanos,
        text: written,
    }))
}

const NEVER: (i64, i64) = (-1 << 62, 0);

fn created(row: &Value) -> Option<(i64, i64, &str)> {
    let triple = row.as_object()?.get("_created")?.as_array()?;
    Some((
        triple.first()?.as_i64()?,
        triple.get(1)?.as_i64()?,
        triple.get(2)?.as_str()?,
    ))
}

/// `created_key`: (seconds, nanoseconds), or the earliest key for a row without a timestamp.
pub fn created_key(row: &Value) -> (i64, i64) {
    created(row).map_or(NEVER, |(s, n, _)| (s, n))
}

fn created_value(moment: Option<Instant>) -> Value {
    match moment {
        Some(m) => json!([m.seconds, m.nanos, m.text]),
        None => Value::Null,
    }
}

// Pages.

pub struct Page {
    pub items: Vec<Value>,
    pub prev: String,
}

/// `read_page`: attaches `_created` to every row.
pub fn read_page(page: &Value) -> Result<Page, Failure> {
    let page = page
        .as_object()
        .ok_or_else(|| failure("ChatGPT returned an unexpected message page"))?;
    let mut items = Vec::new();
    match page.get("items") {
        None | Some(Value::Null) => {}
        Some(Value::Array(rows)) => {
            for row in rows {
                let Value::Object(row) = row else {
                    return Err(failure("ChatGPT returned an unexpected message"));
                };
                let mut row = row.clone();
                let moment = instant(row.get("created_at").unwrap_or(&Value::Null))?;
                row.insert("_created".to_string(), created_value(moment));
                items.push(Value::Object(row));
            }
        }
        Some(other) if !truthy(other) => {}
        Some(_) => return Err(failure("ChatGPT returned an unexpected message")),
    }
    let prev = page
        .get("prev_cursor")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Ok(Page { items, prev })
}

/// `older_cursor`: where the next older page starts, or "" when there is none.
pub fn older_cursor(page: &Page, before: &str) -> String {
    let mut cursor = page.prev.clone();
    // The native endpoint sometimes omits prev_cursor even for a full page.
    if cursor.is_empty() && page.items.len() == PAGE {
        let mut oldest: Option<&Value> = None;
        for row in &page.items {
            let has_id = row
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| !id.is_empty());
            if has_id
                && created(row).is_some()
                && oldest.is_none_or(|o| created_key(row) < created_key(o))
            {
                oldest = Some(row);
            }
        }
        if let Some(row) = oldest {
            cursor = text_of(row.get("id")).to_string();
        }
    }
    if cursor == before {
        String::new()
    } else {
        cursor
    }
}

// History.

/// `project_history`: the messages these rows make, oldest first.
pub fn project_history(state: &Value, rows: &[Value]) -> Result<Vec<Value>, Failure> {
    project(state, rows, false)
}

/// The live window: the same mapping for the rows after `linked` (the ones older pages never
/// show), where a question or confirmation still waiting for an answer is an `ask` card and
/// each file carries the id `/api/<route>/file` opens it by.
pub fn project_live(state: &Value, rows: &[Value]) -> Result<Vec<Value>, Failure> {
    project(state, rows, true)
}

fn project(state: &Value, rows: &[Value], live: bool) -> Result<Vec<Value>, Failure> {
    let state = row_obj(state);
    let linked = match get(state, "linked").filter(|v| truthy(v)) {
        Some(value) => instant(value)?,
        None => None,
    };
    let linked_key = linked.map_or(NEVER, |l| (l.seconds, l.nanos));
    let dot = get(state, "dot_member");
    let human = get(state, "human_member");
    let mut result: Vec<((i64, i64), Value)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for row in rows {
        let fields = row_obj(row);
        let content = content_of(fields);
        let account = get(fields, "account_user_id");
        // Python reaches `'dot-history:' + row['id']` only for a string id; others would raise.
        let id = match get(fields, "id") {
            Some(Value::String(id)) if !id.is_empty() => id,
            _ => continue,
        };
        let after = created_key(row) > linked_key;
        if created(row).is_none()
            || after != live
            || get(fields, "deleted_at").is_some()
            || (account != dot && account != human)
            || seen.contains(id)
        {
            continue;
        }
        let mut text = strip(text_of(content.get("text"))).to_string();
        let raw_attachments = content.get("attachments").and_then(Value::as_array);
        let attachment = raw_attachments.is_some_and(|a| !a.is_empty());
        let mut names: Vec<String> = Vec::new();
        for item in raw_attachments.map(Vec::as_slice).unwrap_or(&[]) {
            let Some(item) = item.as_object() else {
                continue;
            };
            for key in ["name", "file_name", "filename", "title"] {
                if let Some(value) = item.get(key).and_then(Value::as_str) {
                    if !strip(value).is_empty() {
                        names.push(strip(value).to_string());
                        break;
                    }
                }
            }
        }
        let mut card = if live {
            live_card(row).or_else(|| history_card(row))
        } else {
            history_card(row)
        };
        if let Some(found) = &card {
            let words = |key: &str| found.get(key).and_then(Value::as_str).unwrap_or("");
            let shown = format!("{}{}", words("prompt"), words("title"));
            let shown = if shown.is_empty() && words("ask") == "owner" {
                words("text").to_string()
            } else {
                shown
            };
            if shown.is_empty() {
                card = None;
            } else {
                text = shown;
            }
        }
        if text.is_empty() && attachment {
            text = names
                .first()
                .cloned()
                .unwrap_or_else(|| "Attachment in ChatGPT".to_string());
        }
        if text.is_empty() {
            continue;
        }
        seen.insert(id.clone());
        let timestamp = created(row).map_or("", |(_, _, t)| t);
        let mut message = Map::new();
        message.insert("id".into(), json!(format!("dot-history:{id}")));
        message.insert("text".into(), json!(text));
        message.insert("self".into(), json!(account == human));
        message.insert("timestamp".into(), json!(timestamp));
        if attachment {
            message.insert("attachment".into(), json!(true));
        }
        if let Some(first) = names.first() {
            message.insert("attachmentName".into(), json!(first));
            if names.len() > 1 {
                message.insert("attachmentNames".into(), json!(names));
            }
        }
        let files = raw_attachments.map_or(0, Vec::len);
        if live && files > 0 {
            let ids: Vec<String> = (0..files).map(|index| file_entry(id, index)).collect();
            message.insert("attachmentIds".into(), json!(ids));
        }
        if let Some(card) = card {
            message.insert("event".into(), card);
        }
        result.push((created_key(row), Value::Object(message)));
    }
    result.sort_by_key(|pair| pair.0);
    Ok(result.into_iter().map(|(_, message)| message).collect())
}

/// The id the window opens a message's `index`th file with: the message's own id for the
/// first, `#<index>` after it for the rest.
pub fn file_entry(message: &str, index: usize) -> String {
    if index == 0 {
        format!("dot-history:{message}")
    } else {
        format!("dot-history:{message}#{index}")
    }
}

/// The value an open question's `index`th option answers with.
pub fn choice_value(index: usize) -> String {
    format!("choice-{}", index + 1)
}

/// Whether a ChatGPT elicitation still waits for an answer.
pub fn elicitation_open(elicitation: &Obj) -> bool {
    let status = strip(text_of(elicitation.get("status"))).to_lowercase();
    (status.is_empty() || status == "pending")
        && get(elicitation, "tool_approval_response").is_none()
}

/// The card for a question or confirmation that is still open: `ask:'question'` with its
/// options (an option picker without `selected`, or an elicitation with choices),
/// `ask:'approval'` for a confirmation Clovy can answer, and `ask:'owner'` for one only
/// ChatGPT can. None when the row has nothing open.
pub fn live_card(row: &Value) -> Option<Value> {
    let content = content_of(row_obj(row));
    if let Some(elicitation) = obj(content.get("elicitation")) {
        if !elicitation_open(elicitation) {
            return None;
        }
        let asked = confirmation_question(row);
        let question = strip(&asked).to_string();
        if question.is_empty() {
            return None;
        }
        if let Some(found) = choices(elicitation) {
            let options: Vec<Value> = found
                .iter()
                .enumerate()
                .map(|(index, (label, _))| json!({"label": label, "value": choice_value(index)}))
                .collect();
            return Some(json!({"type": "ask", "ask": "question", "prompt": question,
                               "options": options, "multiSelect": false, "allowCustom": false,
                               "skip": true}));
        }
        if binary(elicitation) {
            let persist = tool_approval(elicitation).unwrap_or_default();
            return Some(json!({"type": "ask", "ask": "approval", "title": question,
                               "always": persist.iter().any(|p| p == "always"),
                               "session": persist.iter().any(|p| p == "session")}));
        }
        return Some(json!({"type": "ask", "ask": "owner", "text": question}));
    }
    let (options, selected) = option_picker(row)?;
    if selected.is_some() {
        return None;
    }
    let prompt = strip(text_of(content.get("text")));
    if prompt.is_empty() {
        return None;
    }
    let options: Vec<Value> = options
        .iter()
        .enumerate()
        .map(|(index, label)| json!({"label": label, "value": choice_value(index)}))
        .collect();
    Some(
        json!({"type": "ask", "ask": "question", "prompt": prompt, "options": options,
                "multiSelect": false, "allowCustom": false, "skip": false}),
    )
}

/// What an older question (option picker or confirmation with choices) or confirmation asked,
/// and how it ended.
pub fn history_card(row: &Value) -> Option<Value> {
    let content = content_of(row_obj(row));
    if let Some(elicitation) = obj(content.get("elicitation")) {
        let asked = confirmation_question(row);
        let question = strip(&asked);
        if let Some(found) = choices(elicitation) {
            let mut card = Map::new();
            card.insert("type".into(), json!("choice"));
            if !question.is_empty() {
                card.insert("prompt".into(), json!(question));
            }
            let labels: Vec<&String> = found.iter().map(|(label, _)| label).collect();
            card.insert("options".into(), json!(labels));
            return Some(Value::Object(card));
        }
        let status = strip(text_of(elicitation.get("status"))).to_lowercase();
        let status = if status.is_empty() {
            "pending".to_string()
        } else {
            status
        };
        let mut card = Map::new();
        card.insert("type".into(), json!("approval"));
        if !question.is_empty() {
            card.insert("title".into(), json!(question));
        }
        card.insert("status".into(), json!(status));
        return Some(Value::Object(card));
    }
    let (options, selected) = option_picker(row)?;
    let prompt = strip(text_of(content.get("text")));
    let mut card = Map::new();
    card.insert("type".into(), json!("choice"));
    if !prompt.is_empty() {
        card.insert("prompt".into(), json!(prompt));
    }
    card.insert("options".into(), json!(options));
    if let Some(selected) = selected.filter(|s| *s >= 0) {
        card.insert("answer".into(), json!(options[selected as usize]));
    }
    Some(Value::Object(card))
}

/// The options of an option picker and the index chosen, if the row has a valid one.
pub fn option_picker(row: &Value) -> Option<(Vec<String>, Option<i64>)> {
    let metadata = obj(get(row_obj(row), "message_metadata"))?;
    let picker = obj(get(metadata, "option_picker"))?;
    let options = get(picker, "options")?.as_array()?;
    if options.is_empty() {
        return None;
    }
    let mut labels = Vec::new();
    for option in options {
        let label = option.as_str().filter(|o| !strip(o).is_empty())?;
        labels.push(label.to_string());
    }
    let selected = match get(picker, "selected") {
        None => None,
        Some(Value::Number(n)) if n.is_i64() || n.is_u64() => {
            let n = n.as_i64()?; // a u64 above i64::MAX is out of range anyway
            if n < -1 || n >= labels.len() as i64 {
                return None;
            }
            Some(n)
        }
        Some(_) => return None,
    };
    Some((labels, selected))
}

pub fn confirmation_question(row: &Value) -> String {
    let content = content_of(row_obj(row));
    let mut text = text_of(content.get("text")).to_string();
    let summary = obj(content.get("elicitation")).map_or(String::new(), elicitation_summary);
    if !summary.is_empty() && summary != text {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&summary);
    }
    text
}

// Elicitations.

fn params(elicitation: &Obj) -> &Obj {
    obj(elicitation.get("params")).unwrap_or_else(|| empty())
}

pub fn elicitation_valid(elicitation: &Obj) -> bool {
    let params = params(elicitation);
    let thread = text_of(elicitation.get("thread_id"));
    let turn = text_of(params.get("turnId"));
    !strip(text_of(elicitation.get("request_id"))).is_empty()
        && !strip(thread).is_empty()
        && text_of(params.get("threadId")) == thread
        && (turn.is_empty() || turn == text_of(elicitation.get("turn_id")))
}

fn form<'a>(elicitation: &'a Obj, allowed: &[&str]) -> Option<(&'a Obj, &'a Obj)> {
    let params = params(elicitation);
    let mode = text_of(params.get("mode"));
    let server = text_of(params.get("serverName"));
    if !elicitation_valid(elicitation)
        || !(mode.is_empty() || mode == "form")
        || strip(text_of(params.get("message"))).is_empty()
        || server == "browser"
        || server == "browser-use"
    {
        return None;
    }
    let meta = match get(params, "_meta") {
        None => empty(),
        Some(Value::Object(meta)) => meta,
        Some(_) => return None,
    };
    if meta.keys().any(|key| !allowed.contains(&key.as_str())) {
        return None;
    }
    let schema = obj(params.get("requestedSchema"))?;
    if text_of(schema.get("type")) != "object"
        || !schema.get("properties").is_some_and(Value::is_object)
    {
        return None;
    }
    if let Some(required) = get(schema, "required") {
        if !required.as_array()?.iter().all(Value::is_string) {
            return None;
        }
    }
    Some((meta, schema))
}

/// The persistence options of an MCP tool-call approval, or None if it is not one.
pub fn tool_approval(elicitation: &Obj) -> Option<Vec<String>> {
    let params = params(elicitation);
    let mode = text_of(params.get("mode"));
    if !elicitation_valid(elicitation)
        || !(mode.is_empty() || mode == "form")
        || strip(text_of(params.get("message"))).is_empty()
    {
        return None;
    }
    let meta = obj(params.get("_meta"))?;
    if text_of(meta.get("codex_approval_kind")) != "mcp_tool_call" {
        return None;
    }
    if meta.contains_key("codex_requires_user_input")
        && meta["codex_requires_user_input"] != Value::Bool(false)
    {
        return None;
    }
    let schema = obj(params.get("requestedSchema"))?;
    if text_of(schema.get("type")) != "object" {
        return None;
    }
    let properties = obj(schema.get("properties"))?;
    if !properties.is_empty() || get(schema, "required").is_some_and(truthy) {
        return None;
    }
    let persist: Vec<String> = match get(meta, "persist") {
        None => Vec::new(),
        Some(Value::String(one)) => vec![one.clone()],
        Some(Value::Array(list)) => list
            .iter()
            .map(|p| p.as_str().map(String::from))
            .collect::<Option<Vec<_>>>()?,
        Some(_) => return None,
    };
    if persist
        .iter()
        .any(|option| option != "session" && option != "always")
    {
        return None;
    }
    Some(persist)
}

/// Whether a confirmation needs no form data (the bridge's AcceptContent).
pub fn binary(elicitation: &Obj) -> bool {
    if tool_approval(elicitation).is_some() {
        return true;
    }
    let Some((meta, schema)) = form(elicitation, &["reason", "openai/confirmation"]) else {
        return false;
    };
    let properties = schema["properties"].as_object().unwrap_or_else(|| empty());
    let required: &[Value] = get(schema, "required")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if properties.is_empty() && required.is_empty() {
        return true;
    }
    let Some(confirmation) = obj(get(meta, "openai/confirmation")) else {
        return false;
    };
    // Python's `version != 1` is true for 1, 1.0 and True alike.
    let version = match get(confirmation, "version") {
        Some(Value::Number(n)) => n.as_f64() == Some(1.0),
        Some(Value::Bool(b)) => *b,
        _ => false,
    };
    let Some(name) = get(confirmation, "field")
        .and_then(Value::as_str)
        .filter(|f| !f.is_empty())
    else {
        return false;
    };
    if !version
        || properties.len() != 1
        || required.len() != 1
        || required[0].as_str() != Some(name)
    {
        return false;
    }
    let Some(field) = obj(properties.get(name)) else {
        return false;
    };
    if text_of(field.get("type")) != "boolean" {
        return false;
    }
    field
        .keys()
        .all(|key| matches!(key.as_str(), "type" | "title" | "description" | "default"))
}

/// The labelled choices (label, value) of a question asked as a confirmation, or None.
pub fn choices(elicitation: &Obj) -> Option<Vec<(String, Value)>> {
    let (_, schema) = form(elicitation, &["reason"])?;
    let properties = schema["properties"].as_object()?;
    if properties.len() != 1 || binary(elicitation) {
        return None;
    }
    let (name, keys) = properties.iter().next()?;
    if let Some(required) = get(schema, "required").and_then(Value::as_array) {
        if required.iter().any(|r| r.as_str() != Some(name)) {
            return None;
        }
    }
    let keys = keys.as_object()?;
    const KNOWN: [&str; 8] = [
        "type",
        "title",
        "description",
        "default",
        "enum",
        "enumNames",
        "oneOf",
        "anyOf",
    ];
    if keys.keys().any(|key| !KNOWN.contains(&key.as_str())) {
        return None;
    }
    let kind = match get(keys, "type") {
        None => "",
        Some(Value::String(kind)) => kind.as_str(),
        Some(_) => return None,
    };
    let strings = |key: &str| -> Option<Vec<String>> {
        match get(keys, key) {
            None => Some(Vec::new()),
            Some(Value::Array(list)) => list.iter().map(|v| v.as_str().map(String::from)).collect(),
            Some(_) => None,
        }
    };
    let enum_values = strings("enum")?;
    let names = strings("enumNames")?;
    for key in ["oneOf", "anyOf"] {
        if get(keys, key).is_some_and(|v| !v.is_array()) {
            return None;
        }
    }
    let present = |key: &str| keys.contains_key(key);
    let mut found: Vec<(String, Value)> = Vec::new();
    if kind == "boolean" && !present("enum") && !present("oneOf") && !present("anyOf") {
        found = vec![
            ("Yes".into(), Value::Bool(true)),
            ("No".into(), Value::Bool(false)),
        ];
    } else if kind != "string" {
        return None;
    } else if present("enum") && !present("oneOf") && !present("anyOf") {
        if present("enumNames") && names.len() != enum_values.len() {
            return None;
        }
        for (i, value) in enum_values.iter().enumerate() {
            let label = if names.is_empty() { value } else { &names[i] };
            found.push((label.clone(), Value::String(value.clone())));
        }
    } else if present("oneOf") != present("anyOf") && !present("enum") && !present("enumNames") {
        let mut options: Vec<&Value> = Vec::new();
        for key in ["oneOf", "anyOf"] {
            if let Some(list) = get(keys, key).and_then(Value::as_array) {
                options.extend(list);
            }
        }
        for option in options {
            let option = option.as_object()?;
            let value = option.get("const").and_then(Value::as_str)?;
            if option.keys().any(|key| key != "const" && key != "title") {
                return None;
            }
            let title = match get(option, "title") {
                None => "",
                Some(Value::String(title)) => title.as_str(),
                Some(_) => return None,
            };
            let label = if strip(title).is_empty() {
                value
            } else {
                title
            };
            found.push((label.to_string(), Value::String(value.to_string())));
        }
    } else {
        return None;
    }
    if found.is_empty() || found.iter().any(|(label, _)| strip(label).is_empty()) {
        return None;
    }
    Some(found)
}

/// Python's `json.dumps(value, separators=(',', ':'), ensure_ascii=False)`, apart from the
/// order of object keys (serde_json keeps them sorted).
fn dumps(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => match (n.is_i64() || n.is_u64(), n.as_f64()) {
            (false, Some(f)) => out.push_str(&float_repr(f)),
            _ => out.push_str(&n.to_string()),
        },
        Value::String(s) => out.push_str(&Value::String(s.clone()).to_string()),
        Value::Array(list) => {
            out.push('[');
            for (i, item) in list.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                dumps(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (key, item)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                dumps(item, out);
            }
            out.push('}');
        }
    }
}

/// Python's `repr(float)`: shortest round-trip digits, exponent form below 1e-4 or from 1e16.
fn float_repr(f: f64) -> String {
    let scientific = format!("{f:e}"); // e.g. -1.5e20, shortest digits
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let (sign, mantissa) = mantissa
        .strip_prefix('-')
        .map_or(("", mantissa), |m| ("-", m));
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let body = if (-4..16).contains(&exponent) {
        if exponent < 0 {
            format!("0.{}{}", "0".repeat((-exponent - 1) as usize), digits)
        } else if digits.len() as i32 > exponent + 1 {
            let split = (exponent + 1) as usize;
            format!("{}.{}", &digits[..split], &digits[split..])
        } else {
            format!(
                "{}{}.0",
                digits,
                "0".repeat((exponent + 1) as usize - digits.len())
            )
        }
    } else {
        let mantissa = if digits.len() > 1 {
            format!("{}.{}", &digits[..1], &digits[1..])
        } else {
            digits
        };
        format!(
            "{}e{}{:02}",
            mantissa,
            if exponent < 0 { '-' } else { '+' },
            exponent.abs()
        )
    };
    format!("{sign}{body}")
}

pub fn elicitation_summary(elicitation: &Obj) -> String {
    let params = params(elicitation);
    let mut text = text_of(params.get("message")).to_string();
    let meta = match get(params, "_meta") {
        None => empty(),
        Some(Value::Object(meta)) => meta,
        Some(_) => return text,
    };
    let reason = match get(meta, "reason") {
        None => None,
        Some(Value::String(reason)) => Some(reason.as_str()),
        Some(_) => return text,
    };
    let display: Option<&Vec<Value>> = match get(meta, "tool_params_display") {
        None => None,
        Some(Value::Array(list)) => {
            let ok = list.iter().all(|d| {
                d.as_object()
                    .is_some_and(|d| d.get("display_name").is_none_or(Value::is_string))
            });
            if !ok {
                return text;
            }
            Some(list)
        }
        Some(_) => return text,
    };
    let confirmation = obj(get(meta, "openai/confirmation"));
    let presentation = confirmation.and_then(|c| obj(get(c, "presentation")));
    let fields = presentation
        .and_then(|p| get(p, "fields"))
        .and_then(Value::as_array);
    if let Some(reason) = reason {
        if !strip(reason).is_empty() && !text.contains(reason) {
            text.push_str("\n\n");
            text.push_str(reason);
        }
    }
    for field in fields.map(Vec::as_slice).unwrap_or(&[]) {
        let Some(field) = field.as_object() else {
            continue;
        };
        let (label, value) = (text_of(field.get("label")), text_of(field.get("value")));
        if !strip(value).is_empty() && !text.contains(value) {
            text.push_str("\n\n");
            text.push_str(label);
            text.push(' ');
            text.push_str(value);
        }
    }
    if tool_approval(elicitation).is_some() {
        // A row without a value shows nothing; a null value shows as null, as in Go.
        let mut rows: Vec<(String, Option<&Value>)> = display
            .map(Vec::as_slice)
            .unwrap_or(&[])
            .iter()
            .filter_map(Value::as_object)
            .map(|d| (text_of(d.get("display_name")).to_string(), d.get("value")))
            .collect();
        if rows.is_empty() {
            if let Some(given) = obj(get(meta, "tool_params")) {
                let mut names: Vec<&String> = given.keys().collect();
                names.sort();
                rows = names
                    .into_iter()
                    .map(|n| (n.clone(), given.get(n)))
                    .collect();
            }
        }
        for (name, raw) in rows {
            let Some(raw) = raw else { continue };
            let mut value = match raw {
                Value::String(s) => s.clone(),
                other => {
                    let mut out = String::new();
                    dumps(other, &mut out);
                    out
                }
            };
            if value.chars().count() > 500 {
                value = value.chars().take(500).collect::<String>() + "\u{2026}";
            }
            if !strip(&value).is_empty() {
                text.push_str("\n\n");
                text.push_str(&name);
                text.push_str(": ");
                text.push_str(&value);
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOT_MEMBER: &str = "dot-member";
    const HUMAN: &str = "user-1";

    fn stamp(value: &str) -> Instant {
        instant(&json!(value)).unwrap().unwrap()
    }

    fn el(value: Value) -> Obj {
        value.as_object().unwrap().clone()
    }

    fn row(key: &str, created: &str, sender: &str, content: Value) -> Value {
        let mut content = el(content);
        content.entry("text").or_insert(json!(""));
        json!({"id": key, "created_at": created, "account_user_id": sender, "content": content})
    }

    #[test]
    fn test_history_keeps_what_older_questions_asked() {
        let choice = json!({"request_id": "r", "thread_id": "t", "turn_id": "u", "params": {
            "threadId": "t", "message": "Pick one", "requestedSchema": {
                "type": "object", "properties": {"pick": {"type": "string", "enum": ["a", "b"],
                                                          "enumNames": ["Apples", "Bananas"]}}}}});
        let approval = json!({"request_id": "r", "thread_id": "t", "status": "Declined", "params": {
            "threadId": "t", "message": "Send it?", "requestedSchema": {"type": "object", "properties": {}}}});
        let mut picker = row(
            "p",
            "2026-12-01T10:00:03Z",
            DOT_MEMBER,
            json!({"text": "Which?"}),
        );
        picker["message_metadata"] =
            json!({"option_picker": {"options": ["One", "Two"], "selected": 1}});
        let mut gone = row(
            "gone",
            "2026-12-01T10:00:00Z",
            DOT_MEMBER,
            json!({"text": "deleted"}),
        );
        gone["deleted_at"] = json!("2026-12-01T11:00:00Z");
        let rows = vec![
            row(
                "late",
                "2026-12-03T00:00:00Z",
                DOT_MEMBER,
                json!({"text": "after linking"}),
            ),
            row(
                "a",
                "2026-12-01T10:00:02.500Z",
                DOT_MEMBER,
                json!({"elicitation": approval}),
            ),
            row(
                "c",
                "2026-12-01T10:00:01.120000Z",
                DOT_MEMBER,
                json!({"elicitation": choice}),
            ),
            gone,
            row(
                "stranger",
                "2026-12-01T10:00:00Z",
                "someone",
                json!({"text": "not here"}),
            ),
            row(
                "file",
                "2026-12-01T09:00:00+00:00",
                HUMAN,
                json!({"attachments": [{"id": "f"}]}),
            ),
            picker,
        ];
        let state = json!({"dot_member": DOT_MEMBER, "human_member": HUMAN, "linked": "2026-12-02T15:31:43.268017Z",
                           "baseline": "base"});
        let page = read_page(&json!({"items": rows, "prev_cursor": "older-1"})).unwrap();
        assert_eq!(older_cursor(&page, "base"), "older-1");
        let messages = project_history(&state, &page.items).unwrap();
        assert_eq!(
            messages,
            vec![
                json!({"id": "dot-history:file", "text": "Attachment in ChatGPT", "self": true,
                       "timestamp": "2026-12-01T09:00:00Z", "attachment": true}),
                json!({"id": "dot-history:c", "text": "Pick one", "self": false, "timestamp": "2026-12-01T10:00:01.12Z",
                       "event": {"type": "choice", "prompt": "Pick one", "options": ["Apples", "Bananas"]}}),
                json!({"id": "dot-history:a", "text": "Send it?", "self": false, "timestamp": "2026-12-01T10:00:02.5Z",
                       "event": {"type": "approval", "title": "Send it?", "status": "declined"}}),
                json!({"id": "dot-history:p", "text": "Which?", "self": false, "timestamp": "2026-12-01T10:00:03Z",
                       "event": {"type": "choice", "prompt": "Which?", "options": ["One", "Two"], "answer": "Two"}}),
            ]
        );
    }

    #[test]
    fn test_history_cursor_rules() {
        let full: Vec<Value> = (0..32)
            .map(|i| {
                row(
                    &format!("m{i}"),
                    &format!("2026-12-01T10:{i:02}:00Z"),
                    DOT_MEMBER,
                    json!({"text": "x"}),
                )
            })
            .collect();
        // A full page without prev_cursor continues from its oldest message.
        let page = read_page(&json!({"items": full})).unwrap();
        assert_eq!(older_cursor(&page, "base"), "m0");
        // A cursor that is where we already are means there is nothing older.
        let page = read_page(&json!({"items": &full[..1], "prev_cursor": "m0"})).unwrap();
        assert_eq!(older_cursor(&page, "m0"), "");
    }

    #[test]
    fn test_timestamps_are_written_as_go_writes_them() {
        assert_eq!(
            stamp("2026-12-01T10:00:00.120000Z").text,
            "2026-12-01T10:00:00.12Z"
        );
        assert_eq!(
            stamp("2026-12-01T10:00:00+00:00").text,
            "2026-12-01T10:00:00Z"
        );
        let (a, b) = (
            stamp("2026-12-01T15:30:00+05:30"),
            stamp("2026-12-01T10:00:00Z"),
        );
        assert_eq!((a.seconds, a.nanos), (b.seconds, b.nanos));
        assert_eq!(instant(&Value::Null), Ok(None));
    }

    fn asking(field: Value, extra: Value) -> Obj {
        let mut params = el(json!({"threadId": "t", "message": "Q",
                                   "requestedSchema": {"type": "object", "properties": {"f": field}}}));
        params.extend(el(extra));
        el(json!({"request_id": "r", "thread_id": "t", "params": params}))
    }

    #[test]
    fn test_choices_follow_the_bridge() {
        let none = json!({});
        // Without ChatGPT's confirmation marker a yes/no field is a question with two answers.
        assert_eq!(
            choices(&asking(json!({"type": "boolean"}), none.clone())),
            Some(vec![
                ("Yes".to_string(), json!(true)),
                ("No".to_string(), json!(false))
            ])
        );
        assert_eq!(
            choices(&asking(
                json!({"type": "string", "oneOf": [{"const": "a", "title": "A"}, {"const": "b"}]}),
                none.clone()
            )),
            Some(vec![
                ("A".to_string(), json!("a")),
                ("b".to_string(), json!("b"))
            ])
        );
        assert_eq!(
            choices(&asking(
                json!({"type": "string", "enum": ["a"], "enumNames": []}),
                none.clone()
            )),
            None
        );
        assert_eq!(
            choices(&asking(
                json!({"type": "string", "enum": ["a"], "pattern": "x"}),
                none.clone()
            )),
            None
        );
        assert_eq!(
            choices(&asking(
                json!({"type": "string", "enum": ["a"]}),
                json!({"serverName": "browser"})
            )),
            None
        );
    }

    #[test]
    fn test_summaries_add_reasons_fields_and_tool_parameters() {
        let elicitation = el(json!({"request_id": "r", "thread_id": "t", "params": {
            "threadId": "t", "message": "Run the tool?", "requestedSchema": {"type": "object", "properties": {}},
            "_meta": {"codex_approval_kind": "mcp_tool_call", "reason": "It needs files",
                      "tool_params": {"b": 2, "a": "one"}}}}));
        assert_eq!(
            elicitation_summary(&elicitation),
            "Run the tool?\n\nIt needs files\n\na: one\n\nb: 2"
        );
        assert_eq!(
            history_card(
                &json!({"content": {"text": "Run the tool?", "elicitation": elicitation}})
            ),
            Some(json!({"type": "approval",
                        "title": "Run the tool?\n\nRun the tool?\n\nIt needs files\n\na: one\n\nb: 2",
                        "status": "pending"}))
        );
    }

    #[test]
    fn float_parameters_print_as_python_prints_them() {
        let print = |value: Value| {
            let mut out = String::new();
            dumps(&value, &mut out);
            out
        };
        assert_eq!(
            print(json!([
                1.0, 0.5, 1e20, 1.5e-7, 123456.789, 1e15, 1e16, -2.5e-5, 0.0001
            ])),
            "[1.0,0.5,1e+20,1.5e-07,123456.789,1000000000000000.0,1e+16,-2.5e-05,0.0001]"
        );
    }

    #[test]
    fn test_timestamps_with_long_fractions_or_bad_dates() {
        let long = stamp("2026-12-01T10:00:00.1234567891Z");
        assert_eq!(
            (long.nanos, long.text.as_str()),
            (123456789, "2026-12-01T10:00:00.123456789Z")
        );
        assert!(instant(&json!("2026-13-01T10:00:00Z")).is_err());
    }
}
