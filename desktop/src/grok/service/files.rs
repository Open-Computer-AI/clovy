//! Files (G8): opening a file a bot posted or received, and sending one.
//!
//! Ports `open_file` and `send_attachment` in `agent-hub/grok_nuncio.py`, `readFile` in
//! `agent-hub/grok_reader.mjs` and `agent-hub/grok_attachment.mjs`.

use sha2::{Digest, Sha256};

use super::*;
use crate::dot::service::open_private_file;

const FILE_LIMIT: u64 = 50 << 20;
const CHUNK: usize = 1 << 20;
const READ_CALL: Duration = Duration::from_secs(20);
const READ_ALL: Duration = Duration::from_secs(180);
const UPLOAD_CALL: Duration = Duration::from_secs(10);
const UPLOAD_ALL: Duration = Duration::from_secs(210);
const PUT_TIMEOUT: Duration = Duration::from_secs(45);
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const SENDS_KEPT: usize = 100;

pub const CANNOT_OPEN: &str = "Clovy cannot open this file. Open it in Grok's app.";
const NO_SIZE: &str = "Grok did not say how big the file is.";
const TOO_BIG: &str = "This file is larger than 50 MiB. Open it in Grok's app.";
const CUT: &str = "Grok sent an incomplete file. Try again.";
const BUSY: &str = "Wait for Grok to finish its current turn before sending a file.";
const NO_STORAGE: &str = "Grok's attachment storage is unavailable for this chat.";
const NOT_COMMITTED: &str = "Grok did not commit the complete attachment.";
const DECLINED: &str =
    "Grok declined this attachment. Check the file type, size, and storage quota.";
const OTHER_MODE: &str =
    "Open this bot in Grok to send files that require a different upload mode.";
const BAD_PUT_URL: &str = "Grok returned an unsupported attachment upload URL.";
const PUT_REJECTED: &str = "Grok's file store rejected the upload.";
const NOT_COMPLETED: &str = "Grok did not confirm the attachment upload.";
const NOT_CONFIRMED: &str = "Grok did not confirm the send. Check the chat before retrying.";
const ATTACHMENT_REFUSED: &str = "Grok refused the attachment message.";
const UPLOAD_SLOW: &str = "Grok timed out. Check the chat before retrying the attachment.";
const UPLOAD_FAILED: &str = "Grok could not upload this file.";

/// `BOT_FILE`: one of this bot's own files, `/home/box/agent-data/agents/<agent>/
/// (assets|attachments)/<name>`, never `.` or `..`.
pub(crate) fn bot_file(agent: &str, path: &str) -> bool {
    let prefix = format!("/home/box/agent-data/agents/{agent}/");
    let Some(rest) = path.strip_prefix(&prefix) else {
        return false;
    };
    let name = rest
        .strip_prefix("assets/")
        .or_else(|| rest.strip_prefix("attachments/"));
    name.is_some_and(|name| !name.is_empty() && !name.contains('/') && name != "." && name != "..")
}

/// JavaScript's `Number(value)`, None for NaN.
pub(crate) fn js_number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Null => Some(0.0),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let s = s.trim();
            if s.is_empty() {
                return Some(0.0);
            }
            if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                return u64::from_str_radix(hex, 16).ok().map(|n| n as f64);
            }
            match s {
                "Infinity" | "+Infinity" => Some(f64::INFINITY),
                "-Infinity" => Some(f64::NEG_INFINITY),
                _ if s.contains(['i', 'n', 'N', 'I']) => None,
                _ => s.parse::<f64>().ok(),
            }
        }
        Value::Array(items) if items.is_empty() => Some(0.0),
        _ => None,
    }
}

/// An upload target Grok may name: https, no user info, a dotted name that is not an IP
/// address or a local one.
fn put_target(url: &str) -> Option<reqwest::Url> {
    let target = reqwest::Url::parse(url).ok()?;
    let host = target
        .host_str()?
        .trim_start_matches('[')
        .trim_end_matches(']');
    let lower = host.to_ascii_lowercase();
    let local = [".localhost", ".local", ".internal"]
        .iter()
        .any(|end| lower.ends_with(end) || lower.ends_with(&format!("{end}.")));
    let ip = host.parse::<std::net::IpAddr>().is_ok();
    (target.scheme() == "https"
        && target.username().is_empty()
        && target.password().is_none()
        && !ip
        && host.contains('.')
        && !local)
        .then_some(target)
}

impl Grok {
    /// Where a request to `url` goes: there, or in tests to the relay with the same path
    /// and query.
    pub(super) fn relayed(&self, url: &reqwest::Url, socket: bool) -> String {
        let Some(relay) = &self.config.relay else {
            return url.to_string();
        };
        let origin = if socket { &relay.ws } else { &relay.http };
        match url.query() {
            Some(query) => format!("{origin}{}?{query}", url.path()),
            None => format!("{origin}{}", url.path()),
        }
    }

    /// `open_file`: downloads one of the bot's own files privately and opens it.
    pub async fn open_file(&self, route: &str, entry: &str) -> Result<Value, GrokError> {
        let (agent, account) = self.target(route)?;
        let row = self.known_row(&agent, entry).unwrap_or(Value::Null);
        let field = |part: &str, key: &str| -> Option<String> {
            match row.get(part).and_then(|value| value.get(key)) {
                Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
                _ => None,
            }
        };
        let (path, name) = match field("reply", "path") {
            Some(path) => (Some(path), field("reply", "fileName")),
            None => (field("raw", "file_path"), field("raw", "file_name")),
        };
        let (Some(path), Some(name)) = (path, name) else {
            return Err(refused(CANNOT_OPEN));
        };
        if !bot_file(&agent, &path) {
            return Err(refused(CANNOT_OPEN));
        }
        let read = self.read_file(&account, &agent, &path);
        let data = match tokio::time::timeout(READ_ALL, read).await {
            Ok(read) => read?,
            Err(_) => return Err(refused(SLOW)),
        };
        let root = self.config.files_dir.clone();
        let key = format!("{agent}/{entry}");
        let run = self.config.run.clone();
        tokio::task::spawn_blocking(move || open_private_file(&root, &key, &name, &data, &*run))
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(|| refused(CANNOT_OPEN))
    }

    /// `readFile`: the file's size, then 1 MiB chunks, each exactly as long as asked.
    async fn read_file(
        &self,
        account: &str,
        agent: &str,
        path: &str,
    ) -> Result<Vec<u8>, GrokError> {
        let unreached = |_| refused(UNREACHED);
        let head = self
            .call(
                account,
                "ReadGrokBotAgentAttachmentChunk",
                &json!({"agentId": agent, "path": path}),
                &[],
                READ_CALL,
            )
            .await
            .map_err(unreached)?;
        let size = js_number(head.get("totalSize")).unwrap_or(f64::NAN);
        if !(size.fract() == 0.0 && (0.0..9_007_199_254_740_992.0).contains(&size)) {
            return Err(refused(NO_SIZE));
        }
        if size > FILE_LIMIT as f64 {
            return Err(refused(TOO_BIG));
        }
        let size = size as usize;
        let mut data = Vec::with_capacity(size);
        while data.len() < size {
            let length = CHUNK.min(size - data.len());
            let chunk = self
                .call(
                    account,
                    "ReadGrokBotAgentAttachmentChunk",
                    &json!({"agentId": agent, "path": path, "offset": data.len(), "length": length}),
                    &[],
                    READ_CALL,
                )
                .await
                .map_err(unreached)?;
            let bytes = match chunk.get("data") {
                Some(Value::String(text)) => transcript::loose_base64(text),
                _ => Vec::new(),
            };
            if bytes.len() != length {
                return Err(refused(CUT));
            }
            data.extend(bytes);
        }
        Ok(data)
    }

    /// `send_attachment`: one file with an optional caption, uploaded the way Grok asks,
    /// then sent as a message whose echo will carry the file's name.
    pub async fn send_attachment(
        &self,
        route: &str,
        text: &str,
        name: &str,
        data: Vec<u8>,
    ) -> Result<Value, GrokError> {
        let (agent, account) = self.target(route)?;
        let nonce = uuid_v4();
        {
            let mut state = lock(&self.state);
            if state.sends.len() >= SENDS_KEPT {
                state.sends.pop_front();
            }
            state
                .sends
                .push_back((agent.clone(), nonce.clone(), name.into()));
        }
        let upload = self.upload_and_send(&account, &agent, &nonce, name, text, &data);
        match tokio::time::timeout(UPLOAD_ALL, upload).await {
            Ok(Ok(())) => Ok(json!({"queued": false, "sentMessageId": nonce})),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(refused(UPLOAD_SLOW)),
        }
    }

    /// The bot must be idle: not running, not waiting on someone, not handing off.
    async fn idle(&self, account: &str, agent: &str) -> Result<(), GrokError> {
        let raw = self
            .call(
                account,
                "ListGrokBotAgentStatuses",
                &json!({"agentIds": [agent]}),
                &[],
                BUSY_TIMEOUT,
            )
            .await
            .map_err(|_| refused(UPLOAD_FAILED))?;
        let found = transcript::statuses(&raw)
            .into_iter()
            .find(|(id, _)| id.eq_ignore_ascii_case(agent));
        match found {
            Some((_, "idle")) => Ok(()),
            _ => Err(refused(BUSY)),
        }
    }

    async fn upload_and_send(
        &self,
        account: &str,
        agent: &str,
        nonce: &str,
        name: &str,
        text: &str,
        data: &[u8],
    ) -> Result<(), GrokError> {
        self.idle(account, agent).await?;
        let sha = Sha256::digest(data)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let path = self.upload(account, agent, name, &sha, data).await?;
        let body = json!({"agentId": agent, "sessionId": "", "messageId": nonce,
                          "text": if text.is_empty() { name } else { text },
                          "attachmentPaths": [path], "attachmentNames": [name],
                          "sentAtMs": crate::grok::accounts::now_ms().to_string()});
        let sent = self
            .call(account, "SendGrokBotUserMessage", &body, &[], UPLOAD_CALL)
            .await
            .map_err(|_| refused(NOT_CONFIRMED))?;
        if sent
            .get("delivery")
            .and_then(Value::as_str)
            .is_some_and(|delivery| delivery.ends_with("REFUSED"))
        {
            return Err(refused(ATTACHMENT_REFUSED));
        }
        if sent.get("dispatched") != Some(&Value::Bool(true)) {
            return Err(refused(NOT_CONFIRMED));
        }
        Ok(())
    }

    /// `uploadAttachment`: the uploaded file's path (chunks into the bot's box) or alias
    /// (one PUT to Grok's file store).
    async fn upload(
        &self,
        account: &str,
        agent: &str,
        name: &str,
        sha: &str,
        data: &[u8],
    ) -> Result<String, GrokError> {
        let failed = |_| refused(UPLOAD_FAILED);
        let begin = json!({"agentId": agent, "sessionId": "", "fileName": name,
                           "sizeBytes": data.len().to_string(), "sha256Hex": sha,
                           "supportsStoreAttachmentRefs": true, "supportsMultipart": false});
        let start = self
            .call(
                account,
                "BeginGrokBotAttachmentUpload",
                &begin,
                &[],
                UPLOAD_CALL,
            )
            .await
            .map_err(failed)?;
        let mode = match start.get("mode") {
            Some(Value::String(mode)) => {
                let mode = mode
                    .strip_prefix("GROK_BOT_ATTACHMENT_UPLOAD_MODE_")
                    .unwrap_or(mode);
                match mode {
                    "USE_BOX" => 1,
                    "SINGLE_PUT" => 2,
                    "REFUSED" => 4,
                    _ => 0,
                }
            }
            Some(Value::Number(n)) => match n.as_f64() {
                Some(f) if f == 1.0 || f == 2.0 || f == 4.0 => f as u8,
                _ => 0,
            },
            _ => 0,
        };
        if mode == 1 {
            let reason = start.get("useBoxReason").and_then(Value::as_str);
            if matches!(
                reason,
                Some("too_many_uploads" | "room_pending" | "team_unavailable")
            ) {
                return Err(refused(NO_STORAGE));
            }
            let path = self.upload_chunks(account, agent, name, sha, data).await?;
            self.idle(account, agent).await?;
            return Ok(path);
        }
        let token = match start.get("uploadToken") {
            Some(token) if transcript::js_truthy(Some(token)) => Some(token.clone()),
            _ => None,
        };
        let result = self
            .single_put(account, agent, mode, &start, token.as_ref(), data)
            .await;
        if let (Err(_), Some(token)) = (&result, &token) {
            let _ = self
                .call(
                    account,
                    "AbortGrokBotAttachmentUpload",
                    &json!({"uploadToken": token}),
                    &[],
                    UPLOAD_CALL,
                )
                .await;
        }
        result
    }

    async fn single_put(
        &self,
        account: &str,
        agent: &str,
        mode: u8,
        start: &Value,
        token: Option<&Value>,
        data: &[u8],
    ) -> Result<String, GrokError> {
        if mode == 4 {
            return Err(refused(DECLINED));
        }
        let put = start.get("put");
        let url = put.and_then(|put| put.get("url"));
        let (true, Some(token), true) = (mode == 2, token, transcript::js_truthy(url)) else {
            return Err(refused(OTHER_MODE));
        };
        let url = match url {
            Some(Value::String(url)) => put_target(url),
            _ => None,
        }
        .ok_or_else(|| refused(BAD_PUT_URL))?;
        let mut request = self
            .wire
            .http()
            .put(self.relayed(&url, false))
            .timeout(PUT_TIMEOUT)
            .body(data.to_vec());
        if let Some(headers) = put
            .and_then(|put| put.get("headers"))
            .and_then(Value::as_object)
        {
            for (key, value) in headers {
                let value = match value {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                request = request.header(key.as_str(), value);
            }
        }
        let sent = request.send().await.map_err(|_| refused(UPLOAD_FAILED))?;
        if !sent.status().is_success() {
            return Err(refused(PUT_REJECTED));
        }
        self.idle(account, agent).await?;
        let completed = self
            .call(
                account,
                "CompleteGrokBotAttachmentUpload",
                &json!({"uploadToken": token}),
                &[],
                UPLOAD_CALL,
            )
            .await
            .map_err(|_| refused(UPLOAD_FAILED))?;
        match completed.get("alias") {
            Some(Value::String(alias)) if !alias.is_empty() => Ok(alias.clone()),
            _ => Err(refused(NOT_COMPLETED)),
        }
    }

    /// `uploadChunks`: 1 MiB chunks into the bot's box; the last one names its path.
    async fn upload_chunks(
        &self,
        account: &str,
        agent: &str,
        name: &str,
        sha: &str,
        data: &[u8],
    ) -> Result<String, GrokError> {
        use base64::Engine;
        let upload = uuid_v4();
        let mut offset = 0;
        while offset < data.len() {
            let end = (offset + CHUNK).min(data.len());
            let body = json!({"agentId": agent, "sessionId": "", "uploadId": upload,
                              "fileName": name, "totalSize": data.len().to_string(),
                              "offset": offset.to_string(),
                              "data": base64::engine::general_purpose::STANDARD.encode(&data[offset..end]),
                              "sha256Hex": sha});
            let answer = self
                .call(
                    account,
                    "UploadGrokBotAgentAttachmentChunk",
                    &body,
                    &[],
                    UPLOAD_CALL,
                )
                .await
                .map_err(|_| refused(UPLOAD_FAILED))?;
            if end == data.len() {
                if let Some(Value::String(path)) = answer.get("path") {
                    if !path.is_empty() {
                        return Ok(path.clone());
                    }
                }
                break;
            }
            if js_number(answer.get("receivedBytes")) != Some(end as f64) {
                break;
            }
            offset = end;
        }
        Err(refused(NOT_COMMITTED))
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use crate::dot::fake::{Reply, Seen};
    use base64::Engine;

    fn own(name: &str) -> String {
        format!("/home/box/agent-data/agents/{MAIN}/assets/{name}")
    }

    fn posted(seq: u64, id: &str, path: &str, name: &str) -> Value {
        row(
            seq,
            id,
            json!({"kind": "send-message", "message": {"type": "attachment", "url": path, "file_name": name}}),
        )
    }

    fn b64(data: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(data)
    }

    /// One bot with three posted files: a good one, one too big, one Grok cuts short;
    /// and one that is another bot's.
    fn reader(seen: &Seen) -> Reply {
        match method(seen) {
            "ListGrokBotAgents" => agents(&[(MAIN, "Grok Bot")]),
            "ListGrokBotTranscriptEntries" => Reply::json(
                200,
                json!({"entries": [
                    posted(2, "good", &own("notes.txt"), "notes.txt"),
                    posted(3, "big", &own("big.bin"), "big.bin"),
                    posted(4, "cut", &own("cut.bin"), "cut.bin"),
                    posted(5, "theirs", &format!("/home/box/agent-data/agents/{OTHER}/assets/x.txt"), "x.txt"),
                ]}),
            ),
            "ReadGrokBotAgentAttachmentChunk" => {
                let body: Value = serde_json::from_str(&seen.body).unwrap();
                let path = body["path"].as_str().unwrap_or("");
                let head = body.get("offset").is_none();
                match (path.rsplit('/').next().unwrap_or(""), head) {
                    ("big.bin", true) => {
                        Reply::json(200, json!({"totalSize": (60u64 << 20).to_string()}))
                    }
                    (_, true) => Reply::json(200, json!({"totalSize": "5"})),
                    ("cut.bin", false) => Reply::json(200, json!({"data": b64(b"hey")})),
                    _ => Reply::json(200, json!({"data": b64(b"hello")})),
                }
            }
            "WatchGrokBotTranscripts" => hold(),
            _ => Reply::json(200, json!({})),
        }
    }

    #[test]
    fn a_posted_file_is_read_in_chunks_and_opened_privately() {
        let world = world(&[], true, reader);
        let rt = runtime();
        probe(&rt, &world.grok);
        rt.block_on(world.grok.history("grok", "10")).unwrap();
        let opened = rt.block_on(world.grok.open_file("grok", "good")).unwrap();
        assert_eq!(opened["name"], json!("notes.txt"));
        let saved: Vec<_> = walk(&world.dir.join("files"));
        assert_eq!(saved.len(), 1);
        assert_eq!(std::fs::read(&saved[0]).unwrap(), b"hello");
        let reads: Vec<Value> = world
            .fake
            .seen()
            .iter()
            .filter(|s| method(s) == "ReadGrokBotAgentAttachmentChunk")
            .map(|s| serde_json::from_str(&s.body).unwrap())
            .collect();
        assert_eq!(reads[1]["offset"], json!(0));
        assert_eq!(reads[1]["length"], json!(5));
        if cfg!(target_os = "macos") {
            assert!(world
                .programs
                .lines()
                .iter()
                .any(|line| line[0] == "/usr/bin/open"));
        }
        for (entry, text) in [
            ("big", TOO_BIG),
            ("cut", CUT),
            ("theirs", CANNOT_OPEN),
            ("unknown", CANNOT_OPEN),
        ] {
            let error = rt
                .block_on(world.grok.open_file("grok", entry))
                .unwrap_err();
            assert_eq!(error.0, text, "{entry}");
        }
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                found.extend(walk(&path));
            } else {
                found.push(path);
            }
        }
        found
    }

    use std::path::Path;

    /// An idle bot that takes uploads the way `mode` says.
    fn uploader(mode: &'static str) -> impl Fn(&Seen) -> Reply + Send + Sync {
        move |seen| match method(seen) {
            "ListGrokBotAgents" => agents(&[(MAIN, "Grok Bot")]),
            "ListGrokBotAgentStatuses" => {
                Reply::json(200, json!({"statuses": [{"agentId": MAIN}]}))
            }
            "BeginGrokBotAttachmentUpload" => match mode {
                "box" => Reply::json(
                    200,
                    json!({"mode": "GROK_BOT_ATTACHMENT_UPLOAD_MODE_USE_BOX"}),
                ),
                "full" => Reply::json(200, json!({"mode": 1, "useBoxReason": "room_pending"})),
                "refused" => Reply::json(200, json!({"mode": "REFUSED", "uploadToken": "t"})),
                _ => Reply::json(
                    200,
                    json!({"mode": 2, "uploadToken": "tok",
                    "put": {"url": "https://files.example.com/put/abc?sig=1",
                            "headers": {"content-type": "text/plain"}}}),
                ),
            },
            "UploadGrokBotAgentAttachmentChunk" => Reply::json(
                200,
                json!({"receivedBytes": "5", "path": format!("/home/box/agent-data/agents/{MAIN}/attachments/a.txt")}),
            ),
            "CompleteGrokBotAttachmentUpload" => Reply::json(200, json!({"alias": "store:abc"})),
            "SendGrokBotUserMessage" => Reply::json(200, json!({"dispatched": true})),
            "WatchGrokBotTranscripts" => hold(),
            _ if seen.method == "PUT" => Reply::json(200, json!({})),
            _ => Reply::json(200, json!({})),
        }
    }

    fn sent(world: &World) -> Value {
        let seen = world.fake.seen();
        let send = seen
            .iter()
            .find(|s| method(s) == "SendGrokBotUserMessage")
            .unwrap();
        serde_json::from_str(&send.body).unwrap()
    }

    #[test]
    fn an_attachment_goes_into_the_bots_box_then_is_sent_with_its_name() {
        let world = world(&[], true, uploader("box"));
        let rt = runtime();
        probe(&rt, &world.grok);
        let receipt = rt
            .block_on(
                world
                    .grok
                    .send_attachment("grok", "", "a.txt", b"hello".to_vec()),
            )
            .unwrap();
        assert_eq!(receipt["queued"], json!(false));
        let nonce = receipt["sentMessageId"].as_str().unwrap().to_string();
        let message = sent(&world);
        assert_eq!(message["messageId"], json!(nonce));
        assert_eq!(message["text"], json!("a.txt"));
        assert_eq!(message["attachmentNames"], json!(["a.txt"]));
        assert_eq!(
            message["attachmentPaths"][0].as_str().unwrap(),
            format!("/home/box/agent-data/agents/{MAIN}/attachments/a.txt")
        );
        let seen = world.fake.seen();
        let chunk = seen
            .iter()
            .find(|s| method(s) == "UploadGrokBotAgentAttachmentChunk")
            .unwrap();
        let chunk: Value = serde_json::from_str(&chunk.body).unwrap();
        assert_eq!(chunk["data"], json!(b64(b"hello")));
        assert_eq!(
            chunk["sha256Hex"],
            json!("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824")
        );
        // The echo of this send carries the file's name.
        assert!(lock(&world.grok.state)
            .sends
            .iter()
            .any(|(agent, sent, name)| agent == MAIN && sent == &nonce && name == "a.txt"));
    }

    #[test]
    fn a_single_put_upload_sends_the_stores_alias() {
        let world = world(&[], true, uploader("put"));
        let rt = runtime();
        probe(&rt, &world.grok);
        rt.block_on(
            world
                .grok
                .send_attachment("grok", "See this", "a.txt", b"hello".to_vec()),
        )
        .unwrap();
        let seen = world.fake.seen();
        let put = seen.iter().find(|s| s.method == "PUT").unwrap();
        assert_eq!(put.target, "/put/abc?sig=1");
        assert_eq!(put.body, "hello");
        assert_eq!(put.header("content-type"), Some("text/plain"));
        let message = sent(&world);
        assert_eq!(message["text"], json!("See this"));
        assert_eq!(message["attachmentPaths"], json!(["store:abc"]));
    }

    #[test]
    fn uploads_grok_turns_down_say_why() {
        let rt = runtime();
        for (mode, text) in [("full", NO_STORAGE), ("refused", DECLINED)] {
            let world = world(&[], true, uploader(mode));
            probe(&rt, &world.grok);
            let error = rt
                .block_on(
                    world
                        .grok
                        .send_attachment("grok", "", "a.txt", b"hello".to_vec()),
                )
                .unwrap_err();
            assert_eq!(error.0, text, "{mode}");
            assert!(world
                .fake
                .seen()
                .iter()
                .all(|s| method(s) != "SendGrokBotUserMessage"));
        }
        let refused = world(&[], true, uploader("refused"));
        probe(&rt, &refused.grok);
        let _ = rt.block_on(
            refused
                .grok
                .send_attachment("grok", "", "a.txt", b"x".to_vec()),
        );
        assert!(refused
            .fake
            .seen()
            .iter()
            .any(|s| method(s) == "AbortGrokBotAttachmentUpload"));
    }

    #[test]
    fn a_busy_bot_takes_no_file() {
        let world = world(&[], true, |seen: &Seen| match method(seen) {
            "ListGrokBotAgents" => agents(&[(MAIN, "Grok Bot")]),
            "ListGrokBotAgentStatuses" => Reply::json(
                200,
                json!({"statuses": [{"agentId": MAIN, "isRunning": true}]}),
            ),
            "WatchGrokBotTranscripts" => hold(),
            _ => Reply::json(200, json!({})),
        });
        let rt = runtime();
        probe(&rt, &world.grok);
        let error = rt
            .block_on(
                world
                    .grok
                    .send_attachment("grok", "", "a.txt", b"x".to_vec()),
            )
            .unwrap_err();
        assert_eq!(error.0, BUSY);
        assert!(world
            .fake
            .seen()
            .iter()
            .all(|s| method(s) != "BeginGrokBotAttachmentUpload"));
    }

    #[test]
    fn only_public_https_upload_targets_are_used() {
        assert!(put_target("https://files.example.com/a").is_some());
        for bad in [
            "http://files.example.com/a",
            "https://user@files.example.com/a",
            "https://127.0.0.1/a",
            "https://[::1]/a",
            "https://localhost/a",
            "https://box.internal/a",
            "https://printer.local/a",
        ] {
            assert!(put_target(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn javascript_numbers_read_like_number() {
        assert_eq!(js_number(Some(&json!("5"))), Some(5.0));
        assert_eq!(js_number(Some(&json!(" 0x10 "))), Some(16.0));
        assert_eq!(js_number(Some(&json!(""))), Some(0.0));
        assert_eq!(js_number(Some(&json!("5px"))), None);
        assert_eq!(js_number(Some(&json!({}))), None);
        assert_eq!(js_number(None), None);
    }
}
