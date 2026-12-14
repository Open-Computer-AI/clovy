//! The window's Grok routes, answered by the core with Agent Hub's request rules (shared
//! with Dot) and its texts. Every Grok route is answered here; Agent Hub has no Grok.

use std::sync::Arc;

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{HeaderValue, CONTENT_LENGTH, CONTENT_TYPE, HOST};
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{json, Map, Value};

use super::service::{Asset, Grok, GrokError, Status};
use super::transcript;
use crate::core::Body;
use crate::dot::routes::{
    boxed, error_reply, full, grok_route, query_value, read_attachment, read_body, refusal, reply,
    DotCore, Refusal, Reply,
};

const STATUS_LIMIT: usize = 8 << 20;
const BAD_TEXT: &str = "Enter a message between 1 and 10,000 characters.";
const BAD_CURSOR: &str = "Invalid Grok update cursor.";
const BAD_CARD: &str = "That answer is not one Clovy can send.";
const ONE_FILE: &str = "Choose one file to open.";
const UNKNOWN_BOT: &str = "Unknown Grok bot.";
const BAD_TOGGLE: &str = "Choose a valid routine to toggle.";
const BAD_ROUTINE_DELETE: &str = "Choose a valid routine to delete.";
const BAD_FILE_DELETE: &str = "Choose a valid file to delete.";
const BAD_VOICE: &str = "Choose a valid Grok voice.";
const ONE_VOICE_BOT: &str = "Choose one Grok Bot for voice.";
const BAD_TOOL: &str = "The Grok voice tool request is invalid.";
const BAD_CALL_ID: &str = "The Grok voice call ID is invalid.";
const OPEN_FROM_CLOVY: &str = "Open the Grok viewer from Clovy.";
/// The most a Grok bot takes in one upload.
const ATTACHMENT_LIMIT: u64 = 20 << 20;

/// A Grok route the core answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    Messages(String),
    Send(String),
    /// A multipart send: one file and an optional caption.
    Attach(String),
    History(String),
    Card(String),
    File(String),
    Profile(String),
    Updates,
    Accounts,
    Inspector,
    RoutineToggle,
    RoutineDelete,
    FileDelete,
    Interrupt,
    VoiceSet,
    VoiceSession,
    VoiceTool,
    VoiceEnd,
    Computer,
    /// `/api/grok/signin/<action>`.
    SignIn(&'static str),
    /// `/api/grok/accounts/add/<action>`.
    AddAccount(&'static str),
    RemoveAccount(String),
}

fn is_grok(route: &str) -> bool {
    route == "grok" || grok_route(route)
}

/// `is_grok_agent`: "grok" or a secondary bot's route, and nothing of another type.
fn grok_agent(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|route| is_grok(route))
}

/// Every Grok route the window calls, with the methods Agent Hub answered them on.
pub fn claim(method: &Method, path: &str, content_type: &str) -> Option<Claim> {
    let get = method == Method::GET;
    let post = method == Method::POST;
    let fixed = match path {
        "/api/grok/updates" if get => Some(Claim::Updates),
        "/api/grok/accounts" if get => Some(Claim::Accounts),
        "/api/grok/inspector" if get => Some(Claim::Inspector),
        "/api/grok/routines/toggle" if post => Some(Claim::RoutineToggle),
        "/api/grok/routines/delete" if post => Some(Claim::RoutineDelete),
        "/api/grok/files/delete" if post => Some(Claim::FileDelete),
        "/api/grok/interrupt" if post => Some(Claim::Interrupt),
        "/api/grok/voice/set" if post => Some(Claim::VoiceSet),
        "/api/grok/voice/session" if post => Some(Claim::VoiceSession),
        "/api/grok/voice/tool" if post => Some(Claim::VoiceTool),
        "/api/grok/voice/end" if post => Some(Claim::VoiceEnd),
        "/api/grok/computer" if post => Some(Claim::Computer),
        "/api/grok/signin/start" if post => Some(Claim::SignIn("start")),
        "/api/grok/signin/status" if get => Some(Claim::SignIn("status")),
        "/api/grok/signin/open" if post => Some(Claim::SignIn("open")),
        "/api/grok/signin/cancel" if post => Some(Claim::SignIn("cancel")),
        "/api/grok/signin/signout" if post => Some(Claim::SignIn("signout")),
        "/api/grok/signin/account" if get => Some(Claim::SignIn("account")),
        "/api/grok/signin/check" if post => Some(Claim::SignIn("check")),
        "/api/grok/accounts/add/start" if post => Some(Claim::AddAccount("start")),
        "/api/grok/accounts/add/status" if get => Some(Claim::AddAccount("status")),
        "/api/grok/accounts/add/open" if post => Some(Claim::AddAccount("open")),
        "/api/grok/accounts/add/cancel" if post => Some(Claim::AddAccount("cancel")),
        _ => None,
    };
    if fixed.is_some() {
        return fixed;
    }
    if let Some(id) = path
        .strip_prefix("/api/grok/accounts/")
        .and_then(|rest| rest.strip_suffix("/remove"))
        .filter(|id| super::accounts::valid_account(id))
    {
        return post.then(|| Claim::RemoveAccount(id.into()));
    }
    if let Some(route) = path.strip_prefix("/api/messages/").filter(|r| is_grok(r)) {
        let multipart = content_type
            .trim_start()
            .to_ascii_lowercase()
            .starts_with("multipart/form-data");
        return match *method {
            Method::GET => Some(Claim::Messages(route.into())),
            Method::POST if multipart => Some(Claim::Attach(route.into())),
            Method::POST => Some(Claim::Send(route.into())),
            _ => None,
        };
    }
    let rest = path.strip_prefix("/api/")?;
    let (route, action) = rest.split_once('/')?;
    if !is_grok(route) {
        return None;
    }
    let route = route.to_string();
    match action {
        "history" if get => Some(Claim::History(route)),
        "card" if post => Some(Claim::Card(route)),
        "file" if post => Some(Claim::File(route)),
        "profile" if get || post => Some(Claim::Profile(route)),
        _ => None,
    }
}

pub struct GrokCore {
    grok: Arc<Grok>,
    dot: Arc<DotCore>,
}

impl From<GrokError> for Refusal {
    fn from(GrokError(text): GrokError) -> Self {
        Refusal(409, text)
    }
}

impl From<Status> for Refusal {
    fn from(Status(code, text): Status) -> Self {
        Refusal(code, text)
    }
}

impl GrokCore {
    pub fn new(grok: Arc<Grok>, dot: Arc<DotCore>) -> Arc<Self> {
        dot.use_grok(grok.clone());
        Arc::new(Self { grok, dot })
    }

    pub fn grok(&self) -> &Arc<Grok> {
        &self.grok
    }

    pub async fn answer(
        &self,
        request: Request<Incoming>,
        claim: Claim,
        public: u16,
        hub_port: u16,
    ) -> Reply {
        if let Err(refused) = self.dot.admit(&request, public, hub_port).await {
            return error_reply(refused);
        }
        match self.route(request, claim, public).await {
            Ok(body) => reply(200, &body),
            Err(refused) => error_reply(refused),
        }
    }

    async fn route(
        &self,
        request: Request<Incoming>,
        claim: Claim,
        public: u16,
    ) -> Result<Value, Refusal> {
        let grok = &self.grok;
        let query = |name: &str| query_value(request.uri().query(), name);
        match claim {
            Claim::Accounts => Ok(json!({ "accounts": grok.accounts_summary() })),
            Claim::Updates => {
                let raw = query("after");
                let after = if raw.is_empty() {
                    -1
                } else {
                    transcript::py_int(&json!(raw)).ok_or_else(|| refusal(400, BAD_CURSOR))?
                };
                let after = after.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
                Ok(grok.updates(after).await)
            }
            Claim::Messages(route) => Ok(grok.messages(&route).await?),
            Claim::History(route) => Ok(grok.history(&route, &query("before")).await?),
            Claim::Send(route) => {
                let body = read_body(request).await?;
                let text = body.get("text").and_then(Value::as_str);
                let text = text
                    .map(transcript::strip)
                    .filter(|text| !text.is_empty() && text.chars().count() <= 10_000)
                    .ok_or_else(|| refusal(400, BAD_TEXT))?;
                Ok(grok.send(&route, text).await?)
            }
            Claim::Attach(route) => {
                let (caption, (name, _, data)) = read_attachment(request).await?;
                let caption = transcript::strip(&caption);
                if caption.chars().count() > 10_000 {
                    return Err(refusal(400, BAD_TEXT));
                }
                Ok(grok.send_attachment(&route, caption, &name, data).await?)
            }
            Claim::Card(route) => {
                let body = read_body(request).await?;
                let keys = body
                    .keys()
                    .all(|key| matches!(key.as_str(), "entryId" | "action" | "value"));
                let entry = body.get("entryId").and_then(Value::as_str);
                let action = body.get("action").and_then(Value::as_str).filter(|action| {
                    matches!(
                        *action,
                        "answer" | "dismiss" | "approve" | "session" | "always" | "deny"
                    )
                });
                let value = match body.get("value") {
                    None => Some(None),
                    Some(Value::String(value)) => Some(Some(value.as_str())),
                    Some(_) => None,
                };
                let (true, Some(entry), Some(action), Some(value)) = (keys, entry, action, value)
                else {
                    return Err(refusal(400, BAD_CARD));
                };
                Ok(grok.resolve_card(&route, entry, action, value).await?)
            }
            Claim::File(route) => {
                let body = read_body(request).await?;
                let entry = body.get("entryId").and_then(Value::as_str);
                let (1, Some(entry)) = (body.len(), entry) else {
                    return Err(refusal(400, ONE_FILE));
                };
                Ok(grok.open_file(&route, entry).await?)
            }
            Claim::Profile(route) => {
                if request.method() == Method::POST {
                    let change = read_body(request).await?;
                    let saved = grok.profile(&route, Some(&change)).await?;
                    grok.status_changed();
                    Ok(saved)
                } else {
                    Ok(grok.profile(&route, None).await?)
                }
            }
            Claim::Inspector => {
                let agent = query("agent");
                let agent = if agent.is_empty() {
                    "grok".into()
                } else {
                    agent
                };
                if !is_grok(&agent) {
                    return Err(refusal(400, UNKNOWN_BOT));
                }
                Ok(grok.inspector(&agent).await?)
            }
            Claim::RoutineToggle | Claim::RoutineDelete => {
                let toggle = claim == Claim::RoutineToggle;
                let body = read_body(request).await?;
                let agent = with_default(&body, "agent");
                let automation = body.get("automationId").map_or(Some(""), Value::as_str);
                let (Some(agent), Some(automation)) = (grok_agent(agent.as_ref()), automation)
                else {
                    return Err(refusal(
                        400,
                        if toggle {
                            BAD_TOGGLE
                        } else {
                            BAD_ROUTINE_DELETE
                        },
                    ));
                };
                if automation.is_empty() {
                    return Err(refusal(
                        400,
                        if toggle {
                            BAD_TOGGLE
                        } else {
                            BAD_ROUTINE_DELETE
                        },
                    ));
                }
                if toggle {
                    let enabled = transcript::py_truthy(body.get("enabled"));
                    Ok(grok.toggle_routine(agent, automation, enabled).await?)
                } else {
                    Ok(grok.delete_routine(agent, automation).await?)
                }
            }
            Claim::FileDelete => {
                let body = read_body(request).await?;
                let agent = with_default(&body, "agent");
                let section = body.get("section").map_or(Some("team"), Value::as_str);
                let name = body.get("name").map_or(Some(""), Value::as_str);
                let path = body.get("path").and_then(Value::as_str).unwrap_or("");
                let section = section.filter(|s| matches!(*s, "team" | "only-you"));
                let name = name.filter(|name| !name.is_empty());
                let (Some(agent), Some(section), Some(name)) =
                    (grok_agent(agent.as_ref()), section, name)
                else {
                    return Err(refusal(400, BAD_FILE_DELETE));
                };
                Ok(grok.delete_file(agent, section, name, path).await?)
            }
            Claim::Interrupt => {
                let body = read_body(request).await?;
                let agent = with_default(&body, "agent");
                let agent = grok_agent(agent.as_ref()).ok_or_else(|| refusal(400, UNKNOWN_BOT))?;
                Ok(grok.interrupt(agent).await?)
            }
            Claim::VoiceSet => {
                let body = read_body(request).await?;
                let agent = with_default(&body, "agent");
                let voice = body.get("voice").map_or(Some(""), Value::as_str);
                let voice = voice.filter(|voice| !voice.is_empty());
                let (Some(agent), Some(voice)) = (grok_agent(agent.as_ref()), voice) else {
                    return Err(refusal(400, BAD_VOICE));
                };
                Ok(grok.set_voice(agent, voice).await?)
            }
            Claim::VoiceSession => {
                let body = read_body(request).await?;
                let keys = body
                    .keys()
                    .all(|key| matches!(key.as_str(), "agent" | "voice" | "language"));
                let agent = body.get("agent").and_then(Value::as_str);
                let (true, Some(agent)) = (keys, agent) else {
                    return Err(refusal(400, ONE_VOICE_BOT));
                };
                let text = |key: &str| body.get(key).and_then(Value::as_str);
                Ok(grok
                    .voice_session(agent, text("voice"), text("language"))
                    .await?)
            }
            Claim::VoiceTool => {
                let body = read_body(request).await?;
                let keys = ["callId", "toolCallId", "name", "input"];
                if body.len() != keys.len() || !keys.iter().all(|key| body.contains_key(*key)) {
                    return Err(refusal(400, BAD_TOOL));
                }
                Ok(grok.voice_tool(&body).await?)
            }
            Claim::VoiceEnd => {
                let body = read_body(request).await?;
                let call = body.get("callId").and_then(Value::as_str);
                let (1, Some(call)) = (body.len(), call) else {
                    return Err(refusal(400, BAD_CALL_ID));
                };
                Ok(grok.end_voice(call))
            }
            Claim::Computer => {
                read_body(request).await?;
                Ok(grok.open_computer(public).await?)
            }
            Claim::SignIn(action) => {
                if request.method() == Method::POST {
                    read_body(request).await?;
                }
                Ok(match action {
                    "start" => grok.signin_start(),
                    "status" => {
                        let state = grok.signin_status();
                        if state["state"] == json!("linked") {
                            grok.status_changed();
                        }
                        state
                    }
                    "open" => grok.signin_reopen(),
                    "cancel" => grok.signin_cancel(),
                    "signout" => grok.signin_sign_out().await,
                    "account" => grok.signin_account().await,
                    _ => grok.signin_check(),
                })
            }
            Claim::AddAccount(action) => {
                if request.method() == Method::POST {
                    read_body(request).await?;
                }
                Ok(match action {
                    "start" => grok.add_account_start(),
                    "status" => {
                        let state = grok.add_account_status();
                        if state["state"] == json!("linked") {
                            grok.status_changed();
                        }
                        state
                    }
                    "open" => grok.add_account_open(),
                    _ => grok.add_account_cancel(),
                })
            }
            Claim::RemoveAccount(id) => {
                read_body(request).await?;
                Ok(grok.remove_account(&id).await?)
            }
        }
    }

    /// Requests for the computer viewer's page and files, sent to `localhost:<port>` so
    /// the viewer's code never runs on Clovy's own origin. None for any other request.
    pub async fn viewer(&self, request: &Request<Incoming>, public: u16) -> Option<Reply> {
        let host = request.headers().get(HOST).and_then(|h| h.to_str().ok());
        if host != Some(format!("localhost:{public}").as_str()) {
            return None;
        }
        let path = request.uri().path();
        let asset = viewer_asset(path);
        let read = matches!(*request.method(), Method::GET | Method::HEAD);
        let (true, Some((key, file))) = (read, asset) else {
            return Some(error_reply(refusal(404, OPEN_FROM_CLOVY)));
        };
        Some(match self.grok.computer_asset(key, file).await {
            Ok(asset) => self.viewer_reply(asset, public),
            Err(Status(code, text)) => error_reply(Refusal(code, text)),
        })
    }

    fn viewer_reply(&self, Asset { kind, data }: Asset, public: u16) -> Reply {
        let mut origins = vec![format!("http://127.0.0.1:{public}")];
        origins.extend(self.dot.origins().iter().cloned());
        origins.sort();
        origins.dedup();
        let csp = format!(
            "default-src 'none'; script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'; \
             style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; \
             connect-src 'self' wss://*.cursorvm.com; worker-src 'self' blob:; \
             frame-ancestors 'self' {}; base-uri 'none'; form-action 'none'",
            origins.join(" ")
        );
        let mut response = reply(200, &Value::Null);
        *response.body_mut() = Full::new(Bytes::from(data));
        let headers = response.headers_mut();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static(kind));
        if let Ok(csp) = HeaderValue::from_str(&csp) {
            headers.insert("content-security-policy", csp);
        }
        for (name, value) in [
            ("cross-origin-opener-policy", "same-origin"),
            ("cross-origin-embedder-policy", "require-corp"),
            ("cross-origin-resource-policy", "same-origin"),
        ] {
            headers.insert(name, HeaderValue::from_static(value));
        }
        response
    }

    /// Replaces Agent Hub's Grok entries in its `/api/status` reply with the core's.
    /// Anything but a JSON 200 passes through as it came.
    pub async fn with_statuses(&self, response: Response<Body>, force: bool) -> Response<Body> {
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
            return boxed(error_reply(refusal(
                502,
                "Clovy's local service is not responding.",
            )));
        };
        let raw = collected.to_bytes();
        let parsed: Option<Value> = serde_json::from_slice(&raw).ok();
        let Some(mut found) = parsed.filter(|v| v.get("statuses").is_some_and(Value::is_object))
        else {
            return Response::from_parts(parts, full(raw));
        };
        let (label, detail, ready) = self.grok.connection(force);
        let bots = self.grok.roster();
        if let Some(statuses) = found.get_mut("statuses").and_then(Value::as_object_mut) {
            statuses.retain(|key, _| !is_grok(key));
            statuses.insert(
                "grok".into(),
                json!({"label": label, "detail": detail, "ready": ready}),
            );
            for bot in &bots {
                let entry = json!({"label": "Connected", "detail": super::service::USING_SIGN_IN,
                                   "ready": true, "feed": true, "attachmentLimit": ATTACHMENT_LIMIT});
                statuses.insert(bot.route.clone(), entry);
            }
        }
        found["grokBots"] = Value::Array(
            bots.iter()
                .map(|bot| json!({"id": bot.route, "name": bot.name}))
                .collect(),
        );
        found["grokAccounts"] = Value::Array(self.grok.accounts_summary());
        parts.headers.remove(CONTENT_LENGTH);
        Response::from_parts(parts, full(Bytes::from(found.to_string())))
    }
}

/// `body.get(key, 'grok')`.
fn with_default(body: &Map<String, Value>, key: &str) -> Option<Value> {
    Some(body.get(key).cloned().unwrap_or_else(|| json!("grok")))
}

/// `GROK_VIEWER_ROUTE`: `/grok-viewer/<32 key chars>/(index.html | (core|vendor)/
/// (dir/)*name.(js|wasm))`.
fn viewer_asset(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("/grok-viewer/")?;
    let (key, file) = rest.split_once('/')?;
    let key_ok = key.len() == 32
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if !key_ok {
        return None;
    }
    if file == "index.html" {
        return Some((key, file));
    }
    let word = |part: &str, dot: bool| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '-' || (dot && c == '.'))
    };
    let parts: Vec<&str> = file.split('/').collect();
    let (first, last) = (parts.first()?, parts.last()?);
    let script = [".js", ".wasm"]
        .iter()
        .any(|ext| last.len() > ext.len() && last.ends_with(ext));
    let fine = parts.len() >= 2
        && matches!(*first, "core" | "vendor")
        && parts[1..parts.len() - 1].iter().all(|dir| word(dir, false))
        && word(last, true)
        && script;
    fine.then_some((key, file))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dot::fake::Reply as Answer;
    use crate::grok::service::testing::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::Mutex;

    const TOKEN: &str = "session-token-1234";

    #[test]
    fn claims_every_grok_route_the_window_calls() {
        let uuid = "grok-0123abcd-0123-4567-89ab-0123456789ab";
        let get = Method::GET;
        let post = Method::POST;
        let json = "application/json";
        assert_eq!(
            claim(&get, "/api/messages/grok", ""),
            Some(Claim::Messages("grok".into()))
        );
        assert_eq!(
            claim(&post, &format!("/api/messages/{uuid}"), json),
            Some(Claim::Send(uuid.into()))
        );
        for kind in ["multipart/form-data; boundary=x", " Multipart/Form-Data"] {
            assert_eq!(
                claim(&post, "/api/messages/grok", kind),
                Some(Claim::Attach("grok".into()))
            );
        }
        assert_eq!(claim(&get, "/api/messages/grok-nope", ""), None);
        assert_eq!(claim(&get, "/api/messages/dot", ""), None);
        assert_eq!(
            claim(&get, &format!("/api/{uuid}/history"), ""),
            Some(Claim::History(uuid.into()))
        );
        assert_eq!(claim(&post, "/api/grok/history", json), None);
        assert_eq!(
            claim(&post, "/api/grok/card", json),
            Some(Claim::Card("grok".into()))
        );
        assert_eq!(
            claim(&post, &format!("/api/{uuid}/file"), json),
            Some(Claim::File(uuid.into()))
        );
        for method in [&get, &post] {
            assert_eq!(
                claim(method, "/api/grok/profile", json),
                Some(Claim::Profile("grok".into()))
            );
        }
        let fixed = [
            (&get, "/api/grok/updates", Claim::Updates),
            (&get, "/api/grok/accounts", Claim::Accounts),
            (&get, "/api/grok/inspector", Claim::Inspector),
            (&post, "/api/grok/routines/toggle", Claim::RoutineToggle),
            (&post, "/api/grok/routines/delete", Claim::RoutineDelete),
            (&post, "/api/grok/files/delete", Claim::FileDelete),
            (&post, "/api/grok/interrupt", Claim::Interrupt),
            (&post, "/api/grok/voice/set", Claim::VoiceSet),
            (&post, "/api/grok/voice/session", Claim::VoiceSession),
            (&post, "/api/grok/voice/tool", Claim::VoiceTool),
            (&post, "/api/grok/voice/end", Claim::VoiceEnd),
            (&post, "/api/grok/computer", Claim::Computer),
            (&get, "/api/grok/signin/status", Claim::SignIn("status")),
            (&post, "/api/grok/signin/start", Claim::SignIn("start")),
            (&get, "/api/grok/signin/account", Claim::SignIn("account")),
            (
                &post,
                "/api/grok/accounts/add/start",
                Claim::AddAccount("start"),
            ),
            (
                &get,
                "/api/grok/accounts/add/status",
                Claim::AddAccount("status"),
            ),
        ];
        for (method, path, expected) in fixed {
            assert_eq!(claim(method, path, json), Some(expected), "{path}");
            let other = if *method == Method::GET { &post } else { &get };
            assert_eq!(claim(other, path, json), None, "{path}");
        }
        assert_eq!(
            claim(&post, "/api/grok/accounts/acct-0123456789ab/remove", json),
            Some(Claim::RemoveAccount("acct-0123456789ab".into()))
        );
        assert_eq!(claim(&post, "/api/grok/accounts/acct-x/remove", json), None);
        assert_eq!(claim(&get, "/api/grok/nothing", ""), None);
    }

    #[test]
    fn only_the_viewers_own_files_are_asked_for() {
        let key = "a".repeat(32);
        assert_eq!(
            viewer_asset(&format!("/grok-viewer/{key}/index.html")),
            Some((key.as_str(), "index.html"))
        );
        for file in [
            "core/rfb.js",
            "vendor/pako/lib/zlib/inflate.js",
            "core/x.wasm",
        ] {
            assert_eq!(
                viewer_asset(&format!("/grok-viewer/{key}/{file}")),
                Some((key.as_str(), file)),
                "{file}"
            );
        }
        for bad in [
            format!("/grok-viewer/{key}/core/../secret.js"),
            format!("/grok-viewer/{key}/core/rfb.css"),
            format!("/grok-viewer/{key}/app/ui.js"),
            format!("/grok-viewer/{key}/core/.js"),
            format!("/grok-viewer/{}/index.html", "a".repeat(31)),
            format!("/grok-viewer/{}/index.html", "a+".repeat(16)),
            "/grok-viewer/".to_string(),
        ] {
            assert_eq!(viewer_asset(&bad), None, "{bad}");
        }
    }

    type Log = Arc<Mutex<Vec<String>>>;

    /// A stand-in Agent Hub, logging request lines.
    fn hub() -> (u16, Log) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Log = Arc::default();
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let log = log.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut first = String::new();
                    reader.read_line(&mut first).unwrap();
                    let mut length = 0;
                    loop {
                        let mut line = String::new();
                        reader.read_line(&mut line).unwrap();
                        if line == "\r\n" || line.is_empty() {
                            break;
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
                    let (extra, body) = if first.starts_with("GET /api/session ") {
                        (
                            format!("Set-Cookie: inbox_session={TOKEN}; HttpOnly; Path=/\r\n"),
                            "{}".to_string(),
                        )
                    } else if first.starts_with("GET /api/status") {
                        let stale = format!("grok-{OTHER}");
                        (String::new(), json!({"statuses": {
                            "instinct": {"label": "Connected", "detail": "", "ready": true},
                            "grok": {"label": "Nuncio configured", "detail": "", "ready": true},
                            stale: {"label": "Connected", "ready": true, "feed": true, "attachmentLimit": 20971520}},
                            "grokBots": [{"id": "stale"}], "grokAccounts": [], "beeper": "unauthorized"}).to_string())
                    } else if first.starts_with("GET /api/grok/signin/status") {
                        (String::new(), r#"{"state":"linked"}"#.to_string())
                    } else {
                        (String::new(), r#"{"ok":true,"from":"hub"}"#.to_string())
                    };
                    let mut stream = stream;
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        (port, seen)
    }

    struct Served {
        port: u16,
        hub: Log,
        world: World,
        http: reqwest::Client,
    }

    fn serve(world: World) -> Served {
        let (hub_port, hub) = hub();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dot_world = crate::dot::service::testing::world(false, |_| None);
        let dot = DotCore::new(dot_world.service.clone(), Vec::new(), None);
        let grok = GrokCore::new(world.grok.clone(), dot.clone());
        crate::core::start_with(
            listener,
            hub_port,
            dot,
            Some(grok),
            None,
            None,
            crate::slack::SlackCore::idle(),
        )
        .unwrap();
        Served {
            port,
            hub,
            world,
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
        }
    }

    impl Served {
        fn url(&self, path: &str) -> String {
            format!("http://127.0.0.1:{}{path}", self.port)
        }

        async fn got(&self, request: reqwest::RequestBuilder) -> (u16, Value) {
            let response = request.send().await.unwrap();
            let status = response.status().as_u16();
            (status, response.json().await.unwrap_or(Value::Null))
        }

        async fn get(&self, path: &str) -> (u16, Value) {
            self.got(
                self.http
                    .get(self.url(path))
                    .header("cookie", format!("inbox_session={TOKEN}")),
            )
            .await
        }

        async fn post(&self, path: &str, kind: &str, body: &str) -> (u16, Value) {
            self.got(
                self.http
                    .post(self.url(path))
                    .header("cookie", format!("inbox_session={TOKEN}"))
                    .header("origin", format!("http://127.0.0.1:{}", self.port))
                    .header("content-type", kind)
                    .body(body.to_string()),
            )
            .await
        }

        fn hub_saw(&self, line: &str) -> bool {
            self.hub
                .lock()
                .unwrap()
                .iter()
                .any(|seen| seen.starts_with(line))
        }
    }

    fn backend() -> impl Fn(&crate::dot::fake::Seen) -> Answer + Send + Sync {
        |seen| match method(seen) {
            "ListGrokBotAgents" => agents(&[(MAIN, "Grok Bot"), (WORK, "Work")]),
            "ListGrokBotTranscriptEntries" => Answer::json(
                200,
                json!({"generation": "1", "entries": [said(2, "m", "assistant", "Hello from Grok")]}),
            ),
            "SendGrokBotUserMessage" => Answer::json(
                200,
                json!({"dispatched": true, "delivery": "GROK_BOT_DELIVERY_DISPATCHED"}),
            ),
            "WatchGrokBotTranscripts" => hold(),
            _ => Answer::json(200, json!({})),
        }
    }

    #[test]
    fn status_puts_the_cores_grok_in_agent_hubs_reply() {
        let served = serve(world(&[], true, backend()));
        let rt = runtime();
        rt.block_on(served.world.grok.clone().probe());
        let (status, body) = rt.block_on(served.get("/api/status?refresh=1"));
        assert_eq!(status, 200);
        let statuses = &body["statuses"];
        assert_eq!(statuses["instinct"]["label"], json!("Connected"));
        // As in Agent Hub, the primary bot's entry is the `grok` entry.
        let bot = json!({"label": "Connected", "detail": USING_SIGN_IN_TEXT, "ready": true, "feed": true,
                         "attachmentLimit": 20971520});
        assert_eq!(statuses["grok"], bot);
        assert_eq!(statuses[format!("grok-{WORK}")], bot);
        assert!(statuses.get(format!("grok-{OTHER}")).is_none());
        assert_eq!(
            body["grokBots"],
            json!([{"id": "grok", "name": "Grok Bot"}, {"id": format!("grok-{WORK}"), "name": "Work"}])
        );
        assert_eq!(body["grokAccounts"][0]["id"], json!("default"));
        assert_eq!(body["beeper"], json!("unauthorized"));
    }

    const USING_SIGN_IN_TEXT: &str = crate::grok::service::USING_SIGN_IN;

    #[test]
    fn messages_sends_history_updates_and_accounts_are_answered_by_the_core() {
        let served = serve(world(&[], true, backend()));
        let rt = runtime();
        rt.block_on(served.world.grok.clone().probe());
        eventually(&rt, || !feed_of(&served.world.grok, MAIN).is_empty());

        let (status, messages) = rt.block_on(served.get("/api/messages/grok"));
        assert_eq!(
            (status, messages[0]["text"].clone()),
            (200, json!("Hello from Grok"))
        );
        let (status, receipt) = rt.block_on(served.post(
            "/api/messages/grok",
            "application/json",
            r#"{"text": "  Hi  "}"#,
        ));
        assert_eq!(status, 200);
        assert_eq!(receipt["queued"], json!(false));
        assert_eq!(receipt["sentMessageId"].as_str().map(str::len), Some(36));
        let sent = served
            .world
            .fake
            .seen()
            .into_iter()
            .find(|s| method(s) == "SendGrokBotUserMessage")
            .unwrap();
        assert!(sent.body.contains("\"text\":\"Hi\""));
        for bad in [r#"{"text": "   "}"#, r#"{"text": 5}"#, r#"{}"#] {
            let (status, error) =
                rt.block_on(served.post("/api/messages/grok", "application/json", bad));
            assert_eq!(
                (status, error["error"].clone()),
                (400, json!(BAD_TEXT)),
                "{bad}"
            );
        }
        let long = json!({"text": "\u{e9}".repeat(10_001)}).to_string();
        assert_eq!(
            rt.block_on(served.post("/api/messages/grok", "application/json", &long))
                .0,
            400
        );
        let (status, error) = rt.block_on(served.post(
            &format!("/api/messages/grok-{OTHER}"),
            "application/json",
            r#"{"text": "x"}"#,
        ));
        assert_eq!(
            (status, error["error"].clone()),
            (409, json!(crate::grok::service::GONE))
        );

        // An attachment is the core's too: a form that is not one is turned away there.
        let (status, _) = rt.block_on(served.post(
            "/api/messages/grok",
            "multipart/form-data; boundary=b",
            "--b--",
        ));
        assert_eq!(status, 400);
        assert!(!served.hub_saw("POST /api/messages/grok "));
        assert!(!served.hub_saw("GET /api/messages/grok "));

        let (status, page) = rt.block_on(served.get("/api/grok/history?before=10"));
        assert_eq!((status, page["more"].clone()), (200, json!(false)));
        let (status, error) = rt.block_on(served.get("/api/grok/history?before=x"));
        assert_eq!(
            (status, error["error"].clone()),
            (409, json!(crate::grok::service::BEFORE))
        );

        let (status, update) = rt.block_on(served.get("/api/grok/updates?after=-1"));
        assert_eq!(status, 200);
        assert_eq!(update["reset"], json!(true));
        assert_eq!(
            update["bots"]["grok"]["messages"][0]["text"],
            json!("Hello from Grok")
        );
        let (status, error) = rt.block_on(served.get("/api/grok/updates?after=soon"));
        assert_eq!((status, error["error"].clone()), (400, json!(BAD_CURSOR)));

        let (status, accounts) = rt.block_on(served.get("/api/grok/accounts"));
        assert_eq!(
            (status, accounts["accounts"][0]["botsCount"].clone()),
            (200, json!(2))
        );
        assert!(!served.hub_saw("GET /api/grok/"));
    }

    #[test]
    fn claimed_routes_keep_agent_hubs_request_rules() {
        let served = serve(world(&[], true, backend()));
        let rt = runtime();
        let (status, _) =
            rt.block_on(served.got(served.http.get(served.url("/api/messages/grok"))));
        assert_eq!(status, 403);
        let (status, _) = rt.block_on(
            served.got(
                served
                    .http
                    .post(served.url("/api/messages/grok"))
                    .header("cookie", format!("inbox_session={TOKEN}"))
                    .header("origin", "http://evil.example")
                    .header("content-type", "application/json")
                    .body(r#"{"text":"x"}"#),
            ),
        );
        assert_eq!(status, 403);
        let (status, _) = rt.block_on(
            served.got(
                served
                    .http
                    .get(served.url("/api/grok/accounts"))
                    .header("cookie", format!("inbox_session={TOKEN}"))
                    .header("host", "localhost"),
            ),
        );
        assert_eq!(status, 403);
        assert!(served
            .world
            .fake
            .seen()
            .iter()
            .all(|s| method(s) != "SendGrokBotUserMessage"));
    }

    #[test]
    fn every_grok_route_keeps_agent_hubs_checks_and_never_reaches_agent_hub() {
        let served = serve(world(&[], true, backend()));
        let rt = runtime();
        rt.block_on(served.world.grok.clone().probe());
        let json = "application/json";
        let bad = [
            (
                "/api/grok/card",
                r#"{"entryId": "e", "action": "shout"}"#,
                BAD_CARD,
            ),
            (
                "/api/grok/card",
                r#"{"entryId": "e", "action": "answer", "value": 5}"#,
                BAD_CARD,
            ),
            (
                "/api/grok/card",
                r#"{"entryId": "e", "action": "answer", "extra": 1}"#,
                BAD_CARD,
            ),
            ("/api/grok/file", r#"{"entryId": "e", "more": 1}"#, ONE_FILE),
            ("/api/grok/file", r#"{"entryId": 5}"#, ONE_FILE),
            (
                "/api/grok/routines/toggle",
                r#"{"automationId": ""}"#,
                BAD_TOGGLE,
            ),
            (
                "/api/grok/routines/toggle",
                r#"{"agent": "dot", "automationId": "a"}"#,
                BAD_TOGGLE,
            ),
            (
                "/api/grok/routines/delete",
                r#"{"automationId": 5}"#,
                BAD_ROUTINE_DELETE,
            ),
            (
                "/api/grok/files/delete",
                r#"{"section": "mine", "name": "a"}"#,
                BAD_FILE_DELETE,
            ),
            ("/api/grok/files/delete", r#"{"name": ""}"#, BAD_FILE_DELETE),
            (
                "/api/grok/interrupt",
                r#"{"agent": "instinct"}"#,
                UNKNOWN_BOT,
            ),
            ("/api/grok/voice/set", r#"{"voice": ""}"#, BAD_VOICE),
            (
                "/api/grok/voice/session",
                r#"{"agent": "grok", "mood": "x"}"#,
                ONE_VOICE_BOT,
            ),
            ("/api/grok/voice/session", r#"{}"#, ONE_VOICE_BOT),
            ("/api/grok/voice/tool", r#"{"callId": "x"}"#, BAD_TOOL),
            ("/api/grok/voice/end", r#"{"callId": 5}"#, BAD_CALL_ID),
            ("/api/grok/voice/end", r#"{}"#, BAD_CALL_ID),
        ];
        for (path, body, text) in bad {
            let (status, error) = rt.block_on(served.post(path, json, body));
            assert_eq!(
                (status, error["error"].clone()),
                (400, json!(text)),
                "{path} {body}"
            );
        }
        let (status, error) = rt.block_on(served.get("/api/grok/inspector?agent=dot"));
        assert_eq!((status, error["error"].clone()), (400, json!(UNKNOWN_BOT)));
        let (status, ended) =
            rt.block_on(served.post("/api/grok/voice/end", json, r#"{"callId": "nothing"}"#));
        assert_eq!((status, ended), (200, json!({"ended": true})));
        let (status, done) = rt.block_on(served.post("/api/grok/interrupt", json, "{}"));
        assert_eq!((status, done), (200, json!({"interrupted": true})));
        let (status, state) = rt.block_on(served.get("/api/grok/signin/status"));
        assert_eq!(
            (status, state),
            (200, json!({"state": "idle", "canReopen": false}))
        );
        let (status, state) = rt.block_on(served.get("/api/grok/accounts/add/status"));
        assert_eq!(
            (status, state),
            (200, json!({"state": "idle", "canReopen": false}))
        );
        let (status, error) =
            rt.block_on(served.post("/api/grok/accounts/acct-0123456789ab/remove", json, "{}"));
        assert_eq!(
            (status, error["error"].clone()),
            (409, json!("That Grok account is not linked."))
        );
        let (status, checked) = rt.block_on(served.post("/api/grok/signin/check", json, "{}"));
        assert_eq!((status, checked), (200, json!({"ok": true})));
        assert!(!served.hub_saw("GET /api/grok/"));
        assert!(!served.hub_saw("POST /api/grok/"));
    }

    #[test]
    fn the_computer_viewer_is_served_on_localhost_with_its_own_headers() {
        let world = world(&[], true, |seen: &crate::dot::fake::Seen| {
            match method(seen) {
                "ListGrokBotAgents" => agents(&[(MAIN, "Grok Bot")]),
                "EnsureSandBoxWindow" => Answer::json(
                    200,
                    json!({"vncUrl": "https://box-1.cursorvm.com/novnc/vnc.html", "networkToken": "nt"}),
                ),
                "WatchGrokBotTranscripts" => hold(),
                _ => Answer::bytes(200, "text/plain", b"export default 1;"),
            }
        });
        let served = serve(world);
        let rt = runtime();
        rt.block_on(served.world.grok.clone().probe());
        let (status, opened) =
            rt.block_on(served.post("/api/grok/computer", "application/json", "{}"));
        assert_eq!(status, 200);
        let url = opened["url"].as_str().unwrap().to_string();
        let local = format!("http://localhost:{}/grok-viewer/", served.port);
        let key = url.strip_prefix(&local).unwrap()[..32].to_string();
        let fetch = |path: &str, host: String| {
            rt.block_on(
                served
                    .http
                    .get(served.url(path))
                    .header("host", host)
                    .send(),
            )
            .unwrap()
        };
        let host = format!("localhost:{}", served.port);
        let page = fetch(&format!("/grok-viewer/{key}/index.html"), host.clone());
        assert_eq!(page.status(), 200);
        let header = |name: &str| {
            page.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string()
        };
        assert_eq!(header("content-type"), "text/html; charset=utf-8");
        assert_eq!(header("cache-control"), "no-store");
        assert_eq!(header("x-content-type-options"), "nosniff");
        assert_eq!(header("cross-origin-embedder-policy"), "require-corp");
        assert_eq!(header("cross-origin-opener-policy"), "same-origin");
        assert_eq!(header("cross-origin-resource-policy"), "same-origin");
        assert!(header("content-security-policy").contains(&format!(
            "frame-ancestors 'self' http://127.0.0.1:{};",
            served.port
        )));
        let script = fetch(&format!("/grok-viewer/{key}/core/rfb.js"), host.clone());
        assert_eq!(
            script.headers()["content-type"],
            "text/javascript; charset=utf-8"
        );
        for path in [
            format!("/grok-viewer/{key}/app/ui.js"),
            "/api/grok/accounts".to_string(),
        ] {
            let refused = fetch(&path, host.clone());
            assert_eq!(refused.status(), 404, "{path}");
        }
        let expired = fetch(&format!("/grok-viewer/{}/index.html", "c".repeat(32)), host);
        assert_eq!(expired.status(), 404);
        // On the window's own host the viewer is not served.
        let own = fetch(
            &format!("/grok-viewer/{key}/index.html"),
            format!("127.0.0.1:{}", served.port),
        );
        assert_ne!(
            own.headers()
                .get("content-type")
                .map(|v| v.to_str().unwrap()),
            Some("text/html; charset=utf-8")
        );
    }
}
