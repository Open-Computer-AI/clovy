//! Cards (G9), the profile (G10), and the inspector and bot actions (G11).
//!
//! Ports `resolve_card`, `profile`, `inspector`, `toggle_routine`, `delete_routine`,
//! `delete_file`, `interrupt` and `set_voice` in `agent-hub/grok_nuncio.py`, with what the
//! grokbot CLI and the bridge worker did for them (`answer`/`approve`/`deny` in grokbot-core
//! 0.5.1 `governance-card-handlers.js`, `governance-resolutions.js`,
//! `governance-local-approvals.js`; `grok_profile.mjs`, `gateway-transport.js`,
//! `workforce-profile.js`; the worker's `grok.inspector` and friends in
//! `agent-hub/bridge_worker.mjs`). grokbot-core is MIT, Copyright (c) 2026 Nuncio.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::task::Poll;

use super::*;
use crate::grok::transcript::{js_truthy, py_truthy};

const NOT_WAITING: &str = "That card is no longer waiting for you.";
const TOO_LONG: &str = "That answer is too long. Shorten it and send it again.";
const OWNER_APP: &str = "Answer this one in Grok's app.";
const NOT_TAKEN: &str = "Grok did not take that answer. The card may have closed; check the chat.";
const NOT_CONFIRMED: &str = "Grok did not confirm the answer. Check the chat before trying again.";
const ANSWER_LIMIT: usize = 4000;
const CARD_TIMEOUT: Duration = Duration::from_secs(30);
const CARD_WINDOW: u64 = 50;

pub const SEND_PROFILE: &str = "Send a name or an avatar.";
const BAD_NAME: &str = "Use a name of 1 to 40 characters.";
const BAD_SHAPE: &str = "Unknown Grok avatar shape.";
const BAD_COLOR: &str = "Unknown Grok avatar color.";
const STALE: &str = "Grok accepted the change but does not show it yet. Try again in a moment.";
const NOT_UPDATED: &str = "Grok could not update this bot.";
const NO_ANSWER: &str = "Grok did not answer. Try again in a moment.";
const PROFILE_TTL: Duration = Duration::from_secs(120);
const PROFILE_TIMEOUT: Duration = Duration::from_secs(65);
const GATEWAY_CALL: Duration = Duration::from_secs(20);
const SANDBOX_TIMEOUT: Duration = Duration::from_secs(30);
const SHAPES: [&str; 8] = [
    "blob", "pebble", "squircle", "tablet", "wedge", "hex", "cloud", "teardrop",
];
const COLORS: [&str; 11] = [
    "brown", "red", "orange", "yellow", "green", "cyan", "blue", "violet", "magenta", "gray",
    "black",
];

const NO_ROUTINE: &str = "Could not update that routine.";
const NO_DELETE_ROUTINE: &str = "Could not delete that routine.";
const NO_DELETE_FILE: &str = "Could not delete that file.";
const NO_INTERRUPT: &str = "Could not interrupt Grok Bot.";
const ACTION_TIMEOUT: Duration = Duration::from_secs(12);
const SHORT_TIMEOUT: Duration = Duration::from_secs(10);

/// Runs every future at once on this task; the outputs in order.
pub(super) async fn all<'a, T>(
    mut futures: Vec<Pin<Box<dyn Future<Output = T> + Send + 'a>>>,
) -> Vec<T> {
    let mut done: Vec<Option<T>> = futures.iter().map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut pending = false;
        for (future, slot) in futures.iter_mut().zip(done.iter_mut()) {
            if slot.is_none() {
                match future.as_mut().poll(cx) {
                    Poll::Ready(value) => *slot = Some(value),
                    Poll::Pending => pending = true,
                }
            }
        }
        if pending {
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    })
    .await;
    done.into_iter().flatten().collect()
}

/// What a card answer asks of Grok.
enum Plan {
    Answer(String),
    Dismiss,
    /// approve, always or deny.
    Resolve(&'static str),
}

/// A Box gateway session: `EnsureSandBox`'s address and the headers it asks for.
pub struct Gateway {
    url: String,
    headers: Vec<(String, String)>,
    secrets: Vec<String>,
    /// Which `EnsureSandBox` this was, so a retry drops only the session it used.
    serial: u64,
}

/// `parseGatewaySession`.
fn gateway_session(reply: &Value, serial: u64) -> Option<Gateway> {
    let reply = reply.as_object()?;
    let url = reply
        .get("gatewayUrl")
        .and_then(Value::as_str)
        .filter(|url| url.starts_with("https://"))?;
    let optional = |key: &str| match reply.get(key) {
        None | Some(Value::Null) => Some(String::new()),
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => None,
    };
    let (token, network, port) = (
        optional("gatewayToken")?,
        optional("networkToken")?,
        optional("gatewayPortToken")?,
    );
    let url = url.trim_end_matches('/').to_string();
    let secrets = vec![token.clone(), network.clone(), port.clone(), url.clone()];
    let mut headers = Vec::new();
    if !network.is_empty() {
        if token.is_empty() {
            return None;
        }
        headers.push(("authorization".into(), format!("Bearer {token}")));
        headers.push(("x-anyrun-network-token".into(), network));
    } else {
        if port.is_empty() {
            return None;
        }
        if !token.is_empty() {
            headers.push(("authorization".into(), format!("Bearer {token}")));
        }
        headers.push(("x-anyrun-port-token".into(), port));
    }
    Some(Gateway {
        url,
        headers,
        secrets,
        serial,
    })
}

/// `gatewayProfile`: one bot's row of a `listAgents` reply (a list or `{agents}`).
fn gateway_profile(raw: &Value, agent: &str) -> Option<Map<String, Value>> {
    let rows = match raw {
        Value::Array(rows) => rows,
        Value::Object(o) => o.get("agents")?.as_array()?,
        _ => return None,
    };
    let row = rows.iter().filter_map(Value::as_object).find(|row| {
        row.get("id").and_then(Value::as_str) == Some(agent)
            || row.get("agentId").and_then(Value::as_str) == Some(agent)
    })?;
    let name = row
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())?;
    let mut profile = Map::new();
    profile.insert("name".into(), json!(name));
    profile.insert(
        "description".into(),
        json!(row.get("description").and_then(Value::as_str).unwrap_or("")),
    );
    for key in ["title", "avatarShape", "avatarColor"] {
        if let Some(Value::String(value)) = row.get(key) {
            profile.insert(key.into(), json!(value));
        }
    }
    Some(profile)
}

/// JavaScript's `String.prototype.trim` whitespace.
fn js_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

/// `profileChange`: the profile after Clovy's edit, None when nothing changes.
fn profile_change(
    current: &Map<String, Value>,
    edit: &Map<String, Value>,
) -> Result<Option<Map<String, Value>>, GrokError> {
    let now = |key: &str| current.get(key).and_then(Value::as_str);
    let mut change = Map::new();
    if let Some(name) = edit.get("name") {
        let clean = name
            .as_str()
            .unwrap_or("")
            .trim_matches(js_space)
            .split(js_space)
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if clean.is_empty() || clean.chars().count() > 40 || clean.chars().any(char::is_control) {
            return Err(refused(BAD_NAME));
        }
        if Some(clean.as_str()) != now("name") {
            change.insert("name".into(), json!(clean));
        }
    }
    for (key, allowed, bad) in [
        ("avatarShape", &SHAPES[..], BAD_SHAPE),
        ("avatarColor", &COLORS[..], BAD_COLOR),
    ] {
        let Some(value) = edit.get(key).and_then(Value::as_str) else {
            continue;
        };
        if Some(value) != now(key) {
            if !allowed.contains(&value) {
                return Err(refused(bad));
            }
            change.insert(key.into(), json!(value));
        }
    }
    if change.is_empty() {
        return Ok(None);
    }
    let mut next = current.clone();
    next.extend(change);
    Ok(Some(next))
}

/// `describe`: the reply for a profile.
fn describe(agent: &str, profile: &Map<String, Value>) -> Value {
    let text = |key: &str| profile.get(key).and_then(Value::as_str);
    json!({"name": text("name").unwrap_or(""),
           "avatarShape": text("avatarShape"),
           "avatarColor": text("avatarColor"),
           "profile": transcript::avatar(agent, text("avatarShape"), text("avatarColor"))})
}

/// The local tool approvals the Grok Bot Mac daemon checks before it runs a command:
/// `~/.grokbot/local-tool-approvals.json`, `{"approvals": [{id, action, target,
/// accountScope?}]}`. A file it cannot read is never rewritten.
struct Approvals<'a> {
    dir: &'a Path,
}

impl Approvals<'_> {
    fn path(&self) -> PathBuf {
        self.dir.join("local-tool-approvals.json")
    }

    fn rows(&self) -> Result<Vec<(String, Value)>, ()> {
        let text = match std::fs::read_to_string(self.path()) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(_) => return Err(()),
        };
        let parsed: Value = serde_json::from_str(&text).map_err(|_| ())?;
        let list = parsed
            .as_object()
            .and_then(|o| o.get("approvals"))
            .and_then(Value::as_array)
            .ok_or(())?;
        let mut rows: Vec<(String, Value)> = Vec::new();
        for row in list.iter().filter_map(Value::as_object) {
            let id = row
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty());
            let fields = row.get("action").is_some_and(Value::is_string)
                && row.get("target").is_some_and(Value::is_string);
            let (Some(id), true) = (id, fields) else {
                continue;
            };
            match rows.iter_mut().find(|(seen, _)| seen == id) {
                Some(slot) => slot.1 = Value::Object(row.clone()),
                None => rows.push((id.to_string(), Value::Object(row.clone()))),
            }
        }
        Ok(rows)
    }

    fn write(&self, rows: &[(String, Value)]) -> Result<(), ()> {
        let list: Vec<Value> = rows.iter().map(|(_, row)| row.clone()).collect();
        let text = serde_json::to_string_pretty(&json!({ "approvals": list })).map_err(|_| ())?;
        std::fs::create_dir_all(self.dir).map_err(|_| ())?;
        let temp = self.dir.join(format!(
            "local-tool-approvals.json.{}.tmp",
            std::process::id()
        ));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        use std::io::Write;
        let written = options
            .open(&temp)
            .and_then(|mut file| file.write_all(text.as_bytes()));
        written
            .and_then(|()| std::fs::rename(&temp, self.path()))
            .map_err(|_| {
                let _ = std::fs::remove_file(&temp);
            })
    }

    fn scope(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.dir.join("settings.json")).ok()?;
        let settings: Value = serde_json::from_str(&text).ok()?;
        settings
            .as_object()?
            .get("activeAccountScope")?
            .as_str()
            .map(String::from)
    }

    /// `recordLocalApproval`: the row as it was before, if any.
    fn record(&self, id: &str, action: &str, target: &str) -> Result<Option<Value>, ()> {
        let mut rows = self.rows()?;
        let mut entry = json!({"id": id, "action": action, "target": target});
        if let Some(scope) = self.scope().filter(|scope| !scope.is_empty()) {
            entry["accountScope"] = json!(scope);
        }
        let previous = match rows.iter_mut().find(|(seen, _)| seen == id) {
            Some(slot) => Some(std::mem::replace(&mut slot.1, entry)),
            None => {
                rows.push((id.to_string(), entry));
                None
            }
        };
        self.write(&rows)?;
        Ok(previous)
    }

    /// `undoLocalApproval`.
    fn undo(&self, id: &str, previous: Option<Value>) -> Result<(), ()> {
        let mut rows = self.rows()?;
        match previous {
            None => rows.retain(|(seen, _)| seen != id),
            Some(row) => match rows.iter_mut().find(|(seen, _)| seen == id) {
                Some(slot) => slot.1 = row,
                None => rows.push((id.to_string(), row)),
            },
        }
        self.write(&rows)
    }
}

/// An `auto-review-approval` only the owner may allow: a phone call or a bot share.
fn owner_only_review(message: &Map<String, Value>) -> bool {
    let approval = message.get("approval").and_then(Value::as_object);
    let copy_kind = approval
        .and_then(|a| a.get("summaryCopy"))
        .and_then(Value::as_object)
        .and_then(|c| c.get("kind"))
        .and_then(Value::as_str);
    let surface = approval
        .and_then(|a| a.get("surface"))
        .and_then(Value::as_str);
    copy_kind == Some("phone_call") || surface == Some("bot_share")
}

/// `pickArr`: the value if a list, else its first list under `keys`.
fn pick(raw: &Option<Value>, keys: &[&str], most: usize) -> Value {
    let list = match raw {
        Some(Value::Array(list)) => Some(list),
        Some(Value::Object(o)) => keys.iter().find_map(|key| o.get(*key)?.as_array()),
        _ => None,
    };
    Value::Array(list.into_iter().flatten().take(most).cloned().collect())
}

/// `a || b || fallback`, as JavaScript reads it.
fn either(values: &[Option<&Value>], fallback: Value) -> Value {
    values
        .iter()
        .find(|value| js_truthy(**value))
        .and_then(|value| value.cloned())
        .unwrap_or(fallback)
}

/// `Number(value)` as JSON: an integer when it is one, null for NaN.
fn number(value: Value) -> Value {
    match files::js_number(Some(&value)) {
        Some(n) if n.is_finite() && n.fract() == 0.0 && n.abs() < 9.0e15 => json!(n as i64),
        Some(n) if n.is_finite() => json!(n),
        _ => Value::Null,
    }
}

fn file_row(section: &str, f: &Map<String, Value>, name: &str, mime: &str) -> Value {
    let g = |key: &str| f.get(key);
    json!({"section": section,
           "name": either(&[g("name"), g("path")], json!(name)),
           "path": either(&[g("path"), g("name")], json!("")),
           "sizeBytes": number(either(&[g("sizeBytes"), g("size")], json!(0))),
           "mimeType": either(&[g("mimeType"), g("contentType")], json!(mime)),
           "updatedAt": either(&[g("updatedAt"), g("createdAt")], Value::Null)})
}

/// The worker's fallback routine row, from `automations[].recordJson`.
fn routine(row: &Value) -> Option<Value> {
    let row = row.as_object()?;
    let record_json = either(&[row.get("recordJson")], json!("{}"));
    let record: Value = match record_json {
        Value::String(text) => serde_json::from_str(&text).unwrap_or(json!({})),
        _ => json!({}),
    };
    if record.is_null() {
        return None;
    }
    let r = |key: &str| record.get(key);
    let trigger = record.get("trigger");
    let trigger_of = |key: &str| trigger.and_then(|t| t.get(key));
    Some(json!({
        "automationId": either(&[row.get("automationId")], json!("")),
        "id": either(&[r("id")], json!("")),
        "name": either(&[r("name")], json!("Untitled routine")),
        "prompt": either(&[r("prompt")], json!("")),
        "trigger": either(&[trigger_of("type")], json!("")),
        "schedule": either(&[r("schedule"), trigger_of("schedule"), r("triggerDescription")], json!("")),
        "enabled": r("isEnabled") == Some(&Value::Bool(true)),
        "nextRunAt": either(&[r("nextRunAt")], Value::Null),
    }))
}

impl Grok {
    // Cards (G9).

    /// `resolve_card`: answers, dismisses, approves or denies one open card the way the
    /// grokbot CLI did, with the bot's own account.
    pub async fn resolve_card(
        &self,
        route: &str,
        entry: &str,
        action: &str,
        value: Option<&str>,
    ) -> Result<Value, GrokError> {
        let (agent, account) = self.target(route)?;
        let row = self.known_row(&agent, entry);
        let ask = row
            .filter(|row| py_truthy(row.get("open")))
            .and_then(|row| row.get("ask").cloned())
            .filter(|ask| py_truthy(Some(ask)));
        let Some(ask) = ask else {
            return Err(refused(NOT_WAITING));
        };
        let kind = ask.get("type").and_then(Value::as_str).unwrap_or("");
        let answer = value
            .map(transcript::strip)
            .filter(|value| !value.is_empty());
        let plan = match (kind, action, answer) {
            ("question", "answer", Some(answer)) => {
                if answer.chars().count() > ANSWER_LIMIT {
                    return Err(refused(TOO_LONG));
                }
                Plan::Answer(answer.into())
            }
            ("question", "dismiss", _) => Plan::Dismiss,
            ("approval", "approve", _) => Plan::Resolve("approve"),
            ("approval", "always", _) => Plan::Resolve("always"),
            ("approval", "deny", _) => Plan::Resolve("deny"),
            _ => return Err(refused(OWNER_APP)),
        };
        let answered = self.answer_card(&account, &agent, entry, plan);
        match tokio::time::timeout(CARD_TIMEOUT, answered).await {
            Ok(Ok(())) => Ok(json!({"ok": true})),
            Ok(Err(())) => Err(refused(NOT_TAKEN)),
            Err(_) => Err(refused(NOT_CONFIRMED)),
        }
    }

    /// What the CLI's `answer`, `approve` and `deny` did: read the last 50 rows again,
    /// find the open card by its id, check it, then resolve it.
    async fn answer_card(
        &self,
        account: &str,
        agent: &str,
        entry: &str,
        plan: Plan,
    ) -> Result<(), ()> {
        let page = self
            .call(
                account,
                "ListGrokBotTranscriptEntries",
                &json!({"agentId": agent, "sessionId": "", "limit": CARD_WINDOW}),
                &[],
                READ_TIMEOUT,
            )
            .await
            .map_err(|_| ())?;
        let rows = transcript::parse_entries(page.get("entries")).map_err(|_| ())?;
        let card = rows.iter().find(|row| {
            row.get("kind").and_then(Value::as_str) == Some("card")
                && row.get("open") == Some(&Value::Bool(true))
                && row.get("entryId").and_then(Value::as_str) == Some(entry)
        });
        let card_type = card
            .and_then(|card| card.get("cardType"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let empty = Map::new();
        let message = card
            .and_then(|card| card.get("message"))
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let (method, body) = match plan {
            Plan::Answer(_) | Plan::Dismiss if card_type != "widget" => return Err(()),
            Plan::Answer(answer) => {
                let rule = message
                    .get("widget")
                    .and_then(|widget| widget.get("ruleChange"))
                    .is_some_and(Value::is_object);
                if rule {
                    return Err(());
                }
                (
                    "RespondGrokBotWidget",
                    json!({"agentId": agent, "entryId": entry, "value": answer}),
                )
            }
            Plan::Dismiss => (
                "DismissGrokBotWidget",
                json!({"agentId": agent, "entryId": entry}),
            ),
            Plan::Resolve(verb) => {
                return self
                    .resolve_approval(account, agent, entry, card_type, message, verb)
                    .await;
            }
        };
        let raw = self
            .call(account, method, &body, &[], READ_TIMEOUT)
            .await
            .map_err(|_| ())?;
        (raw.get("accepted") == Some(&Value::Bool(true)))
            .then_some(())
            .ok_or(())
    }

    /// `resolveCard` with `planResolution`: an auto-review approval or a local tool
    /// permission, the latter first written where the Mac daemon looks.
    async fn resolve_approval(
        &self,
        account: &str,
        agent: &str,
        entry: &str,
        card_type: &str,
        message: &Map<String, Value>,
        verb: &str,
    ) -> Result<(), ()> {
        let child = |key: &str, field: &str| -> String {
            message
                .get(key)
                .and_then(|child| child.get(field))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let choice = match verb {
            "deny" => "deny",
            "always" => "always",
            _ => "once",
        };
        let mut local = None;
        let (method, body) = match card_type {
            "auto-review-approval" => {
                if verb != "deny" && owner_only_review(message) {
                    return Err(());
                }
                let resolution = match choice {
                    "once" => "GROK_BOT_AUTO_REVIEW_APPROVAL_RESOLUTION_APPROVED",
                    "always" => "GROK_BOT_AUTO_REVIEW_APPROVAL_RESOLUTION_ALWAYS",
                    _ => "GROK_BOT_AUTO_REVIEW_APPROVAL_RESOLUTION_DENIED",
                };
                (
                    "ResolveGrokBotAutoReviewApproval",
                    json!({"agentId": agent, "requestId": child("approval", "requestId"),
                           "resolution": resolution, "approvalPlatform": "desktop"}),
                )
            }
            "local-tool-permission" => {
                let request = child("ask", "requestId");
                let resolution = match choice {
                    "once" => 1,
                    "deny" => 2,
                    _ => 3,
                };
                if choice != "deny" {
                    local = Some((
                        request.clone(),
                        child("ask", "action"),
                        child("ask", "target"),
                    ));
                }
                (
                    "ResolveGrokBotLocalToolPermission",
                    json!({"agentId": agent, "entryId": entry, "requestId": request,
                           "resolution": resolution}),
                )
            }
            _ => return Err(()),
        };
        let dir = self.config.home.join(".grokbot");
        let approvals = Approvals { dir: &dir };
        let recorded = match &local {
            Some((id, action, target)) => Some(approvals.record(id, action, target)?),
            None => None,
        };
        let resolved = self
            .call(account, method, &body, &[], READ_TIMEOUT)
            .await
            .ok()
            .is_some_and(|raw| raw.get("dispatched") == Some(&Value::Bool(true)));
        if resolved {
            return Ok(());
        }
        if let (Some((id, ..)), Some(previous)) = (&local, recorded) {
            let _ = approvals.undo(id, previous);
        }
        Err(())
    }

    // The profile (G10).

    /// `profile`: a bot's name and picture, read (cached two minutes) or changed through
    /// its Box gateway's `updateAgent`.
    pub async fn profile(
        &self,
        route: &str,
        change: Option<&Map<String, Value>>,
    ) -> Result<Value, GrokError> {
        let (agent, account) = self.target(route)?;
        if change.is_none() {
            let state = lock(&self.state);
            if let Some((at, cached)) = state.profiles.get(&agent) {
                if at.elapsed() < PROFILE_TTL {
                    return Ok(cached.clone());
                }
            }
        }
        let mut edit = Map::new();
        if let Some(change) = change {
            for key in ["name", "avatarShape", "avatarColor"] {
                match change.get(key) {
                    None | Some(Value::Null) => {}
                    Some(value) => {
                        edit.insert(key.into(), value.clone());
                    }
                }
            }
            if edit.is_empty() || !edit.values().all(Value::is_string) {
                return Err(refused(SEND_PROFILE));
            }
        }
        let work = self.edit_profile(&account, &agent, &edit);
        let payload = match tokio::time::timeout(PROFILE_TIMEOUT, work).await {
            Ok(result) => result?,
            Err(_) => return Err(refused(NO_ANSWER)),
        };
        let mut state = lock(&self.state);
        let name = payload["name"].as_str().unwrap_or("").to_string();
        if let Some(bot) = state.bots.iter_mut().find(|(id, _)| id == &agent) {
            bot.1 = name;
            let profile = payload["profile"].clone();
            self.publish(&mut state, &agent, [("profile", profile)]);
        }
        state
            .profiles
            .insert(agent.clone(), (Instant::now(), payload.clone()));
        Ok(payload)
    }

    async fn edit_profile(
        &self,
        account: &str,
        agent: &str,
        edit: &Map<String, Value>,
    ) -> Result<Value, GrokError> {
        let failed = |_| refused(NOT_UPDATED);
        let listed = self
            .gateway(account, "listAgents", &json!({}))
            .await
            .map_err(failed)?;
        let current = gateway_profile(&listed, agent).ok_or_else(|| refused(NOT_UPDATED))?;
        let next = if edit.is_empty() {
            None
        } else {
            profile_change(&current, edit)?
        };
        let Some(next) = next else {
            return Ok(describe(agent, &current));
        };
        self.gateway(
            account,
            "updateAgent",
            &json!({"id": agent, "profile": next}),
        )
        .await
        .map_err(failed)?;
        let listed = self
            .gateway(account, "listAgents", &json!({}))
            .await
            .map_err(failed)?;
        let saved = gateway_profile(&listed, agent).ok_or_else(|| refused(NOT_UPDATED))?;
        let same = ["name", "avatarShape", "avatarColor"]
            .iter()
            .all(|key| saved.get(*key) == next.get(*key));
        if !same {
            return Err(refused(STALE));
        }
        Ok(describe(agent, &saved))
    }

    /// One call to the account's Box gateway, opening a session with `EnsureSandBox`
    /// first; a refused session is opened again once.
    async fn gateway(&self, account: &str, method: &str, body: &Value) -> Result<Value, Failure> {
        let mut retried = false;
        loop {
            let (url, headers, secrets, serial) = {
                let mut sessions = self.gateways.lock().await;
                if !sessions.contains_key(account) {
                    let reply = self
                        .call(account, "EnsureSandBox", &json!({}), &[], SANDBOX_TIMEOUT)
                        .await?;
                    static SERIAL: AtomicU64 = AtomicU64::new(0);
                    let serial = SERIAL.fetch_add(1, Ordering::SeqCst);
                    let session = gateway_session(&reply, serial).ok_or(Failure::BadPayload)?;
                    sessions.insert(account.into(), session);
                }
                let session = &sessions[account];
                (
                    session.url.clone(),
                    session.headers.clone(),
                    session.secrets.clone(),
                    session.serial,
                )
            };
            let target = match reqwest::Url::parse(&format!("{url}/api/{method}")) {
                Ok(target) => self.relayed(&target, false),
                Err(_) => return Err(Failure::BadPayload),
            };
            let secrets: Vec<&str> = secrets.iter().map(String::as_str).collect();
            let answer = self
                .wire
                .post(&target, method, &headers, body, GATEWAY_CALL, &secrets)
                .await;
            match answer {
                Err(error) if error.kind == Kind::Auth && !retried => {
                    retried = true;
                    let mut sessions = self.gateways.lock().await;
                    if sessions.get(account).is_some_and(|s| s.serial == serial) {
                        sessions.remove(account);
                    }
                }
                other => return Ok(other?),
            }
        }
    }

    // The inspector and bot actions (G11).

    /// `grok.inspector`: fifteen reads at once; each that fails is left empty.
    pub async fn inspector(&self, route: &str) -> Result<Value, GrokError> {
        let (agent, account) = self.target(route)?;
        let reads: [(&str, bool, Duration); 15] = [
            ("ListGrokBotAgentAutomations", true, ACTION_TIMEOUT),
            ("ListGrokBotAgentFiles", true, ACTION_TIMEOUT),
            ("ListGrokBotUserStoreFiles", true, ACTION_TIMEOUT),
            ("ListGrokBotLibraryDocs", true, SHORT_TIMEOUT),
            ("ListGrokBotUserComputers", false, SHORT_TIMEOUT),
            ("GetGrokBotUserRuntimeSettings", false, SHORT_TIMEOUT),
            ("GetGrokBotAgentAnalytics", true, SHORT_TIMEOUT),
            ("ListGrokBotAgentTasks", true, SHORT_TIMEOUT),
            ("ListGrokBotAgentTodos", true, SHORT_TIMEOUT),
            ("ListGrokBotAgentSkills", true, SHORT_TIMEOUT),
            ("GetGrokBotAgentPlugins", true, SHORT_TIMEOUT),
            ("ListGrokBotUserBotMemories", true, SHORT_TIMEOUT),
            ("ListGrokBotAgentMeetings", true, SHORT_TIMEOUT),
            ("ListGrokBotSubagents", true, SHORT_TIMEOUT),
            ("ListGrokBotEmailInboxes", true, SHORT_TIMEOUT),
        ];
        let (agent, account) = (&agent, &account);
        let futures = reads
            .iter()
            .map(|&(method, by_agent, timeout)| {
                let body = if by_agent {
                    json!({ "agentId": agent })
                } else {
                    json!({})
                };
                Box::pin(async move { self.call(account, method, &body, &[], timeout).await.ok() })
                    as Pin<Box<dyn Future<Output = Option<Value>> + Send + '_>>
            })
            .collect();
        let got = all(futures).await;
        let [routines, team, user, docs, computers, settings, analytics, tasks, todos, skills, plugins, memories, meetings, subagents, emails] =
            <[Option<Value>; 15]>::try_from(got)
                .map_err(|_| refused("Could not load Grok Bot details."))?;
        let routines: Vec<Value> = match routines
            .as_ref()
            .and_then(|r| r.get("automations"))
            .and_then(Value::as_array)
        {
            Some(rows) => rows
                .iter()
                .map(routine)
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| refused("Could not load Grok Bot details."))?,
            None => Vec::new(),
        };
        let mut files = Vec::new();
        let list = |raw: &Option<Value>, keys: &[&str]| -> Vec<Value> {
            match raw {
                Some(Value::Array(list)) if keys.is_empty() => list.clone(),
                Some(Value::Object(o)) => keys
                    .iter()
                    .find_map(|key| o.get(*key)?.as_array().cloned())
                    .unwrap_or_default(),
                _ => Vec::new(),
            }
        };
        let empty = Map::new();
        for f in list(&team, &["files"]) {
            files.push(file_row(
                "team",
                f.as_object().unwrap_or(&empty),
                "File",
                "",
            ));
        }
        let user_list = match &user {
            Some(Value::Array(list)) => list.clone(),
            other => list(other, &["files"]),
        };
        for f in user_list {
            files.push(file_row(
                "only-you",
                f.as_object().unwrap_or(&empty),
                "File",
                "",
            ));
        }
        for d in list(&docs, &["docs", "documents"]) {
            let d = d.as_object().unwrap_or(&empty);
            let g = |key: &str| d.get(key);
            files.push(json!({"section": "team",
                "name": either(&[g("title"), g("name")], json!("Document")),
                "path": either(&[g("path"), g("id")], json!("")),
                "sizeBytes": number(either(&[g("sizeBytes")], json!(0))),
                "mimeType": either(&[g("mimeType")], json!("text/markdown")),
                "updatedAt": either(&[g("updatedAt"), g("createdAt")], Value::Null)}));
        }
        let object = |raw: Option<Value>| match raw {
            Some(value @ (Value::Object(_) | Value::Array(_))) => value,
            _ => json!({}),
        };
        Ok(json!({
            "routines": routines,
            "files": files,
            "computers": pick(&computers, &["computers", "sandboxes"], usize::MAX),
            "tasks": pick(&tasks, &["tasks", "items"], 25),
            "todos": pick(&todos, &["todos", "items"], 25),
            "skills": pick(&skills, &["skills", "workflows", "items"], 30),
            "plugins": pick(&plugins, &["plugins", "items"], 30),
            "memories": pick(&memories, &["memories", "items"], 25),
            "meetings": pick(&meetings, &["meetings", "items"], 15),
            "subagents": pick(&subagents, &["subagents", "agents", "items"], 15),
            "emails": pick(&emails, &["inboxes", "emailInboxes", "items"], 10),
            "settings": object(settings),
            "analytics": object(analytics),
        }))
    }

    /// One action on a bot: its reply, or `fallback` as the window's text.
    async fn act(
        &self,
        route: &str,
        method: &str,
        body: impl FnOnce(&str) -> Value,
        timeout: Duration,
        fallback: &str,
    ) -> Result<Value, GrokError> {
        let (agent, account) = self.target(route)?;
        self.call(&account, method, &body(&agent), &[], timeout)
            .await
            .map_err(|_| refused(fallback))
    }

    pub async fn toggle_routine(
        &self,
        route: &str,
        automation: &str,
        enabled: bool,
    ) -> Result<Value, GrokError> {
        let body = |agent: &str| json!({"agentId": agent, "automationId": automation, "isEnabled": enabled});
        self.act(
            route,
            "SetGrokBotAgentAutomationEnabled",
            body,
            ACTION_TIMEOUT,
            NO_ROUTINE,
        )
        .await?;
        Ok(json!({"ok": true, "enabled": enabled, "routines": []}))
    }

    pub async fn delete_routine(&self, route: &str, automation: &str) -> Result<Value, GrokError> {
        let body = |agent: &str| json!({"agentId": agent, "automationId": automation});
        self.act(
            route,
            "DeleteGrokBotAgentAutomation",
            body,
            ACTION_TIMEOUT,
            NO_DELETE_ROUTINE,
        )
        .await?;
        Ok(json!({"deleted": true}))
    }

    pub async fn delete_file(
        &self,
        route: &str,
        section: &str,
        name: &str,
        path: &str,
    ) -> Result<Value, GrokError> {
        let (method, key, value) = if section == "team" {
            ("DeleteGrokBotAgentFile", "name", name)
        } else {
            let path = if path.is_empty() { name } else { path };
            ("DeleteGrokBotUserStoreFile", "path", path)
        };
        let body = |agent: &str| json!({"agentId": agent, key: value});
        self.act(route, method, body, ACTION_TIMEOUT, NO_DELETE_FILE)
            .await?;
        Ok(json!({"deleted": true}))
    }

    pub async fn interrupt(&self, route: &str) -> Result<Value, GrokError> {
        let body = |agent: &str| json!({"agentId": agent, "reason": "user_interrupt"});
        self.act(
            route,
            "InterruptGrokBotAgentRun",
            body,
            SHORT_TIMEOUT,
            NO_INTERRUPT,
        )
        .await?;
        Ok(json!({"interrupted": true}))
    }

    /// `set_voice`: kept on Grok's server when it can be, and only in Clovy otherwise.
    pub async fn set_voice(&self, route: &str, voice: &str) -> Result<Value, GrokError> {
        let (agent, account) = self.target(route)?;
        let body = json!({"agentId": agent, "voice": voice});
        match self
            .call(&account, "SetGrokBotAgentVoice", &body, &[], SHORT_TIMEOUT)
            .await
        {
            Ok(_) => Ok(json!({"ok": true, "voice": voice})),
            Err(_) => Ok(json!({"ok": true, "voice": voice, "localOnly": true})),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use crate::dot::fake::{Reply, Seen};

    fn card(seq: u64, id: &str, message: Value) -> Value {
        row(seq, id, json!({"kind": "send-message", "message": message}))
    }

    fn cards() -> Vec<Value> {
        vec![
            card(
                2,
                "ask",
                json!({"type": "widget", "widget": {"question": "Which one?"}}),
            ),
            card(
                3,
                "rule",
                json!({"type": "widget", "widget": {"question": "Allow?", "ruleChange": {"x": 1}}}),
            ),
            card(
                4,
                "mac",
                json!({"type": "local-tool-permission",
                                   "ask": {"requestId": "req-1", "action": "Run ls", "target": "/tmp"}}),
            ),
            card(
                5,
                "call",
                json!({"type": "auto-review-approval",
                                    "approval": {"requestId": "r-2", "summaryCopy": {"kind": "phone_call"}}}),
            ),
            card(
                6,
                "review",
                json!({"type": "auto-review-approval",
                                      "approval": {"requestId": "r-3", "summary": "Send the email"}}),
            ),
        ]
    }

    fn backend(dispatched: bool) -> impl Fn(&Seen) -> Reply + Send + Sync {
        move |seen| match method(seen) {
            "ListGrokBotAgents" => agents(&[(MAIN, "Grok Bot")]),
            "ListGrokBotTranscriptEntries" => Reply::json(200, json!({"entries": cards()})),
            "RespondGrokBotWidget" | "DismissGrokBotWidget" => {
                Reply::json(200, json!({"accepted": true}))
            }
            "ResolveGrokBotLocalToolPermission" | "ResolveGrokBotAutoReviewApproval" => {
                Reply::json(200, json!({"dispatched": dispatched}))
            }
            "WatchGrokBotTranscripts" => hold(),
            _ => Reply::json(200, json!({})),
        }
    }

    fn calls(world: &World, name: &str) -> Vec<Value> {
        world
            .fake
            .seen()
            .iter()
            .filter(|s| method(s) == name)
            .map(|s| serde_json::from_str(&s.body).unwrap())
            .collect()
    }

    #[test]
    fn a_question_card_is_answered_or_dismissed_and_others_go_to_grok() {
        let world = world(&[], true, backend(true));
        let rt = runtime();
        probe(&rt, &world.grok);
        rt.block_on(world.grok.history("grok", "10")).unwrap();
        let grok = &world.grok;
        let ok = rt
            .block_on(grok.resolve_card("grok", "ask", "answer", Some("  The blue one ")))
            .unwrap();
        assert_eq!(ok, json!({"ok": true}));
        assert_eq!(
            calls(&world, "RespondGrokBotWidget"),
            vec![json!({"agentId": MAIN, "entryId": "ask", "value": "The blue one"})]
        );
        rt.block_on(grok.resolve_card("grok", "ask", "dismiss", None))
            .unwrap();
        assert_eq!(calls(&world, "DismissGrokBotWidget").len(), 1);
        let error = |entry: &str, action: &str, value: Option<&str>| {
            rt.block_on(grok.resolve_card("grok", entry, action, value))
                .unwrap_err()
                .0
        };
        assert_eq!(
            error("ask", "answer", Some("x".repeat(4001).as_str())),
            TOO_LONG
        );
        assert_eq!(error("ask", "answer", Some("   ")), OWNER_APP);
        assert_eq!(error("rule", "answer", Some("yes")), OWNER_APP);
        assert_eq!(error("call", "approve", None), OWNER_APP);
        assert_eq!(error("nothing", "answer", Some("yes")), NOT_WAITING);
    }

    #[test]
    fn a_mac_permission_is_written_where_the_daemon_reads_it() {
        let world = world(&[], true, backend(true));
        let rt = runtime();
        probe(&rt, &world.grok);
        let dir = world.dir.join("home/.grokbot");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("settings.json"),
            r#"{"activeAccountScope": "team-1"}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("local-tool-approvals.json"),
            r#"{"approvals": [{"id": "old", "action": "a", "target": "b"}]}"#,
        )
        .unwrap();
        rt.block_on(world.grok.history("grok", "10")).unwrap();
        rt.block_on(world.grok.resolve_card("grok", "mac", "always", None))
            .unwrap();
        assert_eq!(
            calls(&world, "ResolveGrokBotLocalToolPermission"),
            vec![json!({"agentId": MAIN, "entryId": "mac", "requestId": "req-1", "resolution": 3})]
        );
        let path = dir.join("local-tool-approvals.json");
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            saved,
            json!({"approvals": [{"id": "old", "action": "a", "target": "b"},
                                 {"id": "req-1", "action": "Run ls", "target": "/tmp", "accountScope": "team-1"}]})
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        rt.block_on(world.grok.resolve_card("grok", "review", "deny", None))
            .unwrap();
        assert_eq!(
            calls(&world, "ResolveGrokBotAutoReviewApproval"),
            vec![json!({"agentId": MAIN, "requestId": "r-3",
                        "resolution": "GROK_BOT_AUTO_REVIEW_APPROVAL_RESOLUTION_DENIED",
                        "approvalPlatform": "desktop"})]
        );
    }

    #[test]
    fn a_permission_grok_did_not_take_is_taken_back() {
        let world = world(&[], true, backend(false));
        let rt = runtime();
        probe(&rt, &world.grok);
        rt.block_on(world.grok.history("grok", "10")).unwrap();
        let error = rt
            .block_on(world.grok.resolve_card("grok", "mac", "approve", None))
            .unwrap_err();
        assert_eq!(error.0, NOT_TAKEN);
        let path = world.dir.join("home/.grokbot/local-tool-approvals.json");
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(saved, json!({"approvals": []}));
    }

    /// A Box gateway holding one bot's profile, refusing its first session once.
    fn gateway_backend() -> impl Fn(&Seen) -> Reply + Send + Sync {
        let profile = Arc::new(Mutex::new(json!({"id": MAIN, "name": "Grok Bot",
                                                  "avatarShape": "blob", "avatarColor": "blue"})));
        let refused = Arc::new(Mutex::new(false));
        move |seen| match method(seen) {
            "ListGrokBotAgents" => agents(&[(MAIN, "Grok Bot")]),
            "EnsureSandBox" => Reply::json(
                200,
                json!({"gatewayUrl": "https://gw.example.com/", "gatewayToken": "gt", "networkToken": "nt"}),
            ),
            "listAgents" => {
                let mut once = refused.lock().unwrap();
                if !*once {
                    *once = true;
                    return Reply::json(401, json!({}));
                }
                assert_eq!(seen.header("authorization"), Some("Bearer gt"));
                assert_eq!(seen.header("x-anyrun-network-token"), Some("nt"));
                Reply::json(200, json!({"agents": [profile.lock().unwrap().clone()]}))
            }
            "updateAgent" => {
                let body: Value = serde_json::from_str(&seen.body).unwrap();
                let mut next = body["profile"].clone();
                next["id"] = json!(MAIN);
                *profile.lock().unwrap() = next;
                Reply::json(200, json!({}))
            }
            "WatchGrokBotTranscripts" => hold(),
            _ => Reply::json(200, json!({})),
        }
    }

    #[test]
    fn a_profile_is_read_and_changed_through_the_bots_gateway() {
        let world = world(&[], true, gateway_backend());
        let rt = runtime();
        probe(&rt, &world.grok);
        let grok = &world.grok;
        let read = rt.block_on(grok.profile("grok", None)).unwrap();
        assert_eq!(read["name"], json!("Grok Bot"));
        assert_eq!(read["avatarShape"], json!("blob"));
        // The first session was refused, so a second was opened.
        assert_eq!(calls(&world, "EnsureSandBox").len(), 2);
        let change = json!({"name": "  Work   bot ", "avatarColor": "red"});
        let saved = rt
            .block_on(grok.profile("grok", change.as_object()))
            .unwrap();
        assert_eq!(saved["name"], json!("Work bot"));
        assert_eq!(saved["avatarColor"], json!("red"));
        assert_eq!(grok.roster()[0].name, "Work bot");
        let update = calls(&world, "updateAgent");
        assert_eq!(update[0]["profile"]["name"], json!("Work bot"));
        for (bad, text) in [
            (json!({"name": ""}), BAD_NAME),
            (json!({"avatarShape": "star"}), BAD_SHAPE),
            (json!({"avatarColor": "pink"}), BAD_COLOR),
            (json!({"description": "x"}), SEND_PROFILE),
            (json!({"name": 5}), SEND_PROFILE),
        ] {
            let error = rt
                .block_on(grok.profile("grok", bad.as_object()))
                .unwrap_err();
            assert_eq!(error.0, text, "{bad}");
        }
    }

    #[test]
    fn the_inspector_reads_everything_at_once_and_leaves_failures_empty() {
        let world = world(&[], true, |seen: &Seen| match method(seen) {
            "ListGrokBotAgents" => agents(&[(MAIN, "Grok Bot")]),
            "ListGrokBotAgentAutomations" => Reply::json(
                200,
                json!({"automations": [{"automationId": "a1",
                    "recordJson": r#"{"name": "Daily", "isEnabled": true, "trigger": {"type": "cron", "schedule": "9am"}}"#}]}),
            ),
            "ListGrokBotAgentFiles" => {
                Reply::json(200, json!({"files": [{"name": "plan.md", "size": "12"}]}))
            }
            "ListGrokBotUserStoreFiles" => Reply::json(200, json!([{"path": "me/a.txt"}])),
            "ListGrokBotAgentTasks" => Reply::json(200, json!({"tasks": [{"id": 1}]})),
            "GetGrokBotUserRuntimeSettings" => Reply::json(500, json!({})),
            "WatchGrokBotTranscripts" => hold(),
            _ => Reply::json(200, json!({})),
        });
        let rt = runtime();
        probe(&rt, &world.grok);
        let found = rt.block_on(world.grok.inspector("grok")).unwrap();
        assert_eq!(
            found["routines"],
            json!([{"automationId": "a1", "id": "", "name": "Daily", "prompt": "",
                    "trigger": "cron", "schedule": "9am", "enabled": true, "nextRunAt": null}])
        );
        assert_eq!(
            found["files"],
            json!([{"section": "team", "name": "plan.md", "path": "plan.md", "sizeBytes": 12,
                    "mimeType": "", "updatedAt": null},
                   {"section": "only-you", "name": "me/a.txt", "path": "me/a.txt", "sizeBytes": 0,
                    "mimeType": "", "updatedAt": null}])
        );
        assert_eq!(found["tasks"], json!([{"id": 1}]));
        assert_eq!(found["settings"], json!({}));
        assert_eq!(found["computers"], json!([]));
    }

    #[test]
    fn bot_actions_call_grok_and_say_so_when_it_fails() {
        let world = world(&[], true, |seen: &Seen| match method(seen) {
            "ListGrokBotAgents" => agents(&[(MAIN, "Grok Bot")]),
            "DeleteGrokBotAgentAutomation" | "SetGrokBotAgentVoice" => Reply::json(500, json!({})),
            "WatchGrokBotTranscripts" => hold(),
            _ => Reply::json(200, json!({})),
        });
        let rt = runtime();
        probe(&rt, &world.grok);
        let grok = &world.grok;
        assert_eq!(
            rt.block_on(grok.toggle_routine("grok", "a1", false))
                .unwrap(),
            json!({"ok": true, "enabled": false, "routines": []})
        );
        assert_eq!(
            calls(&world, "SetGrokBotAgentAutomationEnabled"),
            vec![json!({"agentId": MAIN, "automationId": "a1", "isEnabled": false})]
        );
        assert_eq!(
            rt.block_on(grok.delete_routine("grok", "a1"))
                .unwrap_err()
                .0,
            NO_DELETE_ROUTINE
        );
        rt.block_on(grok.delete_file("grok", "team", "plan.md", ""))
            .unwrap();
        rt.block_on(grok.delete_file("grok", "only-you", "a.txt", ""))
            .unwrap();
        assert_eq!(
            calls(&world, "DeleteGrokBotUserStoreFile"),
            vec![json!({"agentId": MAIN, "path": "a.txt"})]
        );
        assert_eq!(
            rt.block_on(grok.interrupt("grok")).unwrap(),
            json!({"interrupted": true})
        );
        assert_eq!(
            rt.block_on(grok.set_voice("grok", "ara")).unwrap(),
            json!({"ok": true, "voice": "ara", "localOnly": true})
        );
    }
}
