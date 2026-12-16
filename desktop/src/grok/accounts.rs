//! Grok sign-ins: where the tokens live, and keeping them fresh.
//!
//! The primary account reads what grokbot reads, in the formats it writes: its own
//! `grokbot login` item (Keychain service `grokbot-cli`), else the Grok Bot app's token,
//! which Electron's safeStorage keeps under the "Grok Bot Safe Storage" Keychain key
//! (ruling S1). Extra accounts keep Agent Hub's items (service `clovy-grok-account`, or
//! 0600 files on Linux) and `accounts.json`. Tokens are refreshed with the app's client id
//! (ruling S2), keeping a rotated refresh token.
//!
//! Ported from grokbot-core 0.5.1 (`auth-credential-store.js`, `keychain-items.js`,
//! `keychain-token.js`, `auth-token-source.js`, `auth-refresh.js`, `auth-http.js`; MIT,
//! Copyright (c) 2026 Nuncio) and `agent-hub/bridge_worker.mjs`. No token, cookie or key
//! is ever logged or put in an error.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use base64::engine::DecodePaddingMode;
use base64::Engine;
use serde_json::{json, Value};

use crate::dot::accounts::{write_private, Ran, Run};

const SECURITY: &str = "/usr/bin/security";
const NOT_FOUND: i32 = 44;
const SILENT_TIMEOUT: Duration = Duration::from_secs(15);
const PROMPT_TIMEOUT: Duration = Duration::from_secs(60);

pub const CLI_SERVICE: &str = "grokbot-cli";
pub const CLI_ACCOUNT: &str = "default";
const COMMENT_PREFIX: &str = "grokbot-cli-access=";
/// grokbot's limit for one `security -i` line.
const CLI_LINE_LIMIT: usize = 4000;
pub const EXTRA_SERVICE: &str = "clovy-grok-account";
/// Agent Hub's limit for one `security -i` line.
const EXTRA_LINE_LIMIT: usize = 4096;
pub const APP_SERVICE: &str = "Grok Bot Safe Storage";
pub const APP_ACCOUNT: &str = "Grok Bot Key";

/// The Grok Bot app's production auth client id, as grokbot sends it (ruling S2).
pub const CLIENT_ID: &str = "KbZUR41cY7W6zRSdpSUJ7I7mLYBKOCmB";
const REFRESH_WINDOW_MS: i64 = 5 * 60 * 1000;
const REFRESH_TIMEOUT: Duration = Duration::from_secs(15);
/// How long one resolved token serves later calls.
const TOKEN_REUSE: Duration = Duration::from_secs(60);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Why no token could be had. The window shows only the text `service` maps these to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    /// Nobody is signed in (or, for an extra account, its item is gone).
    SignedOut,
    /// The server ended the sign-in: 401, `invalid_grant` or `shouldLogout`.
    Ended,
    /// An organization's device policy blocks sign-in here.
    Policy,
    /// The Keychain item exists but could not be read: denied, locked or timed out.
    Keychain,
    /// The refresh did not reach the server or failed some other way.
    Network,
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::SignedOut => "Not signed in.",
            Self::Ended => "The saved Grok sign-in has ended.",
            Self::Policy => {
                "Sign-in on this device is blocked by your organization's device policy."
            }
            Self::Keychain => "Cannot read the Grok sign-in from the Keychain.",
            Self::Network => "Refreshing the Grok sign-in failed.",
        })
    }
}

/// An access and refresh token pair. Never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Pair {
    pub access: String,
    pub refresh: String,
}

impl fmt::Debug for Pair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Pair([redacted])")
    }
}

impl Pair {
    fn to_json(&self) -> String {
        json!({"accessToken": self.access, "refreshToken": self.refresh}).to_string()
    }

    /// `parseTokenPair`: both tokens non-empty strings.
    pub fn from_json(value: &Value) -> Option<Self> {
        let access = value
            .get("accessToken")?
            .as_str()
            .filter(|t| !t.is_empty())?;
        let refresh = value
            .get("refreshToken")?
            .as_str()
            .filter(|t| !t.is_empty())?;
        Some(Self {
            access: access.into(),
            refresh: refresh.into(),
        })
    }
}

/// Node's lenient base64 and base64url decoder.
fn loose_decode(text: &str) -> Option<Vec<u8>> {
    const LOOSE: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::URL_SAFE,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    let mut kept: String = text
        .chars()
        .take_while(|c| *c != '=')
        .filter_map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' => Some(c),
            '+' => Some('-'),
            '/' => Some('_'),
            _ => None,
        })
        .collect();
    if kept.len() % 4 == 1 {
        kept.pop();
    }
    LOOSE.decode(kept).ok()
}

/// The JWT `exp` in epoch milliseconds.
pub fn expires_at(token: &str) -> Option<i64> {
    let payload = token.split('.').nth(1).filter(|p| !p.is_empty())?;
    let claims: Value = serde_json::from_slice(&loose_decode(payload)?).ok()?;
    let exp = claims.get("exp")?.as_f64()?;
    Some((exp * 1000.0) as i64)
}

pub fn needs_refresh(token: &str, now_ms: i64) -> bool {
    expires_at(token).is_none_or(|at| at - now_ms < REFRESH_WINDOW_MS)
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

// Stores.

/// Where one account's token pair is kept.
pub trait PairStore: Send + Sync {
    fn load(&self) -> Result<Option<Pair>, AuthError>;
    fn save(&self, pair: &Pair) -> Result<(), AuthError>;
    fn clear(&self);
    /// Signs out: true when a sign-in was removed, false when there was none.
    fn remove(&self) -> Result<bool, AuthError> {
        let had = self.load().ok().flatten().is_some();
        self.clear();
        Ok(had)
    }
}

/// How a run ended, as grokbot's runner reports it: a code, 127 when `security` could not
/// run, None when it timed out.
fn code_of(ran: &std::io::Result<Ran>) -> Option<i32> {
    match ran {
        Ok(ran) => ran.code,
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => None,
        Err(_) => Some(127),
    }
}

fn stdout_of(ran: &std::io::Result<Ran>) -> String {
    ran.as_ref()
        .map(|ran| String::from_utf8_lossy(&ran.stdout).into_owned())
        .unwrap_or_default()
}

/// The access mode in an item's attributes: `"icmt"<blob>="grokbot-cli-access=<mode>"`.
fn access_of(attributes: &str) -> &'static str {
    let marker = format!("\"icmt\"<blob>=\"{COMMENT_PREFIX}");
    attributes
        .match_indices(&marker)
        .find_map(|(at, _)| {
            let rest = &attributes[at + marker.len()..];
            ["silent", "prompt"]
                .into_iter()
                .find(|mode| rest.starts_with(&format!("{mode}\"")))
        })
        .unwrap_or("silent")
}

/// `grokbot login`'s own sign-in: one Keychain item, base64url JSON, on macOS. grokbot
/// has no store elsewhere, so off macOS Clovy keeps the pair in a 0600 JSON file, as it
/// does for extra accounts.
pub struct CliStore {
    run: Arc<dyn Run>,
    mac: bool,
    /// `~/.grokbot/grokbot-cli.json`, whose `keychainAccess` a new item takes.
    config: PathBuf,
    /// `~/.grokbot/credentials.json`: the pair, off macOS.
    file: PathBuf,
    /// Prompt mode only: one read (one dialog) per process.
    cached: Mutex<Option<Pair>>,
}

impl CliStore {
    pub fn new(run: Arc<dyn Run>, mac: bool, home: &Path) -> Self {
        Self {
            run,
            mac,
            config: home.join(".grokbot").join("grokbot-cli.json"),
            file: home.join(".grokbot").join("credentials.json"),
            cached: Mutex::new(None),
        }
    }

    fn attributes(&self) -> std::io::Result<Ran> {
        let args = [
            "find-generic-password",
            "-a",
            CLI_ACCOUNT,
            "-s",
            CLI_SERVICE,
        ];
        self.run.run(SECURITY, &args, None, SILENT_TIMEOUT)
    }

    /// The item's access mode; None when there is no readable item.
    fn item_access(&self) -> Option<&'static str> {
        let attributes = self.attributes();
        (code_of(&attributes) == Some(0)).then(|| access_of(&stdout_of(&attributes)))
    }

    fn configured_access(&self) -> &'static str {
        let configured = std::fs::read(&self.config)
            .ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .and_then(|config| config.get("keychainAccess")?.as_str().map(String::from));
        if configured.as_deref() == Some("prompt") {
            "prompt"
        } else {
            "silent"
        }
    }

    /// `addItemLine`: None when the line would be split by `security -i`.
    pub fn line(value: &str, mode: &str) -> Option<String> {
        let trust = if mode == "prompt" { " -T \"\"" } else { "" };
        let line = format!(
            "add-generic-password -U -a {CLI_ACCOUNT} -s {CLI_SERVICE} -j {COMMENT_PREFIX}{mode}{trust} -w {value}\n"
        );
        (line.len() <= CLI_LINE_LIMIT).then_some(line)
    }
}

impl PairStore for CliStore {
    fn load(&self) -> Result<Option<Pair>, AuthError> {
        if !self.mac {
            return Ok(load_file(&self.file));
        }
        if let Some(pair) = lock(&self.cached).clone() {
            return Ok(Some(pair));
        }
        let attributes = self.attributes();
        let code = code_of(&attributes);
        if matches!(code, Some(NOT_FOUND | 127)) {
            return Ok(None);
        }
        let mode = if code == Some(0) {
            access_of(&stdout_of(&attributes))
        } else {
            "silent"
        };
        let timeout = if mode == "prompt" {
            PROMPT_TIMEOUT
        } else {
            SILENT_TIMEOUT
        };
        let args = [
            "find-generic-password",
            "-a",
            CLI_ACCOUNT,
            "-s",
            CLI_SERVICE,
            "-w",
        ];
        let value = self.run.run(SECURITY, &args, None, timeout);
        match code_of(&value) {
            Some(0) => {
                let pair = loose_decode(stdout_of(&value).trim())
                    .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
                    .and_then(|value| Pair::from_json(&value));
                if mode == "prompt" {
                    lock(&self.cached).clone_from(&pair);
                }
                Ok(pair)
            }
            Some(NOT_FOUND | 127) => Ok(None),
            // Denied, timed out or locked is not "signed out": falling back would switch account.
            _ => Err(AuthError::Keychain),
        }
    }

    fn save(&self, pair: &Pair) -> Result<(), AuthError> {
        if !self.mac {
            return write_private(&self.file, pair.to_json().as_bytes())
                .map_err(|_| AuthError::Keychain);
        }
        let mode = self
            .item_access()
            .unwrap_or_else(|| self.configured_access());
        let value = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pair.to_json());
        let line = Self::line(&value, mode).ok_or(AuthError::Keychain)?;
        let ran = self.run.run(SECURITY, &["-i"], Some(&line), SILENT_TIMEOUT);
        if code_of(&ran) != Some(0) {
            return Err(AuthError::Keychain);
        }
        let mut cached = lock(&self.cached);
        if cached.is_some() {
            *cached = Some(pair.clone());
        }
        Ok(())
    }

    fn clear(&self) {
        if !self.mac {
            let _ = remove_file(&self.file);
            return;
        }
        *lock(&self.cached) = None;
        let args = [
            "delete-generic-password",
            "-a",
            CLI_ACCOUNT,
            "-s",
            CLI_SERVICE,
        ];
        let _ = self.run.run(SECURITY, &args, None, SILENT_TIMEOUT);
    }

    /// `grokbot logout`: true when the item (or, off macOS, the file) was deleted, false
    /// when there was none; any other `security` failure is an error.
    fn remove(&self) -> Result<bool, AuthError> {
        if !self.mac {
            return remove_file(&self.file);
        }
        *lock(&self.cached) = None;
        let args = [
            "delete-generic-password",
            "-a",
            CLI_ACCOUNT,
            "-s",
            CLI_SERVICE,
        ];
        match code_of(&self.run.run(SECURITY, &args, None, SILENT_TIMEOUT)) {
            Some(0) => Ok(true),
            Some(NOT_FOUND) => Ok(false),
            _ => Err(AuthError::Keychain),
        }
    }
}

/// Deletes a sign-in file: true when it was deleted, false when there was none. Any
/// other failure is an error, so a sign-out never reports success while the file stays.
fn remove_file(path: &Path) -> Result<bool, AuthError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(AuthError::Keychain),
    }
}

/// A pair kept as a 0600 JSON file off macOS; None when it is missing or unreadable.
pub(crate) fn load_file(path: &Path) -> Option<Pair> {
    let raw = std::fs::read(path).ok()?;
    Pair::from_json(&serde_json::from_slice::<Value>(&raw).ok()?)
}

/// An extra account's pair, as Agent Hub keeps it: a Keychain item (padded base64 JSON)
/// on macOS, else a 0600 JSON file.
pub struct ExtraStore {
    run: Arc<dyn Run>,
    mac: bool,
    account: String,
    /// `~/.config/mossline/grok-accounts`.
    dir: PathBuf,
}

impl ExtraStore {
    /// None for an id that is not `acct-<12 hex>`.
    pub fn new(run: Arc<dyn Run>, mac: bool, home: &Path, account: &str) -> Option<Self> {
        valid_account(account).then(|| Self {
            run,
            mac,
            account: account.into(),
            dir: home.join(".config").join("mossline").join("grok-accounts"),
        })
    }

    fn file(&self) -> PathBuf {
        self.dir.join(format!("{}.json", self.account))
    }

    pub fn line(account: &str, value: &str) -> Result<String, &'static str> {
        let line = format!("add-generic-password -U -a {account} -s {EXTRA_SERVICE} -w {value}\n");
        if line.len() >= EXTRA_LINE_LIMIT {
            Err("These Grok credentials are too large to save in Keychain.")
        } else {
            Ok(line)
        }
    }
}

impl PairStore for ExtraStore {
    fn load(&self) -> Result<Option<Pair>, AuthError> {
        if !self.mac {
            return Ok(load_file(&self.file()));
        }
        let args = [
            "find-generic-password",
            "-a",
            &self.account,
            "-s",
            EXTRA_SERVICE,
            "-w",
        ];
        let ran = self.run.run(SECURITY, &args, None, SILENT_TIMEOUT);
        if code_of(&ran) != Some(0) {
            return Ok(None);
        }
        Ok(STANDARD
            .decode(stdout_of(&ran).trim())
            .ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .and_then(|value| Pair::from_json(&value)))
    }

    fn save(&self, pair: &Pair) -> Result<(), AuthError> {
        if !self.mac {
            return write_private(&self.file(), pair.to_json().as_bytes())
                .map_err(|_| AuthError::Keychain);
        }
        let line = Self::line(&self.account, &STANDARD.encode(pair.to_json()))
            .map_err(|_| AuthError::Keychain)?;
        let ran = self.run.run(SECURITY, &["-i"], Some(&line), SILENT_TIMEOUT);
        if code_of(&ran) != Some(0) || self.load()?.as_ref() != Some(pair) {
            return Err(AuthError::Keychain);
        }
        Ok(())
    }

    fn clear(&self) {
        if !self.mac {
            let _ = std::fs::remove_file(self.file());
            return;
        }
        let args = [
            "delete-generic-password",
            "-a",
            &self.account,
            "-s",
            EXTRA_SERVICE,
        ];
        let _ = self.run.run(SECURITY, &args, None, SILENT_TIMEOUT);
    }

    fn remove(&self) -> Result<bool, AuthError> {
        if !self.mac {
            return Ok(std::fs::remove_file(self.file()).is_ok());
        }
        let args = [
            "delete-generic-password",
            "-a",
            &self.account,
            "-s",
            EXTRA_SERVICE,
        ];
        Ok(code_of(&self.run.run(SECURITY, &args, None, SILENT_TIMEOUT)) == Some(0))
    }
}

pub fn valid_account(id: &str) -> bool {
    id.strip_prefix("acct-").is_some_and(|hex| {
        hex.len() == 12 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

// The Grok Bot app's token.

/// Reads the app's current access token; tests answer instead.
pub trait AppToken: Send + Sync {
    fn read(&self) -> Result<String, AuthError>;
}

/// The Grok Bot app's sign-in: the active account's token in `sand-secrets.json`, sealed
/// by Electron safeStorage v10 with the key in "Grok Bot Safe Storage". Read every time,
/// never cached. macOS only.
pub struct AppKeychain {
    run: Arc<dyn Run>,
    mac: bool,
    secrets: PathBuf,
}

impl AppKeychain {
    pub fn new(run: Arc<dyn Run>, mac: bool, home: &Path) -> Self {
        Self {
            run,
            mac,
            secrets: app_secrets(home),
        }
    }
}

pub fn app_secrets(home: &Path) -> PathBuf {
    home.join("Library")
        .join("Application Support")
        .join("Grok Bot")
        .join("sand-secrets.json")
}

/// The active account's sealed token in the app's account file.
fn active_token(file: &[u8]) -> Option<String> {
    let file: Value = serde_json::from_slice(file).ok()?;
    let state: Value = serde_json::from_str(file.get("cursor-accounts")?.as_str()?).ok()?;
    let active = state.get("active")?.as_str()?;
    let account = state.get("accounts")?.as_object()?.get(active)?;
    Some(account.get("cursor-access-token")?.as_str()?.to_string())
}

impl AppToken for AppKeychain {
    fn read(&self) -> Result<String, AuthError> {
        if !self.mac {
            return Err(AuthError::SignedOut);
        }
        let file = std::fs::read(&self.secrets).map_err(|_| AuthError::SignedOut)?;
        let sealed = active_token(&file).ok_or(AuthError::SignedOut)?;
        let args = [
            "find-generic-password",
            "-s",
            APP_SERVICE,
            "-a",
            APP_ACCOUNT,
            "-w",
        ];
        let ran = self.run.run(SECURITY, &args, None, SILENT_TIMEOUT);
        if code_of(&ran) != Some(0) {
            return Err(AuthError::SignedOut);
        }
        let blob = base64_lenient(&sealed);
        open_safe_storage(&blob, stdout_of(&ran).trim()).ok_or(AuthError::SignedOut)
    }
}

fn base64_lenient(text: &str) -> Vec<u8> {
    loose_decode(text).unwrap_or_default()
}

// Electron safeStorage v10 on macOS: PBKDF2-HMAC-SHA1 and AES-128-CBC.

fn hmac_sha1(key: &[u8], message: &[&[u8]]) -> [u8; 20] {
    use sha1::{Digest, Sha1};
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..20].copy_from_slice(&Sha1::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha1::new();
    inner.update(block.map(|b| b ^ 0x36));
    for part in message {
        inner.update(part);
    }
    let mut outer = Sha1::new();
    outer.update(block.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

pub fn pbkdf2_sha1(password: &[u8], salt: &[u8], rounds: u32, length: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(length);
    let mut index: u32 = 1;
    while out.len() < length {
        let mut u = hmac_sha1(password, &[salt, &index.to_be_bytes()]);
        let mut t = u;
        for _ in 1..rounds {
            u = hmac_sha1(password, &[&u]);
            for (t, u) in t.iter_mut().zip(u) {
                *t ^= u;
            }
        }
        out.extend_from_slice(&t);
        index += 1;
    }
    out.truncate(length);
    out
}

/// `decryptSafeStorageV10`: None for a blob that is not v10 or does not open.
pub fn open_safe_storage(blob: &[u8], password: &str) -> Option<String> {
    use aes::cipher::{BlockDecrypt, KeyInit};
    let sealed = blob.strip_prefix(b"v10")?;
    if sealed.is_empty() || sealed.len() % 16 != 0 {
        return None;
    }
    let key = pbkdf2_sha1(password.as_bytes(), b"saltysalt", 1003, 16);
    let cipher = aes::Aes128::new_from_slice(&key).ok()?;
    let mut previous = [0x20u8; 16];
    let mut plain = Vec::with_capacity(sealed.len());
    for chunk in sealed.chunks(16) {
        let mut block = aes::Block::clone_from_slice(chunk);
        cipher.decrypt_block(&mut block);
        plain.extend(block.iter().zip(previous).map(|(b, p)| b ^ p));
        previous.copy_from_slice(chunk);
    }
    let pad = usize::from(*plain.last()?);
    if pad == 0
        || pad > 16
        || plain[plain.len() - pad..]
            .iter()
            .any(|b| usize::from(*b) != pad)
    {
        return None;
    }
    plain.truncate(plain.len() - pad);
    String::from_utf8(plain).ok()
}

// Refreshing.

/// `POST /oauth/token` with the refresh grant.
#[derive(Clone)]
pub struct Refresher {
    http: reqwest::Client,
    url: String,
    client_id: String,
}

/// The auth API: `GROKBOT_API_BASE_URL` when it is https (or http on localhost), else
/// the backend. Origin only.
pub fn auth_base() -> String {
    safe_base("GROKBOT_API_BASE_URL", super::wire::BACKEND)
}

/// The sign-in page's site: `GROKBOT_WEBSITE_URL` by the same rule, else cursor.com.
pub fn website() -> String {
    safe_base("GROKBOT_WEBSITE_URL", super::wire::ORIGIN)
}

fn safe_base(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .and_then(|raw| reqwest::Url::parse(raw.trim()).ok())
        .filter(|url| {
            url.scheme() == "https"
                || (url.scheme() == "http"
                    && matches!(url.host_str(), Some("localhost" | "127.0.0.1")))
        })
        .map_or_else(
            || default.to_string(),
            |url| url.origin().ascii_serialization(),
        )
}

pub fn client_id() -> String {
    std::env::var("GROKBOT_AUTH_CLIENT_ID")
        .ok()
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| CLIENT_ID.into())
}

impl Refresher {
    pub fn new(http: reqwest::Client, base: &str, client_id: &str) -> Self {
        Self {
            http,
            url: format!("{}/oauth/token", base.trim_end_matches('/')),
            client_id: client_id.into(),
        }
    }

    /// The new pair, keeping the old refresh token unless it was rotated.
    pub async fn refresh(&self, refresh_token: &str) -> Result<Pair, AuthError> {
        let body = json!({"client_id": self.client_id, "grant_type": "refresh_token",
                          "refresh_token": refresh_token});
        let sent = self
            .http
            .post(&self.url)
            .timeout(REFRESH_TIMEOUT)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|_| AuthError::Network)?;
        let status = sent.status().as_u16();
        let ok = sent.status().is_success();
        let raw = super::wire::read_body(sent, 1 << 20)
            .await
            .map_err(|_| AuthError::Network)?;
        let fields: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        let field = |key: &str| fields.get(key).and_then(Value::as_str);
        if status == 403 && field("error") == Some("sign_in_policy_violation") {
            return Err(AuthError::Policy);
        }
        if status == 401
            || field("error") == Some("invalid_grant")
            || fields.get("shouldLogout") == Some(&Value::Bool(true))
        {
            return Err(AuthError::Ended);
        }
        let access = field("access_token").filter(|t| !t.is_empty());
        match (ok, access) {
            (true, Some(access)) => Ok(Pair {
                access: access.into(),
                refresh: field("refresh_token")
                    .filter(|t| !t.is_empty())
                    .unwrap_or(refresh_token)
                    .into(),
            }),
            _ => Err(AuthError::Network),
        }
    }
}

/// One account's token: its stored pair (refreshed near expiry), else, for the primary
/// account, the Grok Bot app's token. A request never silently runs as another account:
/// only an ended sign-in removes the pair, and the store is read again first, since
/// another grokbot process may have rotated it meanwhile.
pub struct TokenSource {
    store: Arc<dyn PairStore>,
    app: Option<Arc<dyn AppToken>>,
    refresher: Refresher,
    now: fn() -> i64,
    reused: Mutex<Option<(String, Instant)>>,
    flight: tokio::sync::Mutex<()>,
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(value) => value,
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        // The runtime is shutting down: nobody waits for this answer.
        Err(_) => std::future::pending().await,
    }
}

impl TokenSource {
    pub fn new(
        store: Arc<dyn PairStore>,
        app: Option<Arc<dyn AppToken>>,
        refresher: Refresher,
    ) -> Self {
        Self::with_clock(store, app, refresher, now_ms)
    }

    pub fn with_clock(
        store: Arc<dyn PairStore>,
        app: Option<Arc<dyn AppToken>>,
        refresher: Refresher,
        now: fn() -> i64,
    ) -> Self {
        Self {
            store,
            app,
            refresher,
            now,
            reused: Mutex::new(None),
            flight: tokio::sync::Mutex::new(()),
        }
    }

    fn reusable(&self) -> Option<String> {
        let reused = lock(&self.reused);
        reused
            .as_ref()
            .filter(|(token, until)| Instant::now() < *until && !needs_refresh(token, (self.now)()))
            .map(|(token, _)| token.clone())
    }

    /// Forget the reused token, after the backend refused it.
    pub fn forget(&self) {
        *lock(&self.reused) = None;
    }

    /// Keeps a new sign-in's pair (a finished browser sign-in).
    pub async fn save(&self, pair: Pair) -> Result<(), AuthError> {
        let store = self.store.clone();
        let saved = blocking(move || store.save(&pair)).await;
        self.forget();
        saved
    }

    /// Removes the stored sign-in: whether there was one.
    pub async fn remove(&self) -> Result<bool, AuthError> {
        let store = self.store.clone();
        let removed = blocking(move || store.remove()).await;
        self.forget();
        removed
    }

    pub async fn token(&self) -> Result<String, AuthError> {
        if let Some(token) = self.reusable() {
            return Ok(token);
        }
        let _flight = self.flight.lock().await;
        if let Some(token) = self.reusable() {
            return Ok(token);
        }
        let token = self.resolve().await?;
        *lock(&self.reused) = Some((token.clone(), Instant::now() + TOKEN_REUSE));
        Ok(token)
    }

    async fn load(&self) -> Result<Option<Pair>, AuthError> {
        let store = self.store.clone();
        blocking(move || store.load()).await
    }

    async fn resolve(&self) -> Result<String, AuthError> {
        let Some(pair) = self.load().await? else {
            let Some(app) = self.app.clone() else {
                return Err(AuthError::SignedOut);
            };
            return blocking(move || app.read()).await;
        };
        if !needs_refresh(&pair.access, (self.now)()) {
            return Ok(pair.access);
        }
        self.refreshed(pair, false).await
    }

    async fn refreshed(&self, pair: Pair, retried: bool) -> Result<String, AuthError> {
        match self.refresher.refresh(&pair.refresh).await {
            Ok(next) => {
                let store = self.store.clone();
                let saved = next.clone();
                let _ = blocking(move || store.save(&saved)).await;
                Ok(next.access)
            }
            Err(AuthError::Ended) => {
                let current = self.load().await.ok().flatten();
                if let Some(current) = current.filter(|c| !retried && c.refresh != pair.refresh) {
                    if needs_refresh(&current.access, (self.now)()) {
                        return Box::pin(self.refreshed(current, true)).await;
                    }
                    return Ok(current.access);
                }
                let store = self.store.clone();
                blocking(move || store.clear()).await;
                Err(AuthError::Ended)
            }
            Err(error) => {
                if expires_at(&pair.access).is_some_and(|at| at > (self.now)()) {
                    Ok(pair.access)
                } else {
                    Err(error)
                }
            }
        }
    }
}

// accounts.json: the extra accounts' ids and labels.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extra {
    pub id: String,
    pub label: String,
}

/// Agent Hub's lenient read: valid ids kept in order, a missing label numbered.
pub fn load_extras(path: &Path) -> Vec<Extra> {
    let Some(Value::Array(items)) = std::fs::read(path)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
    else {
        return Vec::new();
    };
    let mut cleaned: Vec<Extra> = Vec::new();
    for item in items.iter().filter_map(Value::as_object) {
        let Some(id) = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| valid_account(id))
        else {
            continue;
        };
        let label = item
            .get("label")
            .and_then(Value::as_str)
            .filter(|label| !label.is_empty())
            .map_or_else(|| format!("Account {}", cleaned.len() + 2), String::from);
        cleaned.push(Extra {
            id: id.into(),
            label,
        });
    }
    cleaned
}

#[cfg(test)]
pub mod fake {
    use super::*;
    use std::collections::VecDeque;

    /// One `security` call: its arguments, stdin and timeout.
    pub type Call = (Vec<String>, Option<String>, Duration);

    /// Answers `security` calls in order and records them (stdin included).
    #[derive(Default)]
    pub struct Security {
        pub answers: Mutex<VecDeque<std::io::Result<Ran>>>,
        pub calls: Mutex<Vec<Call>>,
    }

    pub fn ran(code: i32, stdout: &str) -> std::io::Result<Ran> {
        Ok(Ran {
            code: Some(code),
            stdout: stdout.as_bytes().to_vec(),
        })
    }

    impl Security {
        pub fn answering(answers: Vec<std::io::Result<Ran>>) -> Arc<Self> {
            Arc::new(Self {
                answers: Mutex::new(answers.into()),
                calls: Mutex::default(),
            })
        }

        pub fn calls(&self) -> Vec<Call> {
            lock(&self.calls).clone()
        }
    }

    impl Run for Security {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            stdin: Option<&str>,
            timeout: Duration,
        ) -> std::io::Result<Ran> {
            assert_eq!(program, SECURITY);
            lock(&self.calls).push((
                args.iter().map(|a| a.to_string()).collect(),
                stdin.map(String::from),
                timeout,
            ));
            lock(&self.answers)
                .pop_front()
                .unwrap_or_else(|| ran(NOT_FOUND, ""))
        }
    }

    /// A pair store in memory.
    #[derive(Default)]
    pub struct Memory {
        pub pair: Mutex<Option<Pair>>,
        pub saves: Mutex<usize>,
        pub cleared: Mutex<bool>,
    }

    impl Memory {
        pub fn holding(pair: Option<Pair>) -> Arc<Self> {
            Arc::new(Self {
                pair: Mutex::new(pair),
                ..Self::default()
            })
        }
    }

    impl PairStore for Memory {
        fn load(&self) -> Result<Option<Pair>, AuthError> {
            Ok(lock(&self.pair).clone())
        }
        fn save(&self, pair: &Pair) -> Result<(), AuthError> {
            *lock(&self.saves) += 1;
            *lock(&self.pair) = Some(pair.clone());
            Ok(())
        }
        fn clear(&self) {
            *lock(&self.cleared) = true;
            *lock(&self.pair) = None;
        }
    }

    pub struct App(pub Result<String, AuthError>);

    impl AppToken for App {
        fn read(&self) -> Result<String, AuthError> {
            self.0.clone()
        }
    }

    /// A JWT whose `exp` is `exp` seconds.
    pub fn jwt(exp: i64, tag: &str) -> String {
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(json!({"exp": exp, "sub": tag}).to_string());
        format!("e30.{payload}.sig")
    }

    pub fn pair(access: &str, refresh: &str) -> Pair {
        Pair {
            access: access.into(),
            refresh: refresh.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::*;
    use super::*;
    use crate::dot::fake::{Fake, Reply};

    const NOW: i64 = 1_800_000_000_000;

    fn now() -> i64 {
        NOW
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn source(store: Arc<Memory>, app: Option<App>, fake: &Fake) -> TokenSource {
        let refresher = Refresher::new(super::super::wire::test_client(), &fake.origin, CLIENT_ID);
        TokenSource::with_clock(
            store,
            app.map(|app| Arc::new(app) as Arc<dyn AppToken>),
            refresher,
            now,
        )
    }

    #[test]
    fn pbkdf2_matches_rfc_6070_and_safe_storage_opens_what_electron_seals() {
        assert_eq!(
            hex(&pbkdf2_sha1(b"password", b"salt", 1, 20)),
            "0c60c80f961f0e71f3a9b524af6012062fe037a6"
        );
        assert_eq!(
            hex(&pbkdf2_sha1(b"password", b"salt", 2, 20)),
            "ea6c014dc72d6f8ccd1ed92ace1d41f0d8de8957"
        );
        assert_eq!(
            hex(&pbkdf2_sha1(b"peanuts", b"saltysalt", 1003, 16)),
            "d9a09d499b4e1b7461f28e67972c6dbd"
        );
        // Sealed with `openssl enc -aes-128-cbc -K d9a0...6dbd -iv 2020...20`.
        let sealed = [
            b"v10".as_slice(),
            &unhex("ecc8056b782a6dbbd5890a6e332661a8"),
        ]
        .concat();
        assert_eq!(
            open_safe_storage(&sealed, "peanuts").as_deref(),
            Some("token-value")
        );
        let long = "b85f59d60b6876ae85df2160707b7e425d457c0a75d1de486ff3df373bb677fa50a3fd4661b7dbc5b44e83ca5d27460b";
        let sealed = [b"v10".as_slice(), &unhex(long)].concat();
        assert_eq!(
            open_safe_storage(&sealed, "peanuts").as_deref(),
            Some("a-longer-token-value-over-one-block")
        );
        assert_eq!(open_safe_storage(&sealed, "wrong"), None);
        assert_eq!(open_safe_storage(b"v11abc", "peanuts"), None);
        assert_eq!(open_safe_storage(b"v10", "peanuts"), None);
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn unhex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn the_cli_item_is_read_in_grokbots_format_and_its_mode() {
        let value = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"accessToken":"a1","refreshToken":"r1"}"#);
        let attributes = "keychain: \"login\"\n    \"icmt\"<blob>=\"grokbot-cli-access=prompt\"\n";
        let run = Security::answering(vec![ran(0, attributes), ran(0, &format!("{value}\n"))]);
        let store = CliStore::new(run.clone(), true, Path::new("/nonexistent"));
        assert_eq!(store.load().unwrap(), Some(pair("a1", "r1")));
        // Prompt mode: cached for the process, one dialog.
        assert_eq!(store.load().unwrap(), Some(pair("a1", "r1")));
        let calls = run.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(
            calls[0].0,
            [
                "find-generic-password",
                "-a",
                "default",
                "-s",
                "grokbot-cli"
            ]
        );
        assert_eq!(calls[1].0.last().map(String::as_str), Some("-w"));
        assert_eq!(calls[1].2, PROMPT_TIMEOUT);
    }

    #[test]
    fn a_missing_cli_item_is_signed_out_but_a_locked_one_is_an_error() {
        let store = |answers| CliStore::new(Security::answering(answers), true, Path::new("/x"));
        assert_eq!(store(vec![ran(44, "")]).load(), Ok(None));
        assert_eq!(
            store(vec![Err(std::io::ErrorKind::NotFound.into())]).load(),
            Ok(None)
        );
        assert_eq!(
            store(vec![ran(0, ""), ran(51, "")]).load(),
            Err(AuthError::Keychain)
        );
        assert_eq!(
            store(vec![ran(0, ""), Err(std::io::ErrorKind::TimedOut.into())]).load(),
            Err(AuthError::Keychain)
        );
        assert_eq!(store(vec![ran(0, ""), ran(0, "%%%")]).load(), Ok(None));
        let off_mac = CliStore::new(Security::answering(vec![]), false, Path::new("/x"));
        assert_eq!(off_mac.load(), Ok(None));
    }

    #[test]
    fn off_macos_the_primary_sign_in_is_a_private_file() {
        let home =
            std::env::temp_dir().join(format!("grok-home-{}", crate::dot::accounts::random_hex(6)));
        // No `security` off macOS: any call to it would fail the test.
        let linux = CliStore::new(Security::answering(vec![]), false, &home);
        assert_eq!(linux.load(), Ok(None));
        linux.save(&pair("a", "r")).unwrap();
        let file = home.join(".grokbot/credentials.json");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(linux.load(), Ok(Some(pair("a", "r"))));
        assert_eq!(linux.remove(), Ok(true));
        assert_eq!(linux.load(), Ok(None));
        assert_eq!(linux.remove(), Ok(false));
        // A sign-in that cannot be deleted is an error, never "there was none".
        std::fs::create_dir(&file).unwrap();
        assert_eq!(linux.remove(), Err(AuthError::Keychain));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn saving_the_cli_item_keeps_its_mode_and_the_value_off_argv() {
        let attributes = "\"icmt\"<blob>=\"grokbot-cli-access=prompt\"";
        let run = Security::answering(vec![ran(0, attributes), ran(0, "")]);
        let store = CliStore::new(run.clone(), true, Path::new("/x"));
        store.save(&pair("a2", "r2")).unwrap();
        let calls = run.calls();
        assert_eq!(calls[1].0, ["-i"]);
        let line = calls[1].1.clone().unwrap();
        let value = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"accessToken":"a2","refreshToken":"r2"}"#);
        assert_eq!(
            line,
            format!("add-generic-password -U -a default -s grokbot-cli -j grokbot-cli-access=prompt -T \"\" -w {value}\n")
        );
        assert!(CliStore::line(&"x".repeat(4000), "silent").is_none());
    }

    #[test]
    fn a_new_cli_item_takes_the_configured_mode() {
        let home =
            std::env::temp_dir().join(format!("grok-home-{}", crate::dot::accounts::random_hex(6)));
        std::fs::create_dir_all(home.join(".grokbot")).unwrap();
        std::fs::write(
            home.join(".grokbot/grokbot-cli.json"),
            r#"{"keychainAccess":"prompt"}"#,
        )
        .unwrap();
        let run = Security::answering(vec![ran(44, ""), ran(0, "")]);
        CliStore::new(run.clone(), true, &home)
            .save(&pair("a", "r"))
            .unwrap();
        assert!(run.calls()[1]
            .1
            .as_deref()
            .unwrap()
            .contains("access=prompt -T"));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn extra_accounts_keep_agent_hubs_items_and_files() {
        let value = STANDARD.encode(r#"{"accessToken":"a","refreshToken":"r"}"#);
        let run = Security::answering(vec![ran(0, ""), ran(0, &value), ran(36, "")]);
        let store =
            ExtraStore::new(run.clone(), true, Path::new("/x"), "acct-0123456789ab").unwrap();
        store.save(&pair("a", "r")).unwrap();
        let calls = run.calls();
        assert_eq!(
            calls[0].1.as_deref(),
            Some(format!("add-generic-password -U -a acct-0123456789ab -s clovy-grok-account -w {value}\n").as_str())
        );
        // Any read failure is "not signed in".
        assert_eq!(store.load(), Ok(None));
        assert!(ExtraStore::new(run, true, Path::new("/x"), "acct-../../etc").is_none());
        assert!(ExtraStore::line("acct-0123456789ab", &"x".repeat(4096)).is_err());

        let home =
            std::env::temp_dir().join(format!("grok-home-{}", crate::dot::accounts::random_hex(6)));
        let linux = ExtraStore::new(
            Security::answering(vec![]),
            false,
            &home,
            "acct-0123456789ab",
        )
        .unwrap();
        linux.save(&pair("a", "r")).unwrap();
        let file = home.join(".config/mossline/grok-accounts/acct-0123456789ab.json");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(linux.load(), Ok(Some(pair("a", "r"))));
        linux.clear();
        assert_eq!(linux.load(), Ok(None));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn the_app_token_is_found_for_the_active_account() {
        let accounts = json!({"active": "b", "accounts": {"a": {"cursor-access-token": "AAA"},
                                                         "b": {"cursor-access-token": "BBB"}}});
        let file = json!({"cursor-accounts": accounts.to_string()}).to_string();
        assert_eq!(active_token(file.as_bytes()).as_deref(), Some("BBB"));
        assert_eq!(active_token(br#"{"cursor-accounts": {}}"#), None);
        assert_eq!(active_token(b"nope"), None);
        let off_mac = AppKeychain::new(Security::answering(vec![]), false, Path::new("/x"));
        assert_eq!(off_mac.read(), Err(AuthError::SignedOut));
    }

    #[test]
    fn a_fresh_pair_is_used_as_it_is_and_reused() {
        let fake = Fake::queue(vec![]);
        let fresh = jwt(NOW / 1000 + 3600, "fresh");
        let tokens = source(Memory::holding(Some(pair(&fresh, "r"))), None, &fake);
        let rt = runtime();
        assert_eq!(rt.block_on(tokens.token()), Ok(fresh.clone()));
        assert_eq!(rt.block_on(tokens.token()), Ok(fresh));
        assert!(fake.seen().is_empty());
    }

    #[test]
    fn a_stale_pair_is_refreshed_with_the_apps_client_id_and_a_rotated_token_kept() {
        let next = jwt(NOW / 1000 + 3600, "next");
        let fake = Fake::queue(vec![Reply::json(
            200,
            json!({"access_token": next, "refresh_token": "r2"}),
        )]);
        let store = Memory::holding(Some(pair(&jwt(NOW / 1000 + 60, "old"), "r1")));
        let tokens = source(store.clone(), None, &fake);
        assert_eq!(runtime().block_on(tokens.token()), Ok(next.clone()));
        assert_eq!(*lock(&store.pair), Some(pair(&next, "r2")));
        let seen = fake.seen();
        assert_eq!(seen[0].path(), "/oauth/token");
        let body: Value = serde_json::from_str(&seen[0].body).unwrap();
        assert_eq!(
            body,
            json!({"client_id": CLIENT_ID, "grant_type": "refresh_token", "refresh_token": "r1"})
        );

        let kept = Fake::queue(vec![Reply::json(200, json!({"access_token": "plain"}))]);
        let store = Memory::holding(Some(pair("no-exp", "r1")));
        assert_eq!(
            runtime().block_on(source(store.clone(), None, &kept).token()),
            Ok("plain".into())
        );
        assert_eq!(*lock(&store.pair), Some(pair("plain", "r1")));
    }

    #[test]
    fn an_ended_sign_in_is_cleared_unless_another_process_rotated_it() {
        for reply in [
            Reply::json(401, json!({})),
            Reply::json(400, json!({"error": "invalid_grant"})),
            Reply::json(200, json!({"shouldLogout": true})),
        ] {
            let fake = Fake::queue(vec![reply]);
            let store = Memory::holding(Some(pair("stale", "r1")));
            let tokens = source(store.clone(), Some(App(Ok("app".into()))), &fake);
            assert_eq!(runtime().block_on(tokens.token()), Err(AuthError::Ended));
            assert!(*lock(&store.cleared));
        }

        struct Rotating {
            loads: Mutex<usize>,
        }
        impl PairStore for Rotating {
            fn load(&self) -> Result<Option<Pair>, AuthError> {
                let mut loads = lock(&self.loads);
                *loads += 1;
                Ok(Some(if *loads == 1 {
                    pair("stale", "r1")
                } else {
                    pair(&jwt(NOW / 1000 + 3600, "theirs"), "r2")
                }))
            }
            fn save(&self, _: &Pair) -> Result<(), AuthError> {
                Ok(())
            }
            fn clear(&self) {
                panic!("a rotated pair is not cleared");
            }
        }
        let fake = Fake::queue(vec![Reply::json(401, json!({}))]);
        let refresher = Refresher::new(super::super::wire::test_client(), &fake.origin, CLIENT_ID);
        let tokens = TokenSource::with_clock(
            Arc::new(Rotating {
                loads: Mutex::new(0),
            }),
            None,
            refresher,
            now,
        );
        assert_eq!(
            runtime().block_on(tokens.token()),
            Ok(jwt(NOW / 1000 + 3600, "theirs"))
        );
    }

    #[test]
    fn other_refresh_failures_keep_the_pair_and_a_still_valid_token() {
        let soon = jwt(NOW / 1000 + 120, "soon");
        let fake = Fake::queue(vec![Reply::json(500, json!({}))]);
        let store = Memory::holding(Some(pair(&soon, "r1")));
        assert_eq!(
            runtime().block_on(source(store.clone(), None, &fake).token()),
            Ok(soon.clone())
        );
        assert!(!*lock(&store.cleared));

        let gone = jwt(NOW / 1000 - 10, "gone");
        let fake = Fake::queue(vec![Reply::json(503, json!({}))]);
        let store = Memory::holding(Some(pair(&gone, "r1")));
        assert_eq!(
            runtime().block_on(source(store, None, &fake).token()),
            Err(AuthError::Network)
        );

        let fake = Fake::queue(vec![Reply::json(
            403,
            json!({"error": "sign_in_policy_violation"}),
        )]);
        let store = Memory::holding(Some(pair(&gone, "r1")));
        assert_eq!(
            runtime().block_on(source(store, None, &fake).token()),
            Err(AuthError::Policy)
        );
    }

    #[test]
    fn without_a_pair_the_primary_uses_the_app_and_an_extra_is_signed_out() {
        let fake = Fake::queue(vec![]);
        let app = source(
            Memory::holding(None),
            Some(App(Ok("app-token".into()))),
            &fake,
        );
        assert_eq!(runtime().block_on(app.token()), Ok("app-token".into()));
        let extra = source(Memory::holding(None), None, &fake);
        assert_eq!(runtime().block_on(extra.token()), Err(AuthError::SignedOut));
    }

    #[test]
    fn accounts_json_is_read_leniently() {
        let dir = std::env::temp_dir().join(format!(
            "grok-accts-{}",
            crate::dot::accounts::random_hex(6)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("accounts.json");
        std::fs::write(
            &path,
            r#"[{"id":"acct-0123456789ab","label":"Work"},{"id":"bad"},{"id":"acct-ffffffffffff"},7]"#,
        )
        .unwrap();
        assert_eq!(
            load_extras(&path),
            [
                Extra {
                    id: "acct-0123456789ab".into(),
                    label: "Work".into()
                },
                Extra {
                    id: "acct-ffffffffffff".into(),
                    label: "Account 3".into()
                }
            ]
        );
        std::fs::write(&path, "{}").unwrap();
        assert!(load_extras(&path).is_empty());
        assert!(load_extras(&dir.join("missing.json")).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn jwt_expiry_reads_seconds_as_milliseconds() {
        assert_eq!(expires_at(&jwt(100, "x")), Some(100_000));
        assert_eq!(expires_at("opaque"), None);
        assert!(needs_refresh("opaque", NOW));
        assert!(needs_refresh(&jwt(NOW / 1000 + 200, "x"), NOW));
        assert!(!needs_refresh(&jwt(NOW / 1000 + 400, "x"), NOW));
        assert_eq!(
            format!("{:?}", pair("secret", "secret")),
            "Pair([redacted])"
        );
    }
}
