//! The Grok Bot backend's wire: Connect-JSON over HTTPS. A unary call is one JSON POST;
//! a server stream is one Connect envelope out and envelopes back until an end-of-stream
//! trailer.
//!
//! Ported from grokbot-core 0.5.1 (`server-transport.js`, `connect-frames.js`), MIT,
//! Copyright (c) 2026 Nuncio. The SDK opens HTTP/2 and falls back to HTTP/1.1 behind
//! proxies; this client speaks HTTP/1.1 only.
//!
//! No token ever appears in an error: failure bodies are cut and the bearer token is
//! redacted from them.

use std::collections::VecDeque;
use std::time::Duration;

use serde_json::Value;

/// The Grok Bot backend: every RPC and the sign-in endpoints live here.
pub const BACKEND: &str = "https://api2.cursor.sh";
pub const ORIGIN: &str = "https://cursor.com";
pub const USER_AGENT: &str = "grokbot-core";
const SERVICE: &str = "aiserver.v1.GrokBotService";
const HEADER_BYTES: usize = 5;
const FLAG_COMPRESSED: u8 = 0x01;
const FLAG_END_STREAM: u8 = 0x02;
/// The most one frame or one unary reply may hold.
const FRAME_LIMIT: usize = 32 << 20;
/// How much of a failed reply's body is read, and kept in the error.
const ERROR_READ: usize = 64 << 10;
const ERROR_CHARS: usize = 300;

/// The kinds of failure the SDK tells apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// 401 or 403: the sign-in was refused.
    Auth,
    /// Any other HTTP failure.
    Http,
    /// The backend answered something this client cannot read.
    Protocol,
    Timeout,
    /// The request did not reach the backend.
    Network,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireError {
    pub kind: Kind,
    /// For logs and tests only; never shown in the window.
    pub message: String,
}

impl WireError {
    pub fn new(kind: Kind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// `text` with every secret replaced.
pub fn redact(text: &str, secrets: &[&str]) -> String {
    secrets
        .iter()
        .filter(|secret| !secret.is_empty())
        .fold(text.to_string(), |out, secret| {
            out.replace(secret, "[redacted]")
        })
}

/// One Connect envelope: flag 0, the length as 4 big-endian bytes, the JSON.
pub fn envelope(json: &Value) -> Vec<u8> {
    let payload = json.to_string().into_bytes();
    let mut out = Vec::with_capacity(HEADER_BYTES + payload.len());
    out.push(0);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(&payload);
    out
}

/// A decoded frame.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    Message(Value),
    /// The end-of-stream trailer, with its error `(code, message)` if it carries one.
    End(Option<(String, Option<String>)>),
}

/// Splits a byte stream into Connect frames; holds a partial frame until the rest arrives.
#[derive(Default)]
pub struct Decoder {
    pending: Vec<u8>,
}

impl Decoder {
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<Frame>, WireError> {
        self.pending.extend_from_slice(chunk);
        let mut frames = Vec::new();
        let mut offset = 0;
        while self.pending.len() - offset >= HEADER_BYTES {
            let flags = self.pending[offset];
            let mut size = [0u8; 4];
            size.copy_from_slice(&self.pending[offset + 1..offset + HEADER_BYTES]);
            let length = u32::from_be_bytes(size) as usize;
            if length > FRAME_LIMIT {
                return Err(WireError::new(
                    Kind::Protocol,
                    "Connect frame is too large.",
                ));
            }
            let end = offset + HEADER_BYTES + length;
            if end > self.pending.len() {
                break;
            }
            if flags & FLAG_COMPRESSED != 0 {
                return Err(WireError::new(
                    Kind::Protocol,
                    "Compressed Connect frames are not supported.",
                ));
            }
            let json = std::str::from_utf8(&self.pending[offset + HEADER_BYTES..end])
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .ok_or_else(|| {
                    WireError::new(Kind::Protocol, "Connect frame is not valid JSON.")
                })?;
            frames.push(if flags & FLAG_END_STREAM != 0 {
                end_frame(&json)
            } else {
                Frame::Message(json)
            });
            offset = end;
        }
        self.pending.drain(..offset);
        Ok(frames)
    }

    /// The stream closed: anything still held is a cut frame.
    pub fn finish(&self) -> Result<(), WireError> {
        if self.pending.is_empty() {
            Ok(())
        } else {
            Err(WireError::new(
                Kind::Protocol,
                "Connect stream ended in the middle of a frame.",
            ))
        }
    }
}

fn end_frame(trailer: &Value) -> Frame {
    let Some(error) = trailer.get("error").filter(|e| e.is_object()) else {
        return Frame::End(None);
    };
    let code = error
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .map(String::from);
    Frame::End(Some((code, message)))
}

/// The HTTP client every Grok call uses: no overall timeout (streams run 20 minutes; each
/// call sets its own), no redirects, proxies from the environment.
pub fn http_client() -> reqwest::Client {
    crate::dot::accounts::install_provider();
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default()
}

#[cfg(test)]
pub fn test_client() -> reqwest::Client {
    crate::dot::accounts::install_provider();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap()
}

/// The RPC client over one base URL ([`BACKEND`], or a fake in tests).
#[derive(Clone)]
pub struct Wire {
    http: reqwest::Client,
    base: String,
}

impl Wire {
    pub fn new(http: reqwest::Client, base: &str) -> Self {
        Self {
            http,
            base: base.trim_end_matches('/').to_string(),
        }
    }

    fn request(
        &self,
        token: &str,
        method: &str,
        headers: &[(&str, String)],
        timeout: Duration,
    ) -> reqwest::RequestBuilder {
        let mut request = self
            .http
            .post(format!("{}/{SERVICE}/{method}", self.base))
            .timeout(timeout);
        for (name, value) in headers {
            request = request.header(name.to_ascii_lowercase(), value);
        }
        request
            .header("authorization", format!("Bearer {token}"))
            .header("origin", ORIGIN)
            .header("user-agent", USER_AGENT)
    }

    /// One unary call: any 2xx is success, an empty body is `{}`.
    pub async fn call(
        &self,
        token: &str,
        method: &str,
        body: &Value,
        headers: &[(&str, String)],
        timeout: Duration,
    ) -> Result<Value, WireError> {
        let sent = self
            .request(token, method, headers, timeout)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|error| transport(method, &error))?;
        if !sent.status().is_success() {
            return Err(failure(method, sent, &[token]).await);
        }
        let raw = read_body(sent, FRAME_LIMIT)
            .await
            .map_err(|error| error.named(method))?;
        if raw.is_empty() {
            return Ok(Value::Object(Default::default()));
        }
        serde_json::from_slice(&raw).map_err(|_| {
            WireError::new(
                Kind::Protocol,
                format!("{method} returned a non-JSON body."),
            )
        })
    }

    /// The HTTP client, for the few requests that are not RPCs (uploads, viewer files).
    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// One JSON POST to `url` with only `headers` (the Box gateway's `postJson`): any 2xx is
    /// success and an empty body is `{}`. Every one of `secrets` is cut from an error.
    pub async fn post(
        &self,
        url: &str,
        method: &str,
        headers: &[(String, String)],
        body: &Value,
        timeout: Duration,
        secrets: &[&str],
    ) -> Result<Value, WireError> {
        let mut request = self.http.post(url).timeout(timeout);
        for (name, value) in headers {
            request = request.header(name.as_str(), value.as_str());
        }
        let sent = request
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|error| transport(method, &error))?;
        if !sent.status().is_success() {
            return Err(failure(method, sent, secrets).await);
        }
        let raw = read_body(sent, FRAME_LIMIT)
            .await
            .map_err(|error| error.named(method))?;
        if raw.is_empty() {
            return Ok(Value::Object(Default::default()));
        }
        serde_json::from_slice(&raw).map_err(|_| {
            WireError::new(
                Kind::Protocol,
                format!("{method} returned a non-JSON body."),
            )
        })
    }

    /// Opens a server stream; read it with [`Stream::next`].
    pub async fn stream(
        &self,
        token: &str,
        method: &str,
        body: &Value,
        timeout: Duration,
    ) -> Result<Stream, WireError> {
        let sent = self
            .request(token, method, &[], timeout)
            .header("content-type", "application/connect+json")
            .header("connect-protocol-version", "1")
            .body(envelope(body))
            .send()
            .await
            .map_err(|error| transport(method, &error))?;
        if !sent.status().is_success() {
            return Err(failure(method, sent, &[token]).await);
        }
        Ok(Stream {
            response: sent,
            decoder: Decoder::default(),
            queue: VecDeque::new(),
            done: false,
            failed: None,
            method: method.into(),
            token: token.into(),
        })
    }
}

/// An open server stream.
pub struct Stream {
    response: reqwest::Response,
    decoder: Decoder,
    queue: VecDeque<Value>,
    done: bool,
    failed: Option<WireError>,
    method: String,
    token: String,
}

impl Stream {
    /// The next message; `None` once the server ended the stream cleanly. A trailer with
    /// an error, or a stream cut before its trailer, is an error.
    pub async fn next(&mut self) -> Result<Option<Value>, WireError> {
        loop {
            if let Some(message) = self.queue.pop_front() {
                return Ok(Some(message));
            }
            if self.done {
                return self.failed.take().map_or(Ok(None), Err);
            }
            let chunk = match self.response.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => {
                    self.decoder.finish()?;
                    return Err(WireError::new(
                        Kind::Protocol,
                        format!(
                            "{} stream closed without an end-of-stream frame.",
                            self.method
                        ),
                    ));
                }
                Err(error) => return Err(transport(&self.method, &error)),
            };
            for frame in self.decoder.push(&chunk)? {
                match frame {
                    Frame::Message(json) if !self.done => self.queue.push_back(json),
                    Frame::Message(_) => {}
                    Frame::End(None) => self.done = true,
                    Frame::End(Some((code, message))) if !self.done => {
                        let detail = match message {
                            Some(message) => format!("{code}: {message}"),
                            None => code,
                        };
                        let text = format!("{} stream ended with {detail}", self.method);
                        self.failed = Some(WireError::new(
                            Kind::Protocol,
                            redact(&text, &[&self.token]),
                        ));
                        self.done = true;
                    }
                    Frame::End(Some(_)) => {}
                }
            }
        }
    }
}

pub(crate) enum BodyFailure {
    TooLarge,
    Transport(WireError),
}

impl BodyFailure {
    fn named(self, method: &str) -> WireError {
        match self {
            Self::TooLarge => {
                WireError::new(Kind::Protocol, format!("{method} reply is too large."))
            }
            Self::Transport(error) => error,
        }
    }
}

/// A body of at most `limit` bytes.
pub(crate) async fn read_body(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, BodyFailure> {
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if body.len() + chunk.len() > limit {
                    return Err(BodyFailure::TooLarge);
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => return Ok(body),
            Err(error) => return Err(BodyFailure::Transport(transport("reply", &error))),
        }
    }
}

fn transport(method: &str, error: &reqwest::Error) -> WireError {
    if error.is_timeout() {
        WireError::new(Kind::Timeout, format!("{method} timed out."))
    } else {
        WireError::new(
            Kind::Network,
            format!("{method} request failed on the network."),
        )
    }
}

async fn failure(method: &str, response: reqwest::Response, secrets: &[&str]) -> WireError {
    let status = response.status().as_u16();
    let raw = match read_body(response, ERROR_READ).await {
        Ok(raw) => String::from_utf8_lossy(&raw).into_owned(),
        Err(_) => String::new(),
    };
    let text: String = redact(&raw, secrets).chars().take(ERROR_CHARS).collect();
    let detail = if text.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("HTTP {status}: {text}")
    };
    if status == 401 || status == 403 {
        WireError::new(Kind::Auth, format!("{method} was rejected with {detail}."))
    } else {
        WireError::new(Kind::Http, format!("{method} failed with {detail}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dot::fake::{dead_origin, Fake, Reply};
    use serde_json::json;

    fn frame(flags: u8, json: &str) -> Vec<u8> {
        let mut out = vec![flags];
        out.extend_from_slice(&(json.len() as u32).to_be_bytes());
        out.extend_from_slice(json.as_bytes());
        out
    }

    #[test]
    fn an_envelope_is_a_flag_a_big_endian_length_and_the_json() {
        let bytes = envelope(&json!({"a": 1}));
        assert_eq!(
            bytes,
            [0, 0, 0, 0, 7, b'{', b'"', b'a', b'"', b':', b'1', b'}']
        );
    }

    #[test]
    fn frames_split_across_chunks_come_out_whole() {
        let mut all = frame(0, r#"{"connected":{"streamId":"s"}}"#);
        all.extend(frame(0, r#"{"heartbeat":{}}"#));
        all.extend(frame(2, "{}"));
        let mut decoder = Decoder::default();
        let mut seen = Vec::new();
        for piece in all.chunks(3) {
            seen.extend(decoder.push(piece).unwrap());
        }
        decoder.finish().unwrap();
        assert_eq!(
            seen,
            vec![
                Frame::Message(json!({"connected": {"streamId": "s"}})),
                Frame::Message(json!({"heartbeat": {}})),
                Frame::End(None),
            ]
        );
    }

    #[test]
    fn a_trailer_error_a_compressed_frame_and_a_cut_frame_are_refused() {
        let mut decoder = Decoder::default();
        let trailer = decoder
            .push(&frame(
                2,
                r#"{"error":{"code":"unavailable","message":"later"}}"#,
            ))
            .unwrap();
        assert_eq!(
            trailer,
            vec![Frame::End(Some((
                "unavailable".into(),
                Some("later".into())
            )))]
        );
        let coded = Decoder::default()
            .push(&frame(2, r#"{"error":{}}"#))
            .unwrap();
        assert_eq!(coded, vec![Frame::End(Some(("unknown".into(), None)))]);
        let compressed = Decoder::default().push(&frame(1, "{}")).unwrap_err();
        assert_eq!(compressed.kind, Kind::Protocol);
        let bad = Decoder::default().push(&frame(0, "{nope")).unwrap_err();
        assert_eq!(bad.kind, Kind::Protocol);
        let mut cut = Decoder::default();
        assert!(cut.push(&frame(0, "{}")[..4]).unwrap().is_empty());
        assert_eq!(cut.finish().unwrap_err().kind, Kind::Protocol);
    }

    #[test]
    fn a_huge_frame_length_is_refused_before_it_is_buffered() {
        let error = Decoder::default()
            .push(&[0, 0xff, 0xff, 0xff, 0xff])
            .unwrap_err();
        assert_eq!(error.kind, Kind::Protocol);
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn a_unary_call_sends_the_sdks_headers_and_reads_json() {
        let fake = Fake::queue(vec![
            Reply::json(200, json!({"agents": []})),
            Reply::bytes(200, "application/json", b""),
        ]);
        let wire = Wire::new(test_client(), &fake.origin);
        let rt = runtime();
        let first = rt
            .block_on(wire.call(
                "tok",
                "ListGrokBotAgents",
                &json!({}),
                &[("X-Cursor-Timezone", "Europe/Berlin".into())],
                Duration::from_secs(5),
            ))
            .unwrap();
        assert_eq!(first, json!({"agents": []}));
        let empty = rt
            .block_on(wire.call("tok", "Ping", &json!({}), &[], Duration::from_secs(5)))
            .unwrap();
        assert_eq!(empty, json!({}));
        let seen = fake.seen();
        assert_eq!(
            seen[0].path(),
            "/aiserver.v1.GrokBotService/ListGrokBotAgents"
        );
        assert_eq!(seen[0].header("authorization"), Some("Bearer tok"));
        assert_eq!(seen[0].header("origin"), Some("https://cursor.com"));
        assert_eq!(seen[0].header("user-agent"), Some("grokbot-core"));
        assert_eq!(seen[0].header("content-type"), Some("application/json"));
        assert_eq!(seen[0].header("x-cursor-timezone"), Some("Europe/Berlin"));
        assert_eq!(seen[0].body, "{}");
    }

    #[test]
    fn failures_map_to_auth_http_protocol_and_network_without_the_token() {
        let fake = Fake::queue(vec![
            Reply::json(401, json!({"error": "bad token secret-token-1"})),
            Reply::json(500, json!({"error": "x".repeat(900)})),
            Reply::bytes(200, "text/html", b"<html>"),
        ]);
        let wire = Wire::new(test_client(), &fake.origin);
        let rt = runtime();
        let call = |wire: &Wire| {
            rt.block_on(wire.call(
                "secret-token-1",
                "ListGrokBotAgents",
                &json!({}),
                &[],
                Duration::from_secs(5),
            ))
        };
        let auth = call(&wire).unwrap_err();
        assert_eq!(auth.kind, Kind::Auth);
        assert!(!auth.message.contains("secret-token-1"), "{auth}");
        assert!(auth.message.contains("[redacted]"), "{auth}");
        let http = call(&wire).unwrap_err();
        assert_eq!(http.kind, Kind::Http);
        assert!(http.message.len() < 400, "{}", http.message.len());
        assert_eq!(call(&wire).unwrap_err().kind, Kind::Protocol);
        let down = Wire::new(test_client(), &dead_origin());
        assert_eq!(call(&down).unwrap_err().kind, Kind::Network);
    }

    #[test]
    fn a_stream_yields_messages_until_its_trailer() {
        let mut body = frame(0, r#"{"connected":{"streamId":"s1"}}"#);
        body.extend(frame(0, r#"{"heartbeat":{"serverTimeMs":"5"}}"#));
        body.extend(frame(2, "{}"));
        let fake = Fake::queue(vec![Reply::bytes(200, "application/connect+json", &body)]);
        let wire = Wire::new(test_client(), &fake.origin);
        let rt = runtime();
        let got = rt.block_on(async {
            let mut stream = wire
                .stream(
                    "tok",
                    "WatchGrokBotTranscripts",
                    &json!({"cursors": []}),
                    Duration::from_secs(5),
                )
                .await
                .unwrap();
            let mut got = Vec::new();
            while let Some(message) = stream.next().await.unwrap() {
                got.push(message);
            }
            got
        });
        assert_eq!(got.len(), 2);
        let seen = fake.seen();
        assert_eq!(
            seen[0].header("content-type"),
            Some("application/connect+json")
        );
        assert_eq!(seen[0].header("connect-protocol-version"), Some("1"));
        assert_eq!(seen[0].body.as_bytes()[..5], [0, 0, 0, 0, 14]);
    }

    #[test]
    fn a_stream_without_a_trailer_or_with_an_error_trailer_fails() {
        let open = frame(0, r#"{"heartbeat":{}}"#);
        let mut failed = open.clone();
        failed.extend(frame(
            2,
            r#"{"error":{"code":"internal","message":"tok leaked"}}"#,
        ));
        let fake = Fake::queue(vec![
            Reply::bytes(200, "application/connect+json", &open),
            Reply::bytes(200, "application/connect+json", &failed),
        ]);
        let wire = Wire::new(test_client(), &fake.origin);
        let rt = runtime();
        for _ in 0..2 {
            let error = rt.block_on(async {
                let mut stream = wire
                    .stream(
                        "tok",
                        "WatchGrokBotTranscripts",
                        &json!({}),
                        Duration::from_secs(5),
                    )
                    .await
                    .unwrap();
                assert!(stream.next().await.unwrap().is_some());
                stream.next().await.unwrap_err()
            });
            assert_eq!(error.kind, Kind::Protocol);
            assert!(!error.message.contains("tok "), "{error}");
        }
    }
}
