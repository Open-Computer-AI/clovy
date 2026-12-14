//! Voice and transcription (G12): a voice call's short-lived credential and session, its
//! tools, and Grok's speech-to-text for dictation.
//!
//! Ports `start_grok_voice`, `grok_voice_tool` and `end_grok_voice` in
//! `agent-hub/inbox_server.py`, `voice_session`, `voice_tool` and `transcribe` in
//! `agent-hub/grok_nuncio.py`, `agent-hub/grok_voice.mjs` and the worker's
//! `transcribeWithGrok` in `agent-hub/bridge_worker.mjs`. The call's audio runs in the
//! window, which opens the voice socket itself.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;

use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;

use super::actions::all;
use super::*;

const VOICE_TOOLS: [&str; 1] = ["search_conversations"];
const VOICE_CALL: Duration = Duration::from_secs(20);
const TOOL_LIMIT: usize = 512;
const INPUT_LIMIT: usize = 60_000;
const OUTPUT_LIMIT: usize = 65_000;
const TRANSCRIBE_LIMIT: Duration = Duration::from_secs(18);
const AUDIO_CHUNK: usize = 48_000;
const ONLY_TOOLS: &str =
    "\n\nUse only tools included in this voice session. Other native tools are unavailable.";

const NO_REACH: &str = "Grok voice could not reach the selected bot.";
const UNUSABLE: &str = "Grok did not return a usable voice session.";
const CHANGED: &str = "This bot changed while Grok voice was starting.";
const REPLACED: &str = "A newer Grok voice call replaced this one.";
const BAD_ENDPOINT: &str = "Grok returned an unsupported voice endpoint.";
const BAD_CREDENTIAL: &str = "The Grok voice credential was incomplete.";
const NO_EXPIRY: &str = "The Grok voice credential had no expiry.";
const BAD_SESSION: &str = "The Grok voice session was incomplete.";
const NEED_BOT: &str = "A selected Grok Bot is required.";
const BAD_TOOL: &str = "The Grok voice tool request is invalid.";
const EXPIRED: &str = "This Grok voice call has expired.";
const INACTIVE: &str = "This Grok voice call is no longer active.";
const UNDECLARED: &str = "Grok requested a tool that this bot did not declare.";
const HANDLED: &str = "This Grok voice tool call was already handled.";
const AT_LIMIT: &str = "This Grok voice call has reached its tool limit.";
const UNSUPPORTED_TOOL: &str = "This Grok voice tool is not supported in Clovy yet.";
const BAD_RESULT: &str = "Grok returned an invalid voice tool result.";
const EMPTY_RESULT: &str = "Grok returned an empty voice tool result.";
const BIG_RESULT: &str = "Grok returned an oversized voice tool result.";
const NO_TRANSCRIBE_BOT: &str = "Connect a Grok account to use Grok transcription.";
const NO_AUDIO: &str = "No audio was recorded.";
const NO_TRANSCRIBE_SESSION: &str = "Grok did not provide a voice transcription session.";
const TRANSCRIBE_SLOW: &str = "Grok transcription timed out.";
const TRANSCRIBE_DOWN: &str = "Grok transcription connection failed.";
const TRANSCRIBE_CLOSED: &str = "Grok transcription closed before finishing.";
const TRANSCRIBE_FAILED: &str = "Grok could not transcribe that audio.";

/// The one voice call a Clovy session has: the newest start wins.
#[derive(Default)]
pub struct Calls {
    attempt: u64,
    active: Option<Call>,
}

struct Call {
    agent: String,
    id: String,
    /// Unix seconds.
    expires: f64,
    tools: HashSet<String>,
    handled: HashSet<String>,
}

fn unix_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// JavaScript's `Number(x)` for a number or a non-blank string; NaN otherwise.
fn loose_number(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(text @ Value::String(s)) if !s.trim().is_empty() => {
            files::js_number(Some(text)).unwrap_or(f64::NAN)
        }
        _ => f64::NAN,
    }
}

/// A JSON number: an integer when it is one.
fn as_json(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9.0e15 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

/// `voiceCredentialPayload`.
fn credential(raw: &Value) -> Result<Value, GrokError> {
    let text = |key: &str| raw.get(key).and_then(Value::as_str);
    let (Some(secret), Some(address), Some(model)) =
        (text("clientSecret"), text("websocketUrl"), text("model"))
    else {
        return Err(refused(BAD_CREDENTIAL));
    };
    if secret.is_empty() {
        return Err(refused(BAD_CREDENTIAL));
    }
    let url = reqwest::Url::parse(address).map_err(|_| refused(BAD_ENDPOINT))?;
    let fine = url.scheme() == "wss"
        && url.host_str() == Some("api.x.ai")
        && url.port().is_none_or(|port| port == 443)
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none_or(str::is_empty);
    if !fine {
        return Err(refused(BAD_ENDPOINT));
    }
    let expires = loose_number(raw.get("expiresAtUnixSeconds"));
    if !expires.is_finite() {
        return Err(refused(NO_EXPIRY));
    }
    Ok(
        json!({"clientSecret": secret, "expiresAtUnixSeconds": as_json(expires),
              "model": model, "websocketUrl": url.to_string()}),
    )
}

/// `voiceSessionPayload`.
fn session(raw: &Value) -> Result<Map<String, Value>, GrokError> {
    let raw = raw.as_object().ok_or_else(|| refused(BAD_SESSION))?;
    let (Some(Value::String(instructions)), Some(Value::Array(tools))) =
        (raw.get("instructions"), raw.get("tools"))
    else {
        return Err(refused(BAD_SESSION));
    };
    let tools: Vec<Value> = tools
        .iter()
        .filter(|tool| tool.get("name").is_some_and(Value::is_string))
        .cloned()
        .collect();
    let mut out = Map::new();
    out.insert("instructions".into(), json!(instructions));
    out.insert("tools".into(), Value::Array(tools));
    if let Some(Value::String(voice)) = raw.get("voice") {
        out.insert("voice".into(), json!(voice));
    }
    if let Some(Value::String(greeting)) = raw.get("greeting").and_then(|g| g.get("direction")) {
        if !greeting.is_empty() {
            out.insert("greeting".into(), json!(greeting));
        }
    }
    let grace = loose_number(raw.get("userFirstGraceMs"));
    if grace.is_finite() {
        out.insert("userFirstGraceMs".into(), as_json(grace));
    }
    Ok(out)
}

/// Constant-time string equality, as `secrets.compare_digest`.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |diff, (x, y)| diff | (x ^ y))
            == 0
}

fn tool_id(text: &str, most: usize) -> bool {
    (1..=most).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

impl Grok {
    /// `startVoiceSession`: a credential and the bot's voice session, asked at once.
    async fn voice_start(
        &self,
        account: &str,
        agent: &str,
        name: &str,
        language: &str,
    ) -> Result<(Value, Map<String, Value>), GrokError> {
        if name.is_empty() {
            return Err(refused(NEED_BOT));
        }
        let mint = json!({});
        let harness = json!({"agentId": agent, "agentName": name, "spokenLanguage": language});
        let calls = vec![
            Box::pin(self.call(account, "MintSandVoiceCallSecret", &mint, &[], VOICE_CALL))
                as Pin<Box<dyn Future<Output = Result<Value, Failure>> + Send + '_>>,
            Box::pin(self.call(
                account,
                "VoiceCallHarnessSession",
                &harness,
                &[],
                VOICE_CALL,
            )),
        ];
        let mut got = all(calls).await.into_iter();
        let (Some(Ok(minted)), Some(Ok(prepared))) = (got.next(), got.next()) else {
            return Err(refused(NO_REACH));
        };
        Ok((credential(&minted)?, session(&prepared)?))
    }

    /// `start_grok_voice`: the browser's credential and a session pinned to this bot.
    pub async fn voice_session(
        &self,
        route: &str,
        voice: Option<&str>,
        language: Option<&str>,
    ) -> Result<Value, Status> {
        let attempt = {
            let mut calls = lock(&self.voice);
            calls.attempt += 1;
            calls.active = None;
            calls.attempt
        };
        let (agent, account) = self.target(route)?;
        let name = {
            let state = lock(&self.state);
            state
                .bots
                .iter()
                .find(|(id, _)| id == &agent)
                .map(|(_, name)| name.clone())
                .unwrap_or_default()
        };
        let language = language.filter(|l| !l.is_empty()).unwrap_or("en");
        let (credential, mut session) = self.voice_start(&account, &agent, &name, language).await?;
        if let Some(voice) = voice.filter(|v| !v.is_empty()) {
            session.insert("voice".into(), json!(voice));
        }
        let expires = credential["expiresAtUnixSeconds"].as_f64().unwrap_or(0.0);
        if expires <= unix_now() + 5.0 {
            return Err(status(502, UNUSABLE));
        }
        let supported = |name: &str| name == "end_the_call" || VOICE_TOOLS.contains(&name);
        let declarations: Vec<Value> = session["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|tool| {
                tool.is_object()
                    && tool
                        .get("name")
                        .and_then(Value::as_str)
                        .is_some_and(supported)
            })
            .cloned()
            .collect();
        let tools: HashSet<String> = declarations
            .iter()
            .filter_map(|tool| tool.get("name").and_then(Value::as_str))
            .filter(|name| VOICE_TOOLS.contains(name))
            .map(String::from)
            .collect();
        let instructions = session["instructions"]
            .as_str()
            .unwrap_or("")
            .trim_end_matches(transcript::py_space)
            .to_string()
            + ONLY_TOOLS;
        let call_id = uuid_v4();
        {
            let state = lock(&self.state);
            if !state.has_bot(&agent) || state.resolve(route).ok().as_deref() != Some(&agent) {
                return Err(status(409, CHANGED));
            }
        }
        {
            let mut calls = lock(&self.voice);
            if calls.attempt != attempt {
                return Err(status(409, REPLACED));
            }
            calls.active = Some(Call {
                agent: agent.clone(),
                id: call_id.clone(),
                expires,
                tools,
                handled: HashSet::new(),
            });
        }
        let mut reply = Map::new();
        reply.insert("instructions".into(), json!(instructions));
        reply.insert("tools".into(), Value::Array(declarations));
        if let Some(Value::String(voice)) = session.get("voice") {
            reply.insert("voice".into(), json!(voice));
        }
        if let Some(Value::String(greeting)) = session.get("greeting") {
            let cut: String = greeting.chars().take(8000).collect();
            reply.insert("greeting".into(), json!(cut));
        }
        if let Some(grace) = session.get("userFirstGraceMs").and_then(Value::as_f64) {
            reply.insert(
                "userFirstGraceMs".into(),
                json!((grace.trunc() as i64).clamp(0, 10_000)),
            );
        }
        Ok(json!({"callId": call_id, "credential": credential, "session": reply}))
    }

    /// `grok_voice_tool`: one tool call of the active call, for the bot it started with.
    pub async fn voice_tool(&self, body: &Map<String, Value>) -> Result<Value, Status> {
        let text = |key: &str| body.get(key).and_then(Value::as_str);
        let call_ok = text("callId").is_some_and(|id| {
            id.len() == 36
                && id
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-'))
        });
        let input = body.get("input").filter(|input| input.is_object());
        let fine = call_ok
            && text("toolCallId").is_some_and(|id| tool_id(id, 200))
            && text("name").is_some_and(|name| tool_id(name, 64))
            && input.is_some_and(|input| transcript::py_dumps_len(input) <= INPUT_LIMIT);
        let (true, Some(call_id), Some(tool_call), Some(name), Some(input)) = (
            fine,
            text("callId"),
            text("toolCallId"),
            text("name"),
            input,
        ) else {
            return Err(status(400, BAD_TOOL));
        };
        let agent = {
            let mut calls = lock(&self.voice);
            let expired = calls
                .active
                .as_ref()
                .is_none_or(|active| unix_now() >= active.expires);
            if expired {
                calls.active = None;
                return Err(status(409, EXPIRED));
            }
            let active = calls.active.as_mut().ok_or_else(|| status(409, EXPIRED))?;
            if call_id != active.id {
                return Err(status(409, INACTIVE));
            }
            if !active.tools.contains(name) {
                return Err(status(403, UNDECLARED));
            }
            if active.handled.contains(tool_call) {
                return Err(status(409, HANDLED));
            }
            if active.handled.len() >= TOOL_LIMIT {
                return Err(status(429, AT_LIMIT));
            }
            active.handled.insert(tool_call.into());
            active.agent.clone()
        };
        if !VOICE_TOOLS.contains(&name) {
            return Err(refused(UNSUPPORTED_TOOL).into());
        }
        let account = {
            let state = lock(&self.state);
            if !state.has_bot(&agent) {
                return Err(refused(GONE).into());
            }
            state.account_of(&agent)
        };
        let request = json!({"agentId": agent, "callId": call_id, "name": name, "input": input,
                             "line": {"theyJustTalked": true, "newsOwed": false,
                                      "receiptOwed": false, "alreadySpokeThisTurn": false}});
        let result = self
            .call(&account, "VoiceCallHarnessTool", &request, &[], VOICE_CALL)
            .await
            .map_err(|_| refused(NO_REACH))?;
        if !result.is_object() {
            return Err(refused(BAD_RESULT).into());
        }
        let kind = match result.get("kind") {
            Some(Value::String(kind)) => match kind.as_str() {
                "served" | "VOICE_CALL_HARNESS_TOOL_OUTCOME_KIND_SERVED" => Some("served"),
                "unknown_tool" | "VOICE_CALL_HARNESS_TOOL_OUTCOME_KIND_UNKNOWN_TOOL" => {
                    Some("unknown_tool")
                }
                "invalid_input" | "VOICE_CALL_HARNESS_TOOL_OUTCOME_KIND_INVALID_INPUT" => {
                    Some("invalid_input")
                }
                _ => None,
            },
            Some(Value::Number(n)) => match n.as_i64() {
                Some(1) => Some("served"),
                Some(2) => Some("unknown_tool"),
                Some(3) => Some("invalid_input"),
                _ => None,
            },
            _ => None,
        };
        let output = if kind == Some("served") {
            result.get("output").cloned().unwrap_or(Value::Null)
        } else {
            json!({"ok": false, "error": "Voice search failed."})
        };
        if output.is_null() {
            return Err(refused(EMPTY_RESULT).into());
        }
        if transcript::py_dumps_len(&output) > OUTPUT_LIMIT {
            return Err(refused(BIG_RESULT).into());
        }
        Ok(json!({ "output": output }))
    }

    /// `end_grok_voice`.
    pub fn end_voice(&self, call_id: &str) -> Value {
        let mut calls = lock(&self.voice);
        if calls
            .active
            .as_ref()
            .is_some_and(|active| same(&active.id, call_id))
        {
            calls.active = None;
        }
        json!({"ended": true})
    }

    /// `transcribe`: 24 kHz mono PCM16 through Grok's `grok-transcribe` session, with the
    /// chat's bot, else the primary, else the first.
    pub async fn transcribe(
        &self,
        pcm_base64: &str,
        route: &str,
        language: &str,
    ) -> Result<Value, GrokError> {
        let (agent, name, account) = {
            let state = lock(&self.state);
            let agent = state
                .resolve(route)
                .ok()
                .or_else(|| state.agent.clone().filter(|a| state.has_bot(a)))
                .or_else(|| state.bots.first().map(|(id, _)| id.clone()))
                .ok_or_else(|| refused(NO_TRANSCRIBE_BOT))?;
            let name = state
                .bots
                .iter()
                .find(|(id, _)| id == &agent)
                .map_or_else(|| "Grok Bot".to_string(), |(_, name)| name.clone());
            let account = state.account_of(&agent);
            (agent, name, account)
        };
        let language = if language.is_empty() { "en" } else { language };
        let pcm = transcript::loose_base64(pcm_base64);
        if pcm.is_empty() {
            return Err(refused(NO_AUDIO));
        }
        let name = if name.is_empty() {
            "Grok Bot".into()
        } else {
            name
        };
        let (credential, _) = self.voice_start(&account, &agent, &name, language).await?;
        let text = |key: &str| credential.get(key).and_then(Value::as_str).unwrap_or("");
        let (address, secret, model) = (text("websocketUrl"), text("clientSecret"), text("model"));
        if address.is_empty() || secret.is_empty() {
            return Err(refused(NO_TRANSCRIBE_SESSION));
        }
        let mut url = reqwest::Url::parse(address).map_err(|_| refused(BAD_ENDPOINT))?;
        if url.scheme() != "wss" || url.host_str() != Some("api.x.ai") {
            return Err(refused(BAD_ENDPOINT));
        }
        if !model.is_empty() {
            let kept: Vec<(String, String)> = url
                .query_pairs()
                .filter(|(key, _)| key != "model")
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect();
            url.query_pairs_mut()
                .clear()
                .extend_pairs(kept)
                .append_pair("model", model);
        }
        let hint: String = language.chars().take(12).collect();
        let target = self.relayed(&url, true);
        let heard = self.listen(&target, secret, &pcm, &hint);
        let text = match tokio::time::timeout(TRANSCRIBE_LIMIT, heard).await {
            Ok(heard) => heard?,
            Err(_) => return Err(refused(TRANSCRIBE_SLOW)),
        };
        Ok(json!({"text": transcript::strip(&text), "provider": "grok"}))
    }

    /// One transcription socket: the session, the audio, then the transcript.
    async fn listen(
        &self,
        url: &str,
        secret: &str,
        pcm: &[u8],
        hint: &str,
    ) -> Result<String, GrokError> {
        use base64::Engine;
        let down = || refused(TRANSCRIBE_DOWN);
        let stream = crate::dot::live::open(url).await.ok_or_else(down)?;
        let mut request = url.into_client_request().map_err(|_| down())?;
        let protocol =
            HeaderValue::from_str(&format!("xai-client-secret.{secret}")).map_err(|_| down())?;
        request
            .headers_mut()
            .insert("sec-websocket-protocol", protocol);
        let (mut ws, _) = tokio_tungstenite::client_async(request, stream)
            .await
            .map_err(|_| down())?;
        let update = json!({"type": "session.update", "session": {"turn_detection": null,
            "audio": {"input": {"format": {"type": "audio/pcm", "rate": 24000},
                                "transcription": {"model": "grok-transcribe", "language_hint": hint}}}}});
        ws.send(Message::Text(update.to_string().into()))
            .await
            .map_err(|_| down())?;
        let mut partial = String::new();
        let trim = |text: &str| {
            text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
                .to_string()
        };
        loop {
            let text = match ws.next().await {
                Some(Ok(Message::Text(text))) => text.as_str().to_string(),
                Some(Ok(Message::Close(_))) | None => {
                    let _ = ws.close(None).await;
                    return match trim(&partial) {
                        text if !text.is_empty() => Ok(text),
                        _ => Err(refused(TRANSCRIBE_CLOSED)),
                    };
                }
                Some(Err(_)) => return Err(down()),
                Some(Ok(_)) => continue,
            };
            let Ok(event) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            match event.get("type").and_then(Value::as_str) {
                Some("session.updated") => {
                    for chunk in pcm.chunks(AUDIO_CHUNK) {
                        let audio = base64::engine::general_purpose::STANDARD.encode(chunk);
                        let append = json!({"type": "input_audio_buffer.append", "audio": audio});
                        ws.send(Message::Text(append.to_string().into()))
                            .await
                            .map_err(|_| down())?;
                    }
                    let commit = json!({"type": "input_audio_buffer.commit"});
                    ws.send(Message::Text(commit.to_string().into()))
                        .await
                        .map_err(|_| down())?;
                }
                Some("conversation.item.input_audio_transcription.delta") => {
                    if let Some(delta) = event.get("delta").and_then(Value::as_str) {
                        partial.push_str(delta);
                    }
                }
                Some("conversation.item.input_audio_transcription.completed") => {
                    let full = event
                        .get("transcript")
                        .and_then(Value::as_str)
                        .map(trim)
                        .filter(|text| !text.is_empty());
                    let _ = ws.close(None).await;
                    return Ok(full.unwrap_or_else(|| trim(&partial)));
                }
                Some("conversation.item.input_audio_transcription.failed" | "error") => {
                    let message = event.get("error").and_then(|e| e.get("message"));
                    let text = match message {
                        Some(Value::String(text)) if !text.is_empty() => text.clone(),
                        Some(other @ Value::Number(_)) => other.to_string(),
                        _ => TRANSCRIBE_FAILED.into(),
                    };
                    let _ = ws.close(None).await;
                    return Err(GrokError(text));
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use crate::dot::fake::{Reply, Seen};
    use base64::Engine;

    fn backend(address: &'static str) -> impl Fn(&Seen) -> Reply + Send + Sync {
        move |seen| match method(seen) {
            "ListGrokBotAgents" => agents(&[(MAIN, "Grok Bot"), (WORK, "Work")]),
            "MintSandVoiceCallSecret" => Reply::json(
                200,
                json!({"clientSecret": "secret-1", "websocketUrl": address, "model": "grok-voice",
                       "expiresAtUnixSeconds": (unix_now() as i64 + 600).to_string()}),
            ),
            "VoiceCallHarnessSession" => Reply::json(
                200,
                json!({"instructions": "Be kind.  \n", "voice": "eve",
                       "tools": [{"name": "search_conversations"}, {"name": "end_the_call"},
                                 {"name": "open_door"}, {"nope": 1}],
                       "greeting": {"direction": "Say hi"}, "userFirstGraceMs": 20000}),
            ),
            "VoiceCallHarnessTool" => Reply::json(
                200,
                json!({"kind": "VOICE_CALL_HARNESS_TOOL_OUTCOME_KIND_SERVED", "output": {"hits": []}}),
            ),
            "WatchGrokBotTranscripts" => hold(),
            _ => Reply::json(200, json!({})),
        }
    }

    fn tool(call: &str, id: &str, name: &str) -> Map<String, Value> {
        json!({"callId": call, "toolCallId": id, "name": name, "input": {"query": "plans"}})
            .as_object()
            .unwrap()
            .clone()
    }

    #[test]
    fn a_voice_session_keeps_only_the_tools_clovy_serves_and_checks_each_call() {
        let world = world(&[], true, backend("wss://api.x.ai/v1/realtime"));
        let rt = runtime();
        probe(&rt, &world.grok);
        let grok = &world.grok;
        let started = rt
            .block_on(grok.voice_session(&format!("grok-{WORK}"), Some("ara"), None))
            .unwrap();
        let session = &started["session"];
        assert_eq!(
            session["instructions"],
            json!(format!("Be kind.{ONLY_TOOLS}"))
        );
        assert_eq!(
            session["tools"],
            json!([{"name": "search_conversations"}, {"name": "end_the_call"}])
        );
        assert_eq!(session["voice"], json!("ara"));
        assert_eq!(session["greeting"], json!("Say hi"));
        assert_eq!(session["userFirstGraceMs"], json!(10000));
        assert_eq!(started["credential"]["clientSecret"], json!("secret-1"));
        let harness = world
            .fake
            .seen()
            .into_iter()
            .find(|s| method(s) == "VoiceCallHarnessSession")
            .unwrap();
        let harness: Value = serde_json::from_str(&harness.body).unwrap();
        assert_eq!(
            harness,
            json!({"agentId": WORK, "agentName": "Work", "spokenLanguage": "en"})
        );

        let call = started["callId"].as_str().unwrap().to_string();
        let output = rt
            .block_on(grok.voice_tool(&tool(&call, "t1", "search_conversations")))
            .unwrap();
        assert_eq!(output, json!({"output": {"hits": []}}));
        let code = |body: Map<String, Value>| rt.block_on(grok.voice_tool(&body)).unwrap_err().0;
        assert_eq!(code(tool(&call, "t1", "search_conversations")), 409);
        assert_eq!(code(tool(&call, "t2", "open_door")), 403);
        assert_eq!(code(tool(&call, "t 3", "search_conversations")), 400);
        let other = "00000000-0000-0000-0000-000000000000";
        assert_eq!(code(tool(other, "t4", "search_conversations")), 409);
        // Ending another call leaves this one on.
        assert_eq!(grok.end_voice(other), json!({"ended": true}));
        rt.block_on(grok.voice_tool(&tool(&call, "t5", "search_conversations")))
            .unwrap();
        grok.end_voice(&call);
        let ended = rt
            .block_on(grok.voice_tool(&tool(&call, "t6", "search_conversations")))
            .unwrap_err();
        assert_eq!((ended.0, ended.1.as_str()), (409, EXPIRED));
    }

    #[test]
    fn a_voice_endpoint_off_x_ai_is_refused() {
        let world = world(&[], true, backend("wss://evil.example.com/v1/realtime"));
        let rt = runtime();
        probe(&rt, &world.grok);
        let error = rt
            .block_on(world.grok.voice_session("grok", None, None))
            .unwrap_err();
        assert_eq!(error.1, BAD_ENDPOINT);
    }

    /// A transcription socket: it checks the client secret, waits for the audio, and
    /// answers with a transcript.
    fn socket(rt: &tokio::runtime::Runtime) -> (String, Arc<Mutex<Vec<Value>>>) {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
        let listener = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let address = format!("ws://{}", listener.local_addr().unwrap());
        let heard: Arc<Mutex<Vec<Value>>> = Arc::default();
        let log = heard.clone();
        rt.spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let check = |request: &Request, mut response: Response| {
                let protocol = request.headers().get("sec-websocket-protocol").cloned();
                assert_eq!(
                    protocol.as_ref().and_then(|p| p.to_str().ok()),
                    Some("xai-client-secret.secret-1")
                );
                assert!(request.uri().to_string().contains("model=grok-voice"));
                if let Some(protocol) = protocol {
                    response.headers_mut().insert("sec-websocket-protocol", protocol);
                }
                Ok(response)
            };
            let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(stream, check).await else {
                return;
            };
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let event: Value = serde_json::from_str(text.as_str()).unwrap();
                log.lock().unwrap().push(event.clone());
                let reply = match event["type"].as_str() {
                    Some("session.update") => vec![json!({"type": "session.updated"})],
                    Some("input_audio_buffer.commit") => vec![
                        json!({"type": "conversation.item.input_audio_transcription.delta", "delta": "Hel"}),
                        json!({"type": "conversation.item.input_audio_transcription.completed",
                               "transcript": "  Hello there "}),
                    ],
                    _ => Vec::new(),
                };
                for event in reply {
                    let _ = ws.send(Message::Text(event.to_string().into())).await;
                }
            }
        });
        (address, heard)
    }

    #[test]
    fn grok_transcribes_recorded_audio_over_its_voice_socket() {
        let rt = runtime();
        let (address, heard) = socket(&rt);
        let world = world_with(
            &[],
            true,
            backend("wss://api.x.ai/v1/realtime?model=old"),
            |config| {
                if let Some(relay) = config.relay.as_mut() {
                    relay.ws = address;
                }
            },
        );
        probe(&rt, &world.grok);
        let pcm = base64::engine::general_purpose::STANDARD.encode(vec![7u8; 50_000]);
        let text = rt
            .block_on(world.grok.transcribe(&pcm, "grok", "de"))
            .unwrap();
        assert_eq!(text, json!({"text": "Hello there", "provider": "grok"}));
        let heard = heard.lock().unwrap().clone();
        assert_eq!(
            heard[0]["session"]["audio"]["input"]["transcription"],
            json!({"model": "grok-transcribe", "language_hint": "de"})
        );
        let appended: Vec<usize> = heard
            .iter()
            .filter(|event| event["type"] == json!("input_audio_buffer.append"))
            .map(|event| {
                base64::engine::general_purpose::STANDARD
                    .decode(event["audio"].as_str().unwrap())
                    .unwrap()
                    .len()
            })
            .collect();
        assert_eq!(appended, vec![48_000, 2_000]);
        let error = rt
            .block_on(world.grok.transcribe("", "grok", "en"))
            .unwrap_err();
        assert_eq!(error.0, NO_AUDIO);
    }
}
