//! What Slack sends and how Clovy reads it: ids and token checks, the DM link, one message as
//! the window's row, the thread list filter, the permalink check and the texts the window
//! shows. A port of the pure parts of Agent Hub's `slack_direct.py`; nothing here makes a
//! call.

use serde_json::{json, Map, Value};

use crate::grok::transcript::{py_truthy, strip};

pub const NOT_READY: &str = "Connect the Instinct direct message to Slack first.";
pub const NEED_USER_TOKEN: &str = "Enter the User OAuth Token from Slack OAuth & Permissions.";
pub const NEED_APP_TOKEN: &str = "Enter the app-level token from Slack Basic Information.";
pub const NEED_DM: &str = "Paste a link to your Instinct direct message or one of its threads.";
pub const NOT_ONE_TO_ONE: &str = "Choose the exact one-to-one Slack DM with Instinct.";
pub const UNREACHABLE: &str = "Clovy could not reach Slack. Check your connection.";
pub const LIMITED: &str = "Slack is limiting history requests. Try again shortly.";
pub const NOT_COMPLETED: &str = "Slack could not complete this request.";
pub const DECLINED: &str = "Slack declined this request. Check the chat before retrying.";
pub const BAD_LINK: &str = "Slack did not return a valid link to that thread.";
pub const NO_CONFIRMATION: &str =
    "Slack did not return a message confirmation. Check the thread before retrying.";
pub const BAD_REPLY: &str = "Enter a reply between 1 and 10,000 characters.";
pub const KEYCHAIN_SAVE: &str = "Could not save the Slack connection in Keychain.";
pub const FILE_SAVE: &str = "Could not save the Slack connection.";
pub const BAD_CURSOR: &str = "Invalid Slack history cursor.";
pub const BAD_TS: &str = "Invalid Slack message timestamp.";
pub const BAD_REVISION: &str = "Invalid Slack update cursor.";
pub const CONNECTOR: &str =
    "The connector could not complete this request. Check the conversation before retrying a send.";

/// The most a reply may hold (code points).
pub const MAX_REPLY: usize = 10_000;
/// The longest history cursor the routes take (code points).
pub const MAX_CURSOR: usize = 512;

/// A failure the window shows, with its HTTP status (Agent Hub's `SlackError`, 409 by default).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackError {
    pub status: u16,
    pub text: String,
}

impl SlackError {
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

    /// What an unexpected shape of Slack's answer becomes (a Python exception: 502).
    pub fn connector() -> Self {
        Self::new(502, CONNECTOR)
    }
}

/// The manifest the window shows and copies, as `slack_direct.py` defines it.
pub fn manifest() -> Value {
    json!({
        "display_information": {
            "name": "Clovy Instinct",
            "description": "Read and reply to your Instinct DM in Clovy.",
        },
        "oauth_config": {"scopes": {"user": ["im:read", "im:history", "chat:write"]}},
        "settings": {
            "socket_mode_enabled": true,
            "event_subscriptions": {"user_events": ["message.im"]},
        },
    })
}

// Ids and tokens.

/// `[0-9]{1,12}\.[0-9]{6}`: a Slack message timestamp.
pub fn is_ts(value: &str) -> bool {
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

/// `D[A-Z0-9]{8,15}`: a direct message channel id.
pub fn is_dm(value: &str) -> bool {
    let bytes = value.as_bytes();
    (9..=16).contains(&bytes.len())
        && bytes[0] == b'D'
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// `[0-9]{1,16}`: an update revision.
pub fn is_revision(value: &str) -> bool {
    (1..=16).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit())
}

/// A history cursor the routes take: at most 512 code points.
pub fn is_cursor(value: &str) -> bool {
    value.chars().count() <= MAX_CURSOR
}

fn token_with(prefix: &str, value: &Value) -> Option<String> {
    let text = strip(value.as_str()?);
    let rest = text.strip_prefix(prefix)?;
    (!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .then(|| text.to_string())
}

/// A User OAuth token: `xoxp-[A-Za-z0-9-]+` after trimming.
pub fn user_token(value: &Value) -> Option<String> {
    token_with("xoxp-", value)
}

/// An app-level token: `xapp-[A-Za-z0-9-]+` after trimming.
pub fn app_token(value: &Value) -> Option<String> {
    token_with("xapp-", value)
}

/// A reply to send: a string with 1 to 10,000 code points once trimmed; the trimmed text.
pub fn reply_text(value: &Value) -> Option<String> {
    let text = strip(value.as_str()?);
    let length = text.chars().count();
    (0 < length && length <= MAX_REPLY).then(|| text.to_string())
}

// Links, the way Python's `urlsplit` reads them.

/// `urlsplit`'s five parts (the scheme lower-cased), for the checks below.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Split {
    pub scheme: String,
    pub netloc: String,
    pub path: String,
    pub query: String,
    pub fragment: String,
}

impl Split {
    /// `urlsplit(url)`: no normalising, no percent-decoding.
    pub fn of(url: &str) -> Self {
        let url = url.trim_start_matches(|c: char| c <= ' ');
        let url: String = url
            .chars()
            .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
            .collect();
        let mut rest = url.as_str();
        let mut scheme = String::new();
        if let Some(at) = rest.find(':') {
            let head = &rest[..at];
            let mut chars = head.chars();
            if chars.next().is_some_and(|c| c.is_ascii_alphabetic())
                && head
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
            {
                scheme = head.to_ascii_lowercase();
                rest = &rest[at + 1..];
            }
        }
        let mut netloc = String::new();
        if let Some(after) = rest.strip_prefix("//") {
            let end = after.find(['/', '?', '#']).unwrap_or(after.len());
            netloc = after[..end].to_string();
            rest = &after[end..];
        }
        let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        Self {
            scheme,
            netloc,
            path: path.to_string(),
            query: query.to_string(),
            fragment: fragment.to_string(),
        }
    }

    /// `.hostname`: the host without user info or port, lower-cased; None when empty.
    pub fn hostname(&self) -> Option<String> {
        let info = self.netloc.rsplit_once('@').map_or(&*self.netloc, |p| p.1);
        let host = match info.split_once('[') {
            Some((_, bracketed)) => bracketed.split_once(']').map_or(bracketed, |p| p.0),
            None => info.split_once(':').map_or(info, |p| p.0),
        };
        (!host.is_empty()).then(|| host.to_lowercase())
    }
}

/// The DM id in a link, or the id itself: `dm_id`.
pub fn dm_id(value: &Value) -> Option<String> {
    let candidate = strip(value.as_str()?);
    if is_dm(candidate) {
        return Some(candidate.to_string());
    }
    let link = Split::of(candidate);
    let host = link.hostname()?;
    if link.scheme != "https" || !host.ends_with(".slack.com") {
        return None;
    }
    link.path
        .split('/')
        .find(|part| is_dm(part))
        .map(String::from)
}

fn unquote_plus(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'+' => out.push(b' '),
            b'%' => {
                let high = bytes.get(at + 1).and_then(|b| hex(*b));
                let low = bytes.get(at + 2).and_then(|b| hex(*b));
                if let (Some(high), Some(low)) = (high, low) {
                    out.push(high * 16 + low);
                    at += 2;
                } else {
                    out.push(b'%');
                }
            }
            byte => out.push(byte),
        }
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    (byte as char).to_digit(16).map(|d| d as u8)
}

/// Every value of `name` in a query, as `parse_qs` finds them: blank values and pairs with
/// no `=` are dropped.
pub fn query_values(query: &str, name: &str) -> Vec<String> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .filter(|(key, value)| !value.is_empty() && unquote_plus(key) == name)
        .map(|(_, value)| unquote_plus(value))
        .collect()
}

/// The window's link for opening a thread (`composer`): the permalink Slack returned,
/// checked, rewritten to `/messages/<D>/p<digits>?thread_ts=<root>`.
///
/// `permalink` is `result.permalink` and `returned` is `result.channel`.
pub fn composer(
    permalink: Option<&Value>,
    returned: Option<&Value>,
    channel: &str,
    team: &str,
    root: &str,
) -> Result<Value, SlackError> {
    let text = match permalink {
        Some(Value::String(text)) => text.as_str(),
        // Python's `urlsplit` takes a falsy value as "" and raises on any other.
        other if py_truthy(other) => return Err(SlackError::connector()),
        _ => "",
    };
    let link = Split::of(text);
    let message = format!("/{channel}/p{}", root.replace('.', ""));
    let thread_ts = query_values(&link.query, "thread_ts");
    let cid = query_values(&link.query, "cid");
    let host = link.hostname();
    let valid = link.scheme == "https"
        && host.as_deref().is_some_and(|h| h.ends_with(".slack.com"))
        && Some(&link.netloc) == host.as_ref()
        && link.path == format!("/archives{message}")
        && (thread_ts.is_empty() || thread_ts == [root])
        && (cid.is_empty() || cid == [channel])
        && link.fragment.is_empty()
        && returned.and_then(Value::as_str) == Some(channel);
    let (true, Some(host)) = (valid, host) else {
        return Err(SlackError::conflict(BAD_LINK));
    };
    Ok(json!({
        "url": format!("https://{host}/messages{message}?thread_ts={root}"),
        "team": team,
        "channel": channel,
        "root": root,
    }))
}

// Messages.

/// Python's `datetime.fromtimestamp(float(ts), utc).isoformat()`, from the digits of `ts`:
/// `2026-11-30T10:00:00.846839+00:00`, no fraction when it is zero. None when the date is
/// past year 9999 (Python raises and the row is dropped).
pub fn timestamp(ts: &str) -> Option<String> {
    if !is_ts(ts) {
        return None;
    }
    let (whole, micros) = ts.split_once('.')?;
    let seconds: i64 = whole.parse().ok()?;
    if seconds > 253_402_300_799 {
        return None;
    }
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let (year, month, day) = civil(days);
    let fraction = if micros == "000000" {
        String::new()
    } else {
        format!(".{micros}")
    };
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{fraction}+00:00",
        day_seconds / 3600,
        day_seconds % 3600 / 60,
        day_seconds % 60
    ))
}

/// The proleptic Gregorian date of a day count since 1970-01-01.
pub(crate) fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// One message as the window's row (`row`), or None when it has no valid `ts`.
pub fn row(message: &Value, actor: &str) -> Option<Value> {
    let ts = message.get("ts").and_then(Value::as_str)?;
    if !is_ts(ts) {
        return None;
    }
    let stamp = timestamp(ts)?;
    let text = message.get("text").and_then(Value::as_str).unwrap_or("");
    let names: Vec<Value> = message
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter_map(|file| {
            let title = file.get("title");
            // `file.get('title') or file.get('name')`, then only a non-empty string counts.
            let pick = if py_truthy(title) {
                title
            } else {
                file.get("name")
            };
            pick.and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .map(|name| json!(name))
        })
        .collect();
    let mut item = Map::new();
    item.insert("id".into(), json!(ts));
    item.insert("text".into(), json!(strip(text)));
    item.insert(
        "self".into(),
        json!(message.get("user").and_then(Value::as_str) == Some(actor)),
    );
    item.insert("timestamp".into(), json!(stamp));
    item.insert(
        "appSent".into(),
        json!(py_truthy(message.get("app_id")) || py_truthy(message.get("bot_id"))),
    );
    if !names.is_empty() {
        item.insert("attachmentNames".into(), Value::Array(names));
    }
    Some(Value::Object(item))
}

/// The name Slack's own History list gives an assistant thread: `assistant_app_thread.title`
/// trimmed, "" when missing.
fn assistant_title(message: &Value) -> &str {
    message
        .get("assistant_app_thread")
        .and_then(|meta| meta.get("title"))
        .and_then(Value::as_str)
        .map_or("", strip)
}

/// A message of the History list as a thread, or None: the row must be valid and the message
/// a root or standalone one (`thread_ts` missing, null, "" or its own `ts`).
pub fn thread_item(message: &Value, actor: &str) -> Option<Value> {
    let Value::Object(mut item) = row(message, actor)? else {
        return None;
    };
    let id = item.get("id").and_then(Value::as_str)?.to_string();
    match message.get("thread_ts") {
        None | Some(Value::Null) => {}
        Some(Value::String(own)) if own.is_empty() || *own == id => {}
        _ => return None,
    }
    let latest = message
        .get("latest_reply")
        .and_then(Value::as_str)
        .filter(|latest| is_ts(latest))
        .unwrap_or(&id);
    item.insert(
        "replies".into(),
        message.get("reply_count").cloned().unwrap_or(json!(0)),
    );
    item.insert("lastReply".into(), json!(latest));
    let title = assistant_title(message);
    if !title.is_empty() {
        item.insert("title".into(), json!(title));
    }
    Some(Value::Object(item))
}

/// `response_metadata.next_cursor or ''`.
fn next_cursor(result: &Value) -> Value {
    result
        .get("response_metadata")
        .and_then(|meta| meta.get("next_cursor"))
        .filter(|cursor| py_truthy(Some(cursor)))
        .cloned()
        .unwrap_or(json!(""))
}

fn messages(result: &Value) -> impl Iterator<Item = &Value> {
    result
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|message| message.is_object())
}

/// The answer of `conversations.history`: `{"threads": [...], "next": cursor}`.
pub fn threads(result: &Value, actor: &str) -> Value {
    let list: Vec<Value> = messages(result)
        .filter_map(|message| thread_item(message, actor))
        .collect();
    json!({"threads": list, "next": next_cursor(result)})
}

/// The answer of `conversations.replies`: `{"messages": [...], "next": cursor}`.
pub fn replies(result: &Value, actor: &str) -> Value {
    let list: Vec<Value> = messages(result)
        .filter_map(|message| row(message, actor))
        .collect();
    json!({"messages": list, "next": next_cursor(result)})
}

// Slack Web API errors.

/// The window's text for Slack's `error` code, 409 (`slack_api`).
pub fn api_error(code: Option<&Value>) -> SlackError {
    let text = match code.and_then(Value::as_str) {
        Some("invalid_auth") => "Slack rejected this token. Check which token you copied.",
        Some("not_authed") => "Slack requires authorization.",
        Some("token_revoked") => "The Slack token was revoked. Reconnect in Clovy.",
        Some("missing_scope") => {
            "Install Clovy Instinct with the user permissions in the manifest."
        }
        Some("channel_not_found") => "This Slack account cannot open the specified direct message.",
        Some("thread_not_found") => "Slack could not find that thread.",
        Some("not_in_channel") => "This Slack account is not a member of the direct message.",
        _ => DECLINED,
    };
    SlackError::conflict(text)
}

/// What a Web API answer of 2xx must be: an object whose `ok` is truthy. Anything else is
/// the error Slack named, or the general one.
pub fn checked(answer: Value) -> Result<Value, SlackError> {
    match &answer {
        Value::Object(map) if py_truthy(map.get("ok")) => Ok(answer),
        Value::Object(map) => Err(api_error(map.get("error"))),
        _ => Err(api_error(None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actor() -> &'static str {
        "U1"
    }

    #[test]
    fn timestamps_and_ids_are_checked_exactly() {
        for good in ["1.000000", "1769767200.846839", "999999999999.000001"] {
            assert!(is_ts(good), "{good}");
        }
        for bad in [
            "",
            "1",
            ".000000",
            "1.00000",
            "1.0000000",
            "1234567890123.000000",
            "12.34567a",
            "-1.000000",
            " 1.000000",
            "1.000000 ",
            "١.000000",
        ] {
            assert!(!is_ts(bad), "{bad}");
        }
        assert!(is_dm("D12345678") && is_dm("D123456789012345"));
        for bad in [
            "D1234567",
            "D1234567890123456",
            "C12345678",
            "d12345678",
            "D1234567a",
            "",
        ] {
            assert!(!is_dm(bad), "{bad}");
        }
        assert!(is_revision("0") && is_revision("1234567890123456"));
        assert!(!is_revision("") && !is_revision("12345678901234567") && !is_revision("-1"));
        assert!(is_cursor(&"a".repeat(512)) && !is_cursor(&"a".repeat(513)));
        assert!(is_cursor(&"é".repeat(512)), "512 code points, not bytes");
    }

    #[test]
    fn tokens_must_have_the_slack_shape_after_trimming() {
        assert_eq!(
            user_token(&json!("  xoxp-1-2-abc \n")).as_deref(),
            Some("xoxp-1-2-abc")
        );
        for bad in [
            json!("xoxp-"),
            json!("xoxb-1"),
            json!("xapp-1"),
            json!("xoxp-1_2"),
            json!("xoxp-1 2"),
            json!(5),
            json!(null),
        ] {
            assert_eq!(user_token(&bad), None, "{bad}");
        }
        assert_eq!(
            app_token(&json!(" xapp-1-A0-9 ")).as_deref(),
            Some("xapp-1-A0-9")
        );
        assert_eq!(app_token(&json!("xoxp-1")), None);
        assert_eq!(app_token(&json!("xapp-")), None);
    }

    #[test]
    fn a_reply_is_one_to_ten_thousand_code_points_once_trimmed() {
        assert_eq!(reply_text(&json!("  hi \n")).as_deref(), Some("hi"));
        assert_eq!(reply_text(&json!("   ")), None);
        assert_eq!(reply_text(&json!("")), None);
        assert_eq!(reply_text(&json!(7)), None);
        assert!(reply_text(&json!("é".repeat(10_000))).is_some());
        assert!(reply_text(&json!("é".repeat(10_001))).is_none());
        assert!(reply_text(&json!(format!("  {}  ", "a".repeat(10_000)))).is_some());
    }

    #[test]
    fn dm_id_takes_an_id_or_a_slack_link() {
        let d = "D0123456789";
        assert_eq!(dm_id(&json!(d)).as_deref(), Some(d));
        assert_eq!(dm_id(&json!(format!("  {d}\n"))).as_deref(), Some(d));
        assert_eq!(
            dm_id(&json!(format!(
                "https://team.slack.com/archives/{d}/p1767000000000100"
            )))
            .as_deref(),
            Some(d)
        );
        // The first path part that is a DM wins; the scheme and host case are folded.
        assert_eq!(
            dm_id(&json!(format!(
                "HTTPS://Team.Slack.COM/archives/C0123456789/D1111111111/{d}"
            )))
            .as_deref(),
            Some("D1111111111")
        );
        assert_eq!(
            dm_id(&json!(format!("https://user:pw@team.slack.com:443/x/{d}"))).as_deref(),
            Some(d)
        );
        for bad in [
            json!("https://evil.example.com/archives/D0123456789"),
            json!("https://slack.com/archives/D0123456789"),
            json!("https://notslack.com/archives/D0123456789"),
            json!("http://team.slack.com/archives/D0123456789"),
            json!("https://team.slack.com.evil.com/archives/D0123456789"),
            json!("https://evil.com#@team.slack.com/archives/D0123456789"),
            json!("https://team.slack.com/archives/C0123456789"),
            json!("C0123456789"),
            json!("https://team.slack.com/archives/D0123456789x"),
            json!("team.slack.com/archives/D0123456789"),
            json!(""),
            json!(null),
            json!(12),
        ] {
            assert_eq!(dm_id(&bad), None, "{bad}");
        }
    }

    #[test]
    fn urlsplit_reads_links_as_python_does() {
        let link = Split::of("  HTTPS://User@Team.Slack.com:8080/a/b?x=1&y=2#frag");
        assert_eq!(link.scheme, "https");
        assert_eq!(link.netloc, "User@Team.Slack.com:8080");
        assert_eq!(link.hostname().as_deref(), Some("team.slack.com"));
        assert_eq!(
            (link.path.as_str(), link.query.as_str()),
            ("/a/b", "x=1&y=2")
        );
        assert_eq!(link.fragment, "frag");
        // Tabs and newlines inside a link are dropped before parsing.
        assert_eq!(Split::of("ht\ntps://a.slack.com/p").scheme, "https");
        assert_eq!(Split::of("/just/a/path").scheme, "");
        assert_eq!(Split::of("https:///path").hostname(), None);
        assert_eq!(
            Split::of("https://[::1]:80/x").hostname().as_deref(),
            Some("::1")
        );
    }

    #[test]
    fn query_values_follow_parse_qs() {
        assert_eq!(query_values("a=1&a=2&b=3", "a"), ["1", "2"]);
        assert_eq!(query_values("a=&a", "a"), Vec::<String>::new());
        assert_eq!(query_values("a=x+y%20z%2", "a"), ["x y z%2"]);
        assert_eq!(query_values("a%62=1", "ab"), ["1"]);
        assert_eq!(query_values("", "a"), Vec::<String>::new());
    }

    const ROOT: &str = "1767000000.000100";
    const CHANNEL: &str = "D0123456789";

    fn permalink(extra: &str) -> String {
        format!("https://team.slack.com/archives/{CHANNEL}/p1767000000000100{extra}")
    }

    fn open(link: &str, returned: &str) -> Result<Value, SlackError> {
        composer(
            Some(&json!(link)),
            Some(&json!(returned)),
            CHANNEL,
            "T1",
            ROOT,
        )
    }

    #[test]
    fn the_permalink_becomes_the_composer_link() {
        let target = json!({
            "url": format!("https://team.slack.com/messages/{CHANNEL}/p1767000000000100?thread_ts={ROOT}"),
            "team": "T1", "channel": CHANNEL, "root": ROOT,
        });
        assert_eq!(open(&permalink(""), CHANNEL).unwrap(), target);
        // The thread and conversation Slack adds are fine when they name this thread.
        let extra = format!("?thread_ts={ROOT}&cid={CHANNEL}");
        assert_eq!(open(&permalink(&extra), CHANNEL).unwrap(), target);
        assert_eq!(
            open(&permalink("?other=1&thread_ts="), CHANNEL).unwrap(),
            target
        );
    }

    #[test]
    fn every_way_the_permalink_could_be_wrong_is_refused() {
        let refused = SlackError::conflict(BAD_LINK);
        let valid = permalink("");
        for bad in [
            permalink("?thread_ts=1767000000.000200"),
            permalink(&format!("?thread_ts={ROOT}&thread_ts={ROOT}")),
            permalink("?cid=D9999999999"),
            permalink("#frag"),
            valid.replace("https", "http"),
            valid.replace("team.slack.com", "team.slack.com:8443"),
            valid.replace("team.slack.com", "me@team.slack.com"),
            valid.replace("team.slack.com", "Team.slack.com"),
            valid.replace("team.slack.com", "evil.example.com"),
            valid.replace("team.slack.com", "slack.com"),
            valid.replace("archives", "client"),
            valid.replace("p1767000000000100", "p1767000000000200"),
            valid.replace(CHANNEL, "D9999999999"),
            valid.replace("/archives/", "//archives/"),
            format!("{valid}/"),
            String::new(),
        ] {
            assert_eq!(open(&bad, CHANNEL), Err(refused.clone()), "{bad}");
        }
        // Slack's `channel` must be this DM.
        assert_eq!(open(&valid, "D9999999999"), Err(refused.clone()));
        let missing = composer(Some(&json!(valid)), None, CHANNEL, "T1", ROOT);
        assert_eq!(missing, Err(refused.clone()));
        // A missing, null or falsy permalink reads as empty; any other kind of value is a
        // Python exception, which the routes turn into the connector's 502.
        for empty in [None, Some(json!(null)), Some(json!(0)), Some(json!([]))] {
            let got = composer(empty.as_ref(), Some(&json!(CHANNEL)), CHANNEL, "T1", ROOT);
            assert_eq!(got, Err(refused.clone()));
        }
        for odd in [json!(5), json!(["x"]), json!({"a": 1}), json!(true)] {
            let got = composer(Some(&odd), Some(&json!(CHANNEL)), CHANNEL, "T1", ROOT);
            assert_eq!(got, Err(SlackError::connector()), "{odd}");
        }
    }

    #[test]
    fn timestamps_are_formatted_from_the_digits() {
        assert_eq!(
            timestamp("1767175200.846839").as_deref(),
            Some("2025-12-31T10:00:00.846839+00:00")
        );
        assert_eq!(
            timestamp("1767175200.000000").as_deref(),
            Some("2025-12-31T10:00:00+00:00")
        );
        assert_eq!(
            timestamp("0.000001").as_deref(),
            Some("1970-01-01T00:00:00.000001+00:00")
        );
        assert_eq!(
            timestamp("951782400.500000").as_deref(),
            Some("2000-02-29T00:00:00.500000+00:00")
        );
        assert_eq!(
            timestamp("253402300799.999999").as_deref(),
            Some("9999-12-31T23:59:59.999999+00:00")
        );
        // Past year 9999 Python raises and the row is dropped.
        assert_eq!(timestamp("253402300800.000000"), None);
        assert_eq!(timestamp("not a ts"), None);
    }

    #[test]
    fn a_row_has_the_windows_fields() {
        let message = json!({"ts": "1767175200.846839", "text": "  hello \n", "user": "U1"});
        assert_eq!(
            row(&message, actor()).unwrap(),
            json!({"id": "1767175200.846839", "text": "hello", "self": true,
                   "timestamp": "2025-12-31T10:00:00.846839+00:00", "appSent": false})
        );
        let theirs = json!({"ts": "1767175200.000000", "user": "U2", "bot_id": "B1"});
        assert_eq!(
            row(&theirs, actor()).unwrap(),
            json!({"id": "1767175200.000000", "text": "", "self": false,
                   "timestamp": "2025-12-31T10:00:00+00:00", "appSent": true})
        );
        // A bot or app id of any truthy kind marks the message as sent by an app.
        for sent in [json!({"app_id": "A1"}), json!({"bot_id": 7})] {
            let mut message = json!({"ts": "1767175200.000000"});
            message
                .as_object_mut()
                .unwrap()
                .extend(sent.as_object().unwrap().clone());
            assert_eq!(row(&message, actor()).unwrap()["appSent"], true);
        }
        for empty in [json!({"app_id": ""}), json!({"bot_id": null, "app_id": 0})] {
            let mut message = json!({"ts": "1767175200.000000"});
            message
                .as_object_mut()
                .unwrap()
                .extend(empty.as_object().unwrap().clone());
            assert_eq!(row(&message, actor()).unwrap()["appSent"], false);
        }
        // Text that is not a string is empty; a user that is not the actor is not "self".
        let odd = json!({"ts": "1767175200.000000", "text": 5, "user": 1});
        assert_eq!(row(&odd, actor()).unwrap()["text"], "");
        assert_eq!(row(&odd, actor()).unwrap()["self"], false);
    }

    #[test]
    fn a_message_without_a_valid_ts_is_no_row() {
        for bad in [
            json!({}),
            json!({"ts": null}),
            json!({"ts": 1767175200.5}),
            json!({"ts": "1767175200"}),
            json!({"ts": "1767175200.84683"}),
            json!({"ts": "253402300800.000000"}),
            json!("text"),
            json!(null),
        ] {
            assert_eq!(row(&bad, actor()), None, "{bad}");
        }
    }

    #[test]
    fn files_become_attachment_names() {
        let message = json!({"ts": "1767175200.000000", "text": "see", "files": [
            {"title": "Plan", "name": "plan.pdf"},
            {"title": "", "name": "notes.txt"},
            {"name": "raw.bin"},
            {"title": 7, "name": "ignored.txt"},
            {"title": null, "name": ""},
            {"title": ""},
            "not a file",
            null,
        ]});
        let item = row(&message, actor()).unwrap();
        assert_eq!(
            item["attachmentNames"],
            json!(["Plan", "notes.txt", "raw.bin"])
        );
        assert_eq!(item["text"], "see");
        // The key is absent, not empty, when no file has a usable name.
        for files in [
            json!([]),
            json!(null),
            json!([{"title": 1}]),
            json!("x"),
            json!({}),
        ] {
            let message = json!({"ts": "1767175200.000000", "files": files});
            assert!(row(&message, actor())
                .unwrap()
                .get("attachmentNames")
                .is_none());
        }
    }

    #[test]
    fn the_thread_list_keeps_roots_and_standalone_messages() {
        let root = "1767175200.000100";
        let page = json!({
            "messages": [
                {"ts": root, "text": "Root", "user": "U1", "thread_ts": root,
                 "reply_count": 3, "latest_reply": "1767175300.000200"},
                {"ts": "1767175201.000100", "text": "Alone", "user": "U2"},
                {"ts": "1767175202.000100", "thread_ts": "", "reply_count": null},
                {"ts": "1767175203.000100", "thread_ts": null},
                {"ts": "1767175204.000100", "thread_ts": root, "text": "broadcast reply"},
                {"ts": "bad", "text": "no row"},
                "not an object",
                {"ts": "1767175205.000100", "thread_ts": root, "latest_reply": "x"},
            ],
            "response_metadata": {"next_cursor": "abc="},
        });
        let got = threads(&page, "U1");
        let list = got["threads"].as_array().unwrap();
        let ids: Vec<&str> = list.iter().map(|t| t["id"].as_str().unwrap()).collect();
        assert_eq!(
            ids,
            [
                root,
                "1767175201.000100",
                "1767175202.000100",
                "1767175203.000100"
            ]
        );
        assert_eq!(list[0]["replies"], 3);
        assert_eq!(list[0]["lastReply"], "1767175300.000200");
        assert_eq!(list[0]["self"], true);
        // No reply count reads 0; a null one is passed through as it came; the last reply
        // falls back to the message itself.
        assert_eq!(list[1]["replies"], 0);
        assert_eq!(list[1]["lastReply"], "1767175201.000100");
        assert_eq!(list[2]["replies"], json!(null));
        assert_eq!(got["next"], "abc=");
    }

    #[test]
    fn a_threads_title_comes_from_the_assistant_thread() {
        let page = json!({"messages": [
            {"ts": "1767175200.000100", "assistant_app_thread": {"title": "  Plan the week \n"}},
            {"ts": "1767175201.000100", "assistant_app_thread": {"title": "   "}},
            {"ts": "1767175202.000100", "assistant_app_thread": {"title": 4}},
            {"ts": "1767175203.000100", "assistant_app_thread": "x"},
            {"ts": "1767175204.000100"},
        ]});
        let list = threads(&page, "U1")["threads"].clone();
        assert_eq!(list[0]["title"], "Plan the week");
        for at in 1..5 {
            assert!(list[at].get("title").is_none(), "{at}");
        }
        assert_eq!(threads(&page, "U1")["next"], "");
    }

    #[test]
    fn replies_drop_invalid_rows_and_report_the_next_cursor() {
        let page = json!({
            "messages": [
                {"ts": "1767175200.000100", "text": "a"},
                {"ts": "nope"},
                7,
                {"ts": "1767175201.000100", "text": "b", "user": "U1", "thread_ts": "1767175200.000100"},
            ],
            "response_metadata": {"next_cursor": ""},
        });
        let got = replies(&page, "U1");
        assert_eq!(got["messages"].as_array().unwrap().len(), 2);
        assert_eq!(got["messages"][1]["self"], true);
        assert_eq!(got["next"], "");
        assert_eq!(
            replies(&json!({"ok": true}), "U1"),
            json!({"messages": [], "next": ""})
        );
        assert_eq!(
            replies(
                &json!({"messages": null, "response_metadata": {"next_cursor": "c"}}),
                "U1"
            ),
            json!({"messages": [], "next": "c"})
        );
    }

    #[test]
    fn slack_errors_have_the_windows_texts() {
        let cases = [
            (
                "invalid_auth",
                "Slack rejected this token. Check which token you copied.",
            ),
            ("not_authed", "Slack requires authorization."),
            (
                "token_revoked",
                "The Slack token was revoked. Reconnect in Clovy.",
            ),
            (
                "missing_scope",
                "Install Clovy Instinct with the user permissions in the manifest.",
            ),
            (
                "channel_not_found",
                "This Slack account cannot open the specified direct message.",
            ),
            ("thread_not_found", "Slack could not find that thread."),
            (
                "not_in_channel",
                "This Slack account is not a member of the direct message.",
            ),
            (
                "ratelimited",
                "Slack declined this request. Check the chat before retrying.",
            ),
            (
                "",
                "Slack declined this request. Check the chat before retrying.",
            ),
        ];
        for (code, text) in cases {
            let error = checked(json!({"ok": false, "error": code})).unwrap_err();
            assert_eq!(error, SlackError::new(409, text), "{code}");
        }
        let general = SlackError::new(
            409,
            "Slack declined this request. Check the chat before retrying.",
        );
        for answer in [
            json!({"ok": false}),
            json!({}),
            json!({"ok": 0, "error": 5}),
            json!({"ok": "", "error": ["invalid_auth"]}),
            json!([1]),
            json!("ok"),
            json!(null),
            json!(true),
        ] {
            assert_eq!(checked(answer.clone()), Err(general.clone()), "{answer}");
        }
        // Python takes any truthy `ok`.
        for ok in [
            json!({"ok": true}),
            json!({"ok": 1, "x": 2}),
            json!({"ok": "yes"}),
        ] {
            assert_eq!(checked(ok.clone()), Ok(ok));
        }
    }

    #[test]
    fn the_manifest_is_the_one_the_window_copies() {
        let manifest = manifest();
        assert_eq!(manifest["display_information"]["name"], "Clovy Instinct");
        assert_eq!(
            manifest["oauth_config"]["scopes"]["user"],
            json!(["im:read", "im:history", "chat:write"])
        );
        assert_eq!(manifest["settings"]["socket_mode_enabled"], true);
        assert_eq!(
            manifest["settings"]["event_subscriptions"]["user_events"],
            json!(["message.im"])
        );
    }
}
