//! The computer viewer (G13): Grok's cloud computer, view only, in a page Clovy serves on
//! `localhost` so the remote viewer code never shares Clovy's own origin.
//!
//! Ports `computer` in `agent-hub/grok_nuncio.py`, the worker's `grok.computerUrl`, and
//! `open_grok_computer` and `grok_computer_asset` in `agent-hub/inbox_server.py`.

use super::*;

const VIEWER_LIFE: Duration = Duration::from_secs(300);
const VIEWERS_KEPT: usize = 7;
const WINDOW_TIMEOUT: Duration = Duration::from_secs(25);
const ASSET_TIMEOUT: Duration = Duration::from_secs(8);
const ASSET_LIMIT: usize = 4 << 20;

const NO_VIEWER: &str = "Nuncio did not return a Grok computer viewer.";
pub const EXPIRED: &str = "This Grok viewer has expired.";
pub const UNKNOWN_ASSET: &str = "Unknown Grok viewer asset.";
pub const UNAVAILABLE: &str = "Grok viewer asset unavailable.";
pub const TOO_LARGE: &str = "Grok viewer asset is too large.";

/// The viewer page: noVNC, view only, scaled, over the viewer's own socket.
const PAGE: &str = r#"<!doctype html><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1"><title>Grok computer</title>
<style>
html,body,#desktop{width:100%;height:100%;margin:0;background:#171717}
#status{position:absolute;inset:0;display:grid;place-items:center;font:14px system-ui;color:#eee;pointer-events:none}
#status[hidden]{display:none}
</style><div id="desktop"></div><div role="status" id="status">Connecting to Grok’s computer…</div>
<script type="module">
const status = document.getElementById("status");
try {
    status.textContent = "Loading Grok’s viewer…";
    const {default: RFB} = await import("./core/rfb.js");
    status.textContent = "Connecting to Grok’s computer…";
    const rfb = new RFB(document.getElementById("desktop"), SOCKET, {shared: true});
    rfb.viewOnly = true;
    rfb.scaleViewport = true;
    rfb.addEventListener("connect", () => { status.hidden = true; });
    rfb.addEventListener("disconnect", () => {
        status.textContent = "Grok’s computer disconnected. Go back to chat to reopen it.";
        status.hidden = false;
    });
} catch {
    status.textContent = "Could not load Grok’s viewer. Go back to chat to reopen it.";
}
</script>"#;

/// One viewer a window may open: its key, when it expires, and the viewer's address.
pub struct Viewer {
    key: String,
    expires: Instant,
    url: String,
}

/// A viewer file: its type and bytes.
pub struct Asset {
    pub kind: &'static str,
    pub data: Vec<u8>,
}

/// Python's `urllib.parse.quote_plus`.
fn quote_plus(text: &str) -> String {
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

/// Python's `urlencode` of pairs.
fn urlencode(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| format!("{}={}", quote_plus(key), quote_plus(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// `parse_qs(query)[key][0]`: the first non-empty value.
fn first(url: &reqwest::Url, key: &str) -> Option<String> {
    url.query_pairs()
        .find(|(name, value)| name == key && !value.is_empty())
        .map(|(_, value)| value.into_owned())
}

/// `scheme://host[:port]` and the path, without query or fragment.
fn base(url: &reqwest::Url) -> String {
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    format!(
        "{}://{}{port}{}",
        url.scheme(),
        url.host_str().unwrap_or(""),
        url.path()
    )
}

/// A host under `cursorvm.com`: `(?:[a-z0-9-]+\.)+cursorvm\.com`.
fn cursorvm(host: &str) -> bool {
    let Some(rest) = host.strip_suffix(".cursorvm.com") else {
        return false;
    };
    !rest.is_empty()
        && rest.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// The worker's `computerUrl`: the viewer page with the network token on it and on its
/// socket path.
fn viewer_url(raw: &Value) -> Option<reqwest::Url> {
    let text = |key: &str| match raw.get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    let (address, token) = (text("vncUrl"), text("networkToken"));
    if address.is_empty() || token.is_empty() {
        return None;
    }
    let mut url = reqwest::Url::parse(&address).ok()?;
    let mut pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    if !pairs.iter().any(|(key, _)| key == "network_token") {
        pairs.push(("network_token".into(), token.clone()));
    }
    let path = pairs
        .iter()
        .find(|(key, _)| key == "path")
        .map_or_else(|| "websockify".to_string(), |(_, value)| value.clone());
    if !path.contains("network_token=") {
        let joined = format!(
            "{path}{}network_token={token}",
            if path.contains('?') { "&" } else { "?" }
        );
        match pairs.iter_mut().find(|(key, _)| key == "path") {
            Some(slot) => slot.1 = joined,
            None => pairs.push(("path".into(), joined)),
        }
    }
    url.query_pairs_mut().clear().extend_pairs(pairs);
    Some(url)
}

/// `computer`'s checks: a cursorvm viewer page on https whose socket is on the same host;
/// the address kept is rebuilt with only the viewer's own options.
fn checked(url: &reqwest::Url) -> Option<String> {
    let token = first(url, "network_token")?;
    let path = first(url, "path")?;
    let socket = url.join(&path).ok()?;
    let fine = url.scheme() == "https"
        && url.port().is_none_or(|port| port == 443)
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some_and(cursorvm)
        && url.path().ends_with("/vnc.html")
        && socket.scheme() == url.scheme()
        && socket.host_str() == url.host_str()
        && socket.port() == url.port()
        && socket.username() == url.username();
    if !fine {
        return None;
    }
    let query = urlencode(&[
        ("network_token", &token),
        ("path", &path),
        ("autoconnect", "true"),
        ("view_only", "true"),
        ("shared", "true"),
        ("resize", "scale"),
    ]);
    Some(format!("{}?{query}", base(url)))
}

impl Grok {
    /// `open_grok_computer`: a viewer key for the primary bot's computer, and the
    /// `localhost` address of its page.
    pub async fn open_computer(&self, public: u16) -> Result<Value, GrokError> {
        let (_, account) = self.target("grok")?;
        let raw = self
            .call(
                &account,
                "EnsureSandBoxWindow",
                &json!({"windowIndex": 1}),
                &[],
                WINDOW_TIMEOUT,
            )
            .await
            .map_err(|failure| match failure {
                Failure::SignIn => refused(SIGN_IN),
                Failure::BadPayload => refused(NO_VIEWER),
                _ => refused(UNREACHABLE),
            })?;
        let viewer = viewer_url(&raw)
            .as_ref()
            .and_then(checked)
            .ok_or_else(|| refused(NO_VIEWER))?;
        use base64::Engine;
        let key = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random_bytes(24));
        let mut viewers = lock(&self.viewers);
        let now = Instant::now();
        let over = viewers.len().saturating_sub(VIEWERS_KEPT);
        viewers.drain(..over);
        viewers.retain(|kept| now < kept.expires);
        viewers.push(Viewer {
            key: key.clone(),
            expires: now + VIEWER_LIFE,
            url: viewer,
        });
        Ok(json!({ "url": format!("http://localhost:{public}/grok-viewer/{key}/index.html") }))
    }

    /// `grok_computer_asset`: the page itself, or one of the viewer's script files fetched
    /// from the viewer's host with only its network token.
    pub async fn computer_asset(&self, key: &str, path: &str) -> Result<Asset, Status> {
        let stored = {
            let viewers = lock(&self.viewers);
            viewers
                .iter()
                .find(|viewer| viewer.key == key && Instant::now() < viewer.expires)
                .map(|viewer| viewer.url.clone())
        };
        let stored = stored.ok_or_else(|| status(404, EXPIRED))?;
        let unavailable = || status(502, UNAVAILABLE);
        let viewer = reqwest::Url::parse(&stored).map_err(|_| unavailable())?;
        let token = first(&viewer, "network_token").ok_or_else(unavailable)?;
        if path == "index.html" {
            let socket_path = first(&viewer, "path").ok_or_else(unavailable)?;
            let mut socket = viewer.join(&socket_path).map_err(|_| unavailable())?;
            socket.set_fragment(None);
            let _ = socket.set_scheme("wss");
            let address = Value::String(socket.to_string())
                .to_string()
                .replace('<', "\\u003c");
            let page = PAGE.replace("SOCKET", &address);
            return Ok(Asset {
                kind: "text/html; charset=utf-8",
                data: page.into_bytes(),
            });
        }
        let mut source = viewer.join(path).map_err(|_| unavailable())?;
        if source.scheme() != "https"
            || source.host_str() != viewer.host_str()
            || source.port() != viewer.port()
        {
            return Err(status(404, UNKNOWN_ASSET));
        }
        source.set_fragment(None);
        source.set_query(Some(&urlencode(&[("network_token", &token)])));
        let sent = self
            .wire
            .http()
            .get(self.relayed(&source, false))
            .timeout(ASSET_TIMEOUT)
            .send()
            .await
            .map_err(|_| unavailable())?;
        if !sent.status().is_success() {
            return Err(unavailable());
        }
        let data = crate::grok::wire::read_body(sent, ASSET_LIMIT)
            .await
            .map_err(|failure| match failure {
                crate::grok::wire::BodyFailure::TooLarge => status(502, TOO_LARGE),
                _ => unavailable(),
            })?;
        let kind = if path.ends_with(".wasm") {
            "application/wasm"
        } else {
            "text/javascript; charset=utf-8"
        };
        Ok(Asset { kind, data })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_viewer_address_gets_its_token_and_only_the_viewers_options() {
        let raw = json!({"vncUrl": "https://box-1.cursorvm.com/novnc/vnc.html?x=1#frag",
                         "networkToken": "net tok/1"});
        let url = viewer_url(&raw).unwrap();
        let kept = checked(&url).unwrap();
        assert_eq!(
            kept,
            "https://box-1.cursorvm.com/novnc/vnc.html?network_token=net+tok%2F1\
             &path=websockify%3Fnetwork_token%3Dnet+tok%2F1&autoconnect=true&view_only=true\
             &shared=true&resize=scale"
        );
        for bad in [
            "http://box-1.cursorvm.com/novnc/vnc.html",
            "https://box-1.cursorvm.com:8443/novnc/vnc.html",
            "https://user@box-1.cursorvm.com/novnc/vnc.html",
            "https://cursorvm.com/novnc/vnc.html",
            "https://box-1.evil.com/novnc/vnc.html",
            "https://box-1.cursorvm.com/novnc/other.html",
            "https://box-1.cursorvm.com/novnc/vnc.html?path=https://evil.com/socket",
        ] {
            let url = viewer_url(&json!({"vncUrl": bad, "networkToken": "t"})).unwrap();
            assert_eq!(checked(&url), None, "{bad}");
        }
        assert!(viewer_url(&json!({"vncUrl": "https://a.cursorvm.com/vnc.html"})).is_none());
    }

    #[test]
    fn quote_plus_matches_python() {
        assert_eq!(quote_plus("a b/c?d=e&f~g*"), "a+b%2Fc%3Fd%3De%26f~g%2A");
    }

    use super::super::testing::*;
    use crate::dot::fake::{Reply, Seen};

    fn backend(seen: &Seen) -> Reply {
        match method(seen) {
            "ListGrokBotAgents" => agents(&[(MAIN, "Grok Bot")]),
            "EnsureSandBoxWindow" => Reply::json(
                200,
                json!({"vncUrl": "https://box-1.cursorvm.com/novnc/vnc.html", "networkToken": "nt"}),
            ),
            "WatchGrokBotTranscripts" => hold(),
            _ => match seen.path() {
                "/novnc/core/rfb.js" => Reply::bytes(200, "text/plain", b"export default 1;"),
                "/novnc/core/big.js" => {
                    Reply::bytes(200, "text/plain", &vec![b'x'; ASSET_LIMIT + 1])
                }
                "/novnc/vendor/decoder.wasm" => {
                    Reply::bytes(200, "application/octet-stream", b"\0asm")
                }
                _ => Reply::json(404, json!({})),
            },
        }
    }

    #[test]
    fn a_viewer_page_and_its_files_come_through_a_short_lived_key() {
        let world = world(&[], true, backend);
        let rt = runtime();
        probe(&rt, &world.grok);
        let grok = &world.grok;
        let opened = rt.block_on(grok.open_computer(4391)).unwrap();
        let url = opened["url"].as_str().unwrap();
        let key = url
            .strip_prefix("http://localhost:4391/grok-viewer/")
            .and_then(|rest| rest.strip_suffix("/index.html"))
            .unwrap();
        assert_eq!(key.len(), 32);
        let window = world
            .fake
            .seen()
            .into_iter()
            .find(|s| method(s) == "EnsureSandBoxWindow")
            .unwrap();
        assert_eq!(window.body, r#"{"windowIndex":1}"#);

        let page = rt.block_on(grok.computer_asset(key, "index.html")).unwrap();
        assert_eq!(page.kind, "text/html; charset=utf-8");
        let page = String::from_utf8(page.data).unwrap();
        assert!(page.contains(
            r#"new RFB(document.getElementById("desktop"), "wss://box-1.cursorvm.com/novnc/websockify?network_token=nt", {shared: true})"#
        ));
        let script = rt
            .block_on(grok.computer_asset(key, "core/rfb.js"))
            .unwrap();
        assert_eq!(
            (script.kind, script.data),
            (
                "text/javascript; charset=utf-8",
                b"export default 1;".to_vec()
            )
        );
        let asked = world
            .fake
            .seen()
            .into_iter()
            .find(|s| s.path() == "/novnc/core/rfb.js")
            .unwrap();
        assert_eq!(asked.target, "/novnc/core/rfb.js?network_token=nt");
        assert!(asked.header("authorization").is_none());
        let wasm = rt
            .block_on(grok.computer_asset(key, "vendor/decoder.wasm"))
            .unwrap();
        assert_eq!(wasm.kind, "application/wasm");
        let failed = |key: &str, path: &str| {
            let Err(Status(code, text)) = rt.block_on(grok.computer_asset(key, path)) else {
                panic!("{path} was served");
            };
            (code, text)
        };
        assert_eq!(failed(key, "core/big.js"), (502, TOO_LARGE.into()));
        assert_eq!(failed(key, "core/missing.js"), (502, UNAVAILABLE.into()));
        assert_eq!(failed(&"b".repeat(32), "index.html"), (404, EXPIRED.into()));
    }

    #[test]
    fn only_a_few_viewers_are_kept() {
        let world = world(&[], true, backend);
        let rt = runtime();
        probe(&rt, &world.grok);
        let keys: Vec<String> = (0..10)
            .map(|_| {
                let opened = rt.block_on(world.grok.open_computer(1)).unwrap();
                opened["url"].as_str().unwrap()[31..63].to_string()
            })
            .collect();
        assert_eq!(lock(&world.grok.viewers).len(), VIEWERS_KEPT + 1);
        assert!(rt
            .block_on(world.grok.computer_asset(&keys[0], "index.html"))
            .is_err());
        assert!(rt
            .block_on(world.grok.computer_asset(&keys[9], "index.html"))
            .is_ok());
    }
}
