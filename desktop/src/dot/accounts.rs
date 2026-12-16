//! The ChatGPT sign-ins the Dot core owns: one record per account, kept in Keychain, and
//! renewed by the core alone.
//!
//! Ports `login_id` and `identity` from the removed `agent-hub/dot_chatgpt.py`, and `Vault`, `read_local`,
//! `Links` and `CodexOAuth.refresh` from the removed `agent-hub/dot_signin.py`; those were the reference
//! for the rules here. The website-session renewal (`/api/auth/session` with the session
//! cookie) is new: Python never renewed a window sign-in, the bridge did.
//!
//! The core imports the sign-ins of the old Dots bridge (Clovy 0.2.4 and earlier) once, from
//! its files and Keychain items, and owns them from then on. The bridge never needs to run.
//! OpenAI rotates a refresh token on use, so once the core has renewed one, the old copy no
//! longer works.
//!
//! No token ever appears in an error, a log line or a `Debug` string.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use base64::engine::DecodePaddingMode;
use base64::Engine;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

/// Codex's public OAuth client, which device sign-ins were made with.
pub const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
pub const AUTH_ORIGIN: &str = "https://auth.openai.com";
pub const CHATGPT_ORIGIN: &str = "https://chatgpt.com";
/// The website's session cookie. next-auth splits a long one into `.0`, `.1`, ... chunks.
pub const SESSION_COOKIE: &str = "__Secure-next-auth.session-token";
pub const SAFARI: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 \
                          (KHTML, like Gecko) Version/18.0 Safari/605.1.15";
/// The core's own Keychain service.
pub const SERVICE: &str = "com.clovy.dot.core";
/// Agent Hub's Keychain service: device refresh tokens, read once at cutover.
pub const OLD_SERVICE: &str = "com.clovy.dot.chatgpt";
pub const TIMEOUT: Duration = Duration::from_secs(30);

/// Renew when the access token has less than this left (seconds).
pub const RENEW_BEFORE: i64 = 3600;
pub const BACKOFF_FIRST: i64 = 5 * 60;
pub const BACKOFF_MOST: i64 = 3600;
const DAY: i64 = 86400;
/// What OpenAI answers when a refresh token was rotated, reused or revoked.
const REVOKED_CODES: [&str; 4] = [
    "invalid_grant",
    "refresh_token_expired",
    "refresh_token_reused",
    "refresh_token_invalidated",
];

pub const NETWORK: &str = "Could not reach ChatGPT. Check the connection and try again.";
pub const REFUSED: &str = "ChatGPT did not accept this sign-in. Try Sign in another way.";
pub const ENDED: &str = "ChatGPT ended this sign-in. Sign in again.";
pub const KEYCHAIN: &str = "Could not save the ChatGPT sign-in in Keychain.";
pub const KEYCHAIN_READ: &str = "Could not read the ChatGPT sign-in from Keychain.";
pub const ATTENTION: &str = "Sign in again soon. Clovy could not renew this ChatGPT sign-in.";
pub const RENEW_SESSION: &str = "The ChatGPT session needs to be renewed.";
pub const NOT_HERE: &str = "That ChatGPT account is not signed in here.";
pub const BRIDGE_UNREADABLE: &str = "Could not read the Dots bridge sign-ins.";

/// Every failure here, as the text the person sees. None carries a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountError {
    /// OpenAI or ChatGPT ended the sign-in, or it belongs to another account.
    NeedsSignIn,
    Network,
    Refused,
    /// Renewal keeps failing and is backing off; or nothing newer to renew with yet.
    Failing,
    Keychain,
    KeychainRead,
    NotHere,
    BridgeUnreadable,
}

impl fmt::Display for AccountError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NeedsSignIn => ENDED,
            Self::Network => NETWORK,
            Self::Refused => REFUSED,
            Self::Failing => ATTENTION,
            Self::Keychain => KEYCHAIN,
            Self::KeychainRead => KEYCHAIN_READ,
            Self::NotHere => NOT_HERE,
            Self::BridgeUnreadable => BRIDGE_UNREADABLE,
        })
    }
}

impl std::error::Error for AccountError {}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// Identity.

/// What a ChatGPT access token says about itself.
#[derive(Clone, PartialEq, Eq)]
pub struct Identity {
    pub account: String,
    pub user: String,
    /// `chatgpt_account_user_id`, or "".
    pub account_user: String,
    /// Unix seconds.
    pub expires: i64,
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("expires", &self.expires)
            .finish_non_exhaustive()
    }
}

const JWT_PART: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::URL_SAFE,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

fn claims(token: &str) -> Option<Map<String, Value>> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let raw = JWT_PART.decode(parts[1]).ok()?;
    match serde_json::from_slice(&raw).ok()? {
        Value::Object(claims) => Some(claims),
        _ => None,
    }
}

/// `identity`: the account, user and expiry a ChatGPT access token carries.
pub fn identity(token: &str) -> Option<Identity> {
    let claims = claims(token)?;
    let auth = claims.get("https://api.openai.com/auth")?.as_object()?;
    let text = |key: &str| auth.get(key).and_then(Value::as_str).unwrap_or("");
    let (account, user) = (text("chatgpt_account_id"), text("chatgpt_user_id"));
    let expires = claims.get("exp").and_then(Value::as_f64)?;
    if account.is_empty() || user.is_empty() || expires.is_nan() || expires <= 0.0 {
        return None;
    }
    Some(Identity {
        account: account.into(),
        user: user.into(),
        account_user: text("chatgpt_account_user_id").into(),
        expires: expires.floor() as i64,
    })
}

/// `login_id`: the bridge's login id, sha256 of `<account>\0<user>` in hex.
pub fn login_id(token: &str) -> Option<String> {
    let who = identity(token)?;
    let digest = Sha256::digest(format!("{}\0{}", who.account, who.user).as_bytes());
    Some(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn safe_key(key: &str) -> bool {
    (1..=128).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

// The record.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Codex device-code sign-in: renews with its OAuth refresh token.
    Device,
    /// "Use ChatGPT on this Mac": re-reads `~/.codex/auth.json`, never renews itself.
    Mac,
    /// The ChatGPT sign-in window: renews with the website session token.
    Web,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Device => "device",
            Self::Mac => "mac",
            Self::Web => "web",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "device" => Some(Self::Device),
            "mac" => Some(Self::Mac),
            "web" => Some(Self::Web),
            _ => None,
        }
    }
}

/// One signed-in ChatGPT account.
#[derive(Clone, PartialEq)]
pub struct Account {
    /// 64 hex, [`login_id`] of the access token.
    pub login: String,
    pub kind: Kind,
    pub access_token: String,
    /// When the access token expires, Unix seconds.
    pub expires: i64,
    /// Device: the OAuth refresh token. Web: the website session token. Mac: none.
    pub secret: Option<String>,
    /// The bridge's room state per ChatGPT room id: `dot_member`, `human_member`, `linked`,
    /// `baseline` and `profile.{id, messaging_room_id}`, as `history::project_history` reads it.
    pub rooms: BTreeMap<String, Value>,
}

impl fmt::Debug for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Account")
            .field("login", &self.login)
            .field("kind", &self.kind)
            .field("expires", &self.expires)
            .field("rooms", &self.rooms)
            .finish_non_exhaustive()
    }
}

impl Account {
    /// A record for `access_token`, or None when the token carries no ChatGPT identity.
    pub fn new(kind: Kind, access_token: &str, secret: Option<String>) -> Option<Self> {
        let who = identity(access_token)?;
        Some(Self {
            login: login_id(access_token)?,
            kind,
            access_token: access_token.into(),
            expires: who.expires,
            secret: secret.filter(|s| !s.is_empty()),
            rooms: BTreeMap::new(),
        })
    }

    fn renewed(&self, access_token: &str, secret: Option<String>) -> Option<Self> {
        let who = identity(access_token)?;
        Some(Self {
            access_token: access_token.into(),
            expires: who.expires,
            secret,
            ..self.clone()
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "login": self.login,
            "kind": self.kind.as_str(),
            "access_token": self.access_token,
            "expires": self.expires,
            "secret": self.secret,
            "rooms": self.rooms,
        })
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        let text = |key: &str| value.get(key).and_then(Value::as_str);
        let login = text("login").filter(|l| safe_key(l))?;
        let access_token = text("access_token").filter(|t| !t.is_empty())?;
        let rooms = match value.get("rooms") {
            Some(Value::Object(rooms)) => {
                rooms.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
            }
            _ => BTreeMap::new(),
        };
        Some(Self {
            login: login.into(),
            kind: Kind::parse(text("kind")?)?,
            access_token: access_token.into(),
            expires: value.get("expires").and_then(Value::as_i64)?,
            secret: text("secret").filter(|s| !s.is_empty()).map(String::from),
            rooms,
        })
    }
}

/// The parts of the bridge's room state the core keeps, or None when it has no profile.
pub fn keep_room(state: &Value) -> Option<Value> {
    let state = state.as_object()?;
    let profile = state.get("profile")?.as_object()?;
    let mut kept = Map::new();
    for key in ["dot_member", "human_member", "linked", "baseline"] {
        if let Some(value) = state.get(key).filter(|v| !v.is_null()) {
            kept.insert(key.into(), value.clone());
        }
    }
    let mut keep_profile = Map::new();
    for key in ["id", "messaging_room_id"] {
        if let Some(value) = profile.get(key).filter(|v| !v.is_null()) {
            keep_profile.insert(key.into(), value.clone());
        }
    }
    kept.insert("profile".into(), Value::Object(keep_profile));
    Some(Value::Object(kept))
}

// Running helper programs.

/// What a helper program left behind.
pub struct Ran {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
}

/// Runs `/usr/bin/security` and `/usr/bin/sqlite3`; tests answer instead.
pub trait Run: Send + Sync {
    fn run(
        &self,
        program: &str,
        args: &[&str],
        stdin: Option<&str>,
        timeout: Duration,
    ) -> std::io::Result<Ran>;
}

/// The real programs.
pub struct System;

impl Run for System {
    fn run(
        &self,
        program: &str,
        args: &[&str],
        stdin: Option<&str>,
        timeout: Duration,
    ) -> std::io::Result<Ran> {
        let mut command = Command::new(program);
        crate::base::host::host_environment(&mut command);
        let mut child = command
            .args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        if let (Some(text), Some(mut input)) = (stdin, child.stdin.take()) {
            input.write_all(text.as_bytes())?;
        }
        let mut output = child.stdout.take();
        let reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(output) = output.as_mut() {
                let _ = output.read_to_end(&mut bytes);
            }
            bytes
        });
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        Ok(Ran {
            code: status.code(),
            stdout: reader.join().unwrap_or_default(),
        })
    }
}

// Secret storage.

/// A small secret store: ASCII values by key. Keys match `[A-Za-z0-9._-]{1,128}`.
pub trait Secrets: Send + Sync {
    /// The value, None when there is none, `KeychainRead` when the store cannot be read.
    fn read(&self, key: &str) -> Result<Option<String>, AccountError>;
    fn write(&self, key: &str, value: &str) -> Result<(), AccountError>;
    /// Tolerates a missing item.
    fn delete(&self, key: &str);
}

const SECURITY: &str = "/usr/bin/security";
/// `security -i` reads 4096 bytes at a time: a longer line runs as several commands.
const LINE_LIMIT: usize = 4000;
/// errSecItemNotFound, as `security` exits.
const NOT_FOUND: i32 = 44;
const CHUNK: usize = 3000;
const MAX_CHUNKS: usize = 64;
const CHUNKED: &str = "chunks:";

/// Generic passwords in the login Keychain through `/usr/bin/security`, as Python's `Vault`
/// keeps them: the value goes in on stdin (`security -i`), never in arguments. A value whose
/// line would reach 4000 bytes is split over items `<key>.0`, `<key>.1`, ... and the item
/// `<key>` holds `chunks:<n>`.
pub struct Keychain {
    run: Arc<dyn Run>,
    service: String,
}

impl Keychain {
    pub fn new(run: Arc<dyn Run>, service: &str) -> Self {
        Self {
            run,
            service: service.into(),
        }
    }

    fn line(&self, key: &str, value: &str) -> String {
        format!(
            "add-generic-password -U -a {key} -s {} -w {value}\n",
            self.service
        )
    }

    fn find(&self, key: &str) -> Result<Option<String>, AccountError> {
        let args = [
            "find-generic-password",
            "-a",
            key,
            "-s",
            &self.service,
            "-w",
        ];
        match self.run.run(SECURITY, &args, None, Duration::from_secs(8)) {
            Ok(Ran {
                code: Some(0),
                stdout,
            }) => Ok(Some(String::from_utf8_lossy(&stdout).trim().to_string())),
            Ok(Ran {
                code: Some(NOT_FOUND),
                ..
            }) => Ok(None),
            _ => Err(AccountError::KeychainRead),
        }
    }

    fn add(&self, key: &str, value: &str) -> Result<(), AccountError> {
        let line = self.line(key, value);
        if line.len() >= LINE_LIMIT {
            return Err(AccountError::Keychain);
        }
        match self
            .run
            .run(SECURITY, &["-i"], Some(&line), Duration::from_secs(10))
        {
            Ok(Ran { code: Some(0), .. }) => Ok(()),
            _ => Err(AccountError::Keychain),
        }
    }

    fn remove(&self, key: &str) {
        let args = ["delete-generic-password", "-a", key, "-s", &self.service];
        let _ = self.run.run(SECURITY, &args, None, Duration::from_secs(8));
    }

    fn chunks(head: &str) -> Option<usize> {
        head.strip_prefix(CHUNKED)?
            .parse()
            .ok()
            .filter(|n| (1..=MAX_CHUNKS).contains(n))
    }
}

impl Secrets for Keychain {
    fn read(&self, key: &str) -> Result<Option<String>, AccountError> {
        if !safe_key(key) {
            return Ok(None);
        }
        let Some(head) = self.find(key)? else {
            return Ok(None);
        };
        let Some(count) = Self::chunks(&head) else {
            return Ok(Some(head));
        };
        let mut value = String::new();
        for index in 0..count {
            match self.find(&format!("{key}.{index}"))? {
                Some(part) => value.push_str(&part),
                None => return Ok(None),
            }
        }
        Ok(Some(value))
    }

    fn write(&self, key: &str, value: &str) -> Result<(), AccountError> {
        // Values are base64: nothing in them can split the `security -i` command line.
        let plain = value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='));
        if !safe_key(key) || key.len() > 120 || value.is_empty() || !plain {
            return Err(AccountError::Keychain);
        }
        let before = self
            .find(key)
            .ok()
            .flatten()
            .and_then(|head| Self::chunks(&head))
            .unwrap_or(0);
        let kept = if self.line(key, value).len() < LINE_LIMIT {
            self.add(key, value)?;
            0
        } else {
            let parts: Vec<&str> = value
                .as_bytes()
                .chunks(CHUNK)
                .map(|part| std::str::from_utf8(part).unwrap_or(""))
                .collect();
            if parts.len() > MAX_CHUNKS {
                return Err(AccountError::Keychain);
            }
            for (index, part) in parts.iter().enumerate() {
                self.add(&format!("{key}.{index}"), part)?;
            }
            self.add(key, &format!("{CHUNKED}{}", parts.len()))?;
            parts.len()
        };
        for index in kept..before {
            self.remove(&format!("{key}.{index}"));
        }
        Ok(())
    }

    fn delete(&self, key: &str) {
        if !safe_key(key) {
            return;
        }
        let parts = self
            .find(key)
            .ok()
            .flatten()
            .and_then(|head| Self::chunks(&head))
            .unwrap_or(0);
        for index in 0..parts {
            self.remove(&format!("{key}.{index}"));
        }
        self.remove(key);
    }
}

/// Off macOS: one JSON object in a 0600 file, as Python's `Vault` falls back to `tokens.json`.
pub struct FileSecrets {
    path: PathBuf,
    lock: Mutex<()>,
}

impl FileSecrets {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    fn saved(&self) -> Map<String, Value> {
        std::fs::read(&self.path)
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .and_then(|value: Value| match value {
                Value::Object(saved) => Some(saved),
                _ => None,
            })
            .unwrap_or_default()
    }
}

impl Secrets for FileSecrets {
    fn read(&self, key: &str) -> Result<Option<String>, AccountError> {
        let _held = lock(&self.lock);
        Ok(self
            .saved()
            .get(key)
            .and_then(Value::as_str)
            .map(String::from))
    }

    fn write(&self, key: &str, value: &str) -> Result<(), AccountError> {
        if !safe_key(key) {
            return Err(AccountError::Keychain);
        }
        let _held = lock(&self.lock);
        let mut saved = self.saved();
        saved.insert(key.into(), Value::String(value.into()));
        write_private(&self.path, Value::Object(saved).to_string().as_bytes())
            .map_err(|_| AccountError::Keychain)
    }

    fn delete(&self, key: &str) {
        let _held = lock(&self.lock);
        let mut saved = self.saved();
        if saved.remove(key).is_some() {
            let _ = write_private(&self.path, Value::Object(saved).to_string().as_bytes());
        }
    }
}

/// `write_private`: the parent made 0700, the file replaced atomically with a 0600 one.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    let mut dirs = std::fs::DirBuilder::new();
    dirs.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut dirs, 0o700);
    dirs.create(parent)?;
    let name = path
        .file_name()
        .ok_or(std::io::ErrorKind::InvalidInput)?
        .to_string_lossy();
    let temporary = parent.join(format!(".{name}.{}.tmp", random_hex(8)));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options.open(&temporary).and_then(|mut file| {
        file.write_all(bytes)?;
        file.sync_all()
    });
    match written.and_then(|()| std::fs::rename(&temporary, path)) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = std::fs::remove_file(&temporary);
            Err(error)
        }
    }
}

/// `bytes` random bytes as hex.
pub fn random_hex(bytes: usize) -> String {
    random_bytes(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Random bytes from the OS; falls back to std's per-process hasher seeds.
pub fn random_bytes(bytes: usize) -> Vec<u8> {
    let mut buffer = vec![0u8; bytes];
    if getrandom::fill(&mut buffer).is_err() {
        use std::hash::{BuildHasher, Hasher};
        for (index, chunk) in buffer.chunks_mut(8).enumerate() {
            let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
            hasher.write_usize(index);
            hasher.write_u128(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos()),
            );
            let mut second = std::collections::hash_map::RandomState::new().build_hasher();
            second.write_u64(hasher.finish());
            let value = second.finish().to_le_bytes();
            chunk.copy_from_slice(&value[..chunk.len()]);
        }
    }
    buffer
}

/// The store this platform uses: Keychain on macOS, else a 0600 file in the Dot data dir.
pub fn system_secrets(dot_dir: &Path) -> Arc<dyn Secrets> {
    if cfg!(target_os = "macos") {
        Arc::new(Keychain::new(Arc::new(System), SERVICE))
    } else {
        Arc::new(FileSecrets::new(dot_dir.join("core-accounts.json")))
    }
}

/// The key of the list of saved login ids (a login id is 64 hex, so it never collides).
const INDEX: &str = "index";

/// Account records in a [`Secrets`] store: each under its login id, as base64 of its JSON,
/// plus an index of the login ids (Keychain cannot list a service's items).
pub struct Vault {
    secrets: Arc<dyn Secrets>,
    lock: Mutex<()>,
}

fn decode(raw: &str) -> Option<Value> {
    serde_json::from_slice(&STANDARD.decode(raw.trim()).ok()?).ok()
}

fn encode(value: &Value) -> String {
    STANDARD.encode(value.to_string())
}

impl Vault {
    pub fn new(secrets: Arc<dyn Secrets>) -> Self {
        Self {
            secrets,
            lock: Mutex::new(()),
        }
    }

    pub fn load(&self, login: &str) -> Result<Option<Account>, AccountError> {
        if !safe_key(login) || login == INDEX {
            return Ok(None);
        }
        let _held = lock(&self.lock);
        let Some(raw) = self.secrets.read(login)? else {
            return Ok(None);
        };
        Ok(decode(&raw)
            .and_then(|value| Account::from_json(&value))
            .filter(|account| account.login == login))
    }

    pub fn save(&self, account: &Account) -> Result<(), AccountError> {
        if !safe_key(&account.login) || account.login == INDEX {
            return Err(AccountError::Keychain);
        }
        let _held = lock(&self.lock);
        self.secrets
            .write(&account.login, &encode(&account.to_json()))?;
        let mut logins = self.index().map_err(|_| AccountError::Keychain)?;
        if !logins.contains(&account.login) {
            logins.push(account.login.clone());
            self.secrets.write(INDEX, &encode(&json!(logins)))?;
        }
        Ok(())
    }

    pub fn clear(&self, login: &str) {
        if !safe_key(login) || login == INDEX {
            return;
        }
        let _held = lock(&self.lock);
        self.secrets.delete(login);
        if let Ok(mut logins) = self.index() {
            let before = logins.len();
            logins.retain(|saved| saved != login);
            if logins.len() != before {
                let _ = self.secrets.write(INDEX, &encode(&json!(logins)));
            }
        }
    }

    /// The saved login ids, in the order they were first saved.
    pub fn logins(&self) -> Result<Vec<String>, AccountError> {
        let _held = lock(&self.lock);
        self.index()
    }

    fn index(&self) -> Result<Vec<String>, AccountError> {
        let Some(raw) = self.secrets.read(INDEX)? else {
            return Ok(Vec::new());
        };
        Ok(decode(&raw)
            .and_then(|value| value.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|login| login.as_str().filter(|l| safe_key(l)).map(String::from))
            .collect())
    }
}

// ~/.codex/auth.json.

/// The ChatGPT sign-in Codex keeps on this Mac.
#[derive(Clone)]
pub struct Local {
    pub access_token: String,
    pub email: String,
    pub login: String,
    pub expires: i64,
}

impl fmt::Debug for Local {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Local")
            .field("login", &self.login)
            .field("expires", &self.expires)
            .finish_non_exhaustive()
    }
}

/// `read_local`: the sign-in in Codex's `auth.json` when Clovy may use it (ChatGPT mode,
/// Codex's own client, more than a day left). Never writes the file.
pub fn read_local(path: &Path, now: i64) -> Option<Local> {
    let saved: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let tokens = saved.get("tokens")?.as_object()?;
    if saved.get("auth_mode").and_then(Value::as_str) != Some("chatgpt") {
        return None;
    }
    let provenance = match tokens.get("oauth_provenance") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(provenance)) => provenance.clone(),
        Some(_) => return None,
    };
    if provenance.get("client_id").and_then(Value::as_str) != Some(CLIENT_ID) {
        return None;
    }
    let access = tokens.get("access_token").and_then(Value::as_str)?;
    let who = identity(access)?;
    if who.expires - now <= DAY {
        return None;
    }
    let email = tokens
        .get("id_token")
        .and_then(Value::as_str)
        .and_then(claims)
        .and_then(|claims| {
            claims
                .get("email")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_default();
    Some(Local {
        access_token: access.into(),
        email,
        login: login_id(access)?,
        expires: who.expires,
    })
}

// One-time import at cutover.

/// One row of the bridge's `user_login` table.
#[derive(Clone)]
pub struct BridgeLogin {
    pub id: String,
    pub access_token: Option<String>,
    pub session_token: Option<String>,
    /// Already narrowed by [`keep_room`].
    pub rooms: BTreeMap<String, Value>,
}

impl fmt::Debug for BridgeLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BridgeLogin")
            .field("id", &self.id)
            .field("rooms", &self.rooms)
            .finish_non_exhaustive()
    }
}

const SQLITE: &str = "/usr/bin/sqlite3";

/// A SQLite URI path: everything but unreserved characters and `/` percent-encoded.
fn uri_path(path: &Path) -> String {
    let mut out = String::new();
    for byte in path.to_string_lossy().bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Reads `user_login` from the bridge's `bridge.db` with the system `sqlite3`, read-only and
/// immutable, so the running bridge is never disturbed.
pub fn bridge_logins(run: &dyn Run, database: &Path) -> Result<Vec<BridgeLogin>, AccountError> {
    let uri = format!("file:{}?immutable=1", uri_path(database));
    let args = [
        "-readonly",
        "-json",
        uri.as_str(),
        "select id, metadata from user_login",
    ];
    match run.run(SQLITE, &args, None, Duration::from_secs(10)) {
        Ok(Ran {
            code: Some(0),
            stdout,
        }) => parse_bridge_logins(&String::from_utf8_lossy(&stdout)),
        _ => Err(AccountError::BridgeUnreadable),
    }
}

/// The rows of `sqlite3 -json` output (nothing at all when the table is empty).
pub fn parse_bridge_logins(output: &str) -> Result<Vec<BridgeLogin>, AccountError> {
    if output.trim().is_empty() {
        return Ok(Vec::new());
    }
    let rows: Value = serde_json::from_str(output).map_err(|_| AccountError::BridgeUnreadable)?;
    let rows = rows.as_array().ok_or(AccountError::BridgeUnreadable)?;
    let mut logins = Vec::new();
    for row in rows {
        let Some(id) = row
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        let metadata = match row.get("metadata") {
            Some(Value::String(text)) => serde_json::from_str(text).unwrap_or(Value::Null),
            Some(value) => value.clone(),
            None => Value::Null,
        };
        let credentials = metadata.get("credentials");
        let credential = |key: &str| {
            credentials
                .and_then(|c| c.get(key))
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .map(String::from)
        };
        let rooms = match metadata.get("rooms") {
            Some(Value::Object(rooms)) => rooms
                .iter()
                .filter_map(|(room, state)| Some((room.clone(), keep_room(state)?)))
                .collect(),
            _ => BTreeMap::new(),
        };
        logins.push(BridgeLogin {
            id: id.into(),
            access_token: credential("access_token"),
            session_token: credential("session_token"),
            rooms,
        });
    }
    Ok(logins)
}

/// `Links`: which logins Agent Hub linked from where (`mac` or `device`). Missing or broken
/// files read as empty.
pub fn read_links(path: &Path) -> BTreeMap<String, String> {
    let saved: Value = std::fs::read(path)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or(Value::Null);
    let Some(saved) = saved.as_object() else {
        return BTreeMap::new();
    };
    saved
        .iter()
        .filter_map(|(login, link)| {
            let source = link.as_object()?.get("source")?.as_str()?;
            matches!(source, "mac" | "device").then(|| (login.clone(), source.to_string()))
        })
        .collect()
}

/// What an import found: the accounts to save and the login ids it could not use.
#[derive(Debug, Default)]
pub struct Import {
    pub accounts: Vec<Account>,
    pub skipped: Vec<String>,
}

fn old_refresh_token(old: &dyn Secrets, login: &str) -> Option<String> {
    let raw = old.read(login).ok()??;
    decode(&raw)?
        .get("refresh_token")?
        .as_str()
        .filter(|t| !t.is_empty())
        .map(String::from)
}

/// Turns the bridge's logins into the core's records. A `device` link renews with its refresh
/// token from Agent Hub's Keychain item; a `mac` link re-reads Codex's file; any other login
/// (a window sign-in) renews with the bridge's website session token. A device link whose
/// Keychain item is gone falls back to the session token.
pub fn import(
    logins: &[BridgeLogin],
    links: &BTreeMap<String, String>,
    old: &dyn Secrets,
) -> Import {
    let mut found = Import::default();
    for row in logins {
        let access = row.access_token.as_deref().unwrap_or("");
        if login_id(access).as_deref() != Some(row.id.as_str()) {
            found.skipped.push(row.id.clone());
            continue;
        }
        let web = row
            .session_token
            .clone()
            .map(|token| (Kind::Web, Some(token)));
        let chosen = match links.get(&row.id).map(String::as_str) {
            Some("mac") => Some((Kind::Mac, None)),
            Some("device") => old_refresh_token(old, &row.id)
                .map(|token| (Kind::Device, Some(token)))
                .or(web),
            _ => web,
        };
        match chosen.and_then(|(kind, secret)| Account::new(kind, access, secret)) {
            Some(mut account) => {
                account.rooms = row.rooms.clone();
                found.accounts.push(account);
            }
            None => found.skipped.push(row.id.clone()),
        }
    }
    found
}

/// Reads everything an import needs from disk: `bridge.db`, `links.json` and Agent Hub's
/// Keychain items. Saves nothing.
pub fn import_from_disk(
    run: Arc<dyn Run>,
    bridge_db: &Path,
    links: &Path,
) -> Result<Import, AccountError> {
    let logins = bridge_logins(run.as_ref(), bridge_db)?;
    // Without the Matrix room ids the old archive files only rebuild, so a failure here
    // costs nothing more than that.
    let portals = bridge_portals(run.as_ref(), bridge_db).unwrap_or_default();
    let old = Keychain::new(run, OLD_SERVICE);
    let mut found = import(&logins, &read_links(links), &old);
    attach_matrix_rooms(&mut found.accounts, &portals);
    Ok(found)
}

/// One row of the bridge's `portal` table: which Matrix room shows a ChatGPT room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Portal {
    pub receiver: String,
    pub id: String,
    pub mxid: String,
}

/// Reads `portal` from `bridge.db` the way [`bridge_logins`] reads `user_login`.
pub fn bridge_portals(run: &dyn Run, database: &Path) -> Result<Vec<Portal>, AccountError> {
    let uri = format!("file:{}?immutable=1", uri_path(database));
    let args = [
        "-readonly",
        "-json",
        uri.as_str(),
        "select receiver, id, mxid from portal",
    ];
    let output = match run.run(SQLITE, &args, None, Duration::from_secs(10)) {
        Ok(Ran {
            code: Some(0),
            stdout,
        }) => String::from_utf8_lossy(&stdout).into_owned(),
        _ => return Err(AccountError::BridgeUnreadable),
    };
    if output.trim().is_empty() {
        return Ok(Vec::new());
    }
    let rows: Value = serde_json::from_str(&output).map_err(|_| AccountError::BridgeUnreadable)?;
    let text = |row: &Value, key: &str| {
        row.get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    Ok(rows
        .as_array()
        .ok_or(AccountError::BridgeUnreadable)?
        .iter()
        .map(|row| Portal {
            receiver: text(row, "receiver"),
            id: text(row, "id"),
            mxid: text(row, "mxid"),
        })
        .filter(|portal| !portal.id.is_empty() && portal.mxid.starts_with('!'))
        .collect())
}

/// Adds `matrix_room` (the Matrix room the bridge showed a ChatGPT room in) to each room
/// state: the portal of that ChatGPT room for this login, else the only portal of that room.
/// Agent Hub keyed its on-disk archives by it, so the core keeps reading them.
pub fn attach_matrix_rooms(accounts: &mut [Account], portals: &[Portal]) {
    for account in accounts {
        for (room, state) in account.rooms.iter_mut() {
            let mine: Vec<&Portal> = portals
                .iter()
                .filter(|p| &p.id == room && p.receiver == account.login)
                .collect();
            let any: Vec<&Portal> = portals.iter().filter(|p| &p.id == room).collect();
            let found = match (mine.as_slice(), any.as_slice()) {
                ([one], _) | ([], [one]) => Some(one.mxid.clone()),
                _ => None,
            };
            if let (Some(mxid), Some(fields)) = (found, state.as_object_mut()) {
                fields.insert("matrix_room".into(), json!(mxid));
            }
        }
    }
}

#[cfg(test)]
mod matrix_rooms {
    use super::*;

    #[test]
    fn each_room_gets_the_matrix_room_the_bridge_showed_it_in() {
        let portal = |receiver: &str, id: &str, mxid: &str| Portal {
            receiver: receiver.into(),
            id: id.into(),
            mxid: mxid.into(),
        };
        let account = |login: &str, rooms: &[&str]| Account {
            login: login.into(),
            kind: Kind::Web,
            access_token: "t".into(),
            expires: 0,
            secret: None,
            rooms: rooms
                .iter()
                .map(|r| (r.to_string(), json!({"profile": {}})))
                .collect(),
        };
        let mut accounts = vec![account("L1", &["r1", "r2", "r3"]), account("L2", &["r1"])];
        let portals = [
            portal("L1", "r1", "!one:m"),
            portal("L2", "r1", "!two:m"),
            portal("", "r2", "!only:m"),
            portal("L8", "r3", "!a:m"),
            portal("L9", "r3", "!b:m"),
        ];
        attach_matrix_rooms(&mut accounts, &portals);
        let room = |a: &Account, r: &str| a.rooms[r].get("matrix_room").cloned();
        assert_eq!(room(&accounts[0], "r1"), Some(json!("!one:m")));
        assert_eq!(room(&accounts[1], "r1"), Some(json!("!two:m")));
        assert_eq!(room(&accounts[0], "r2"), Some(json!("!only:m")));
        // Two other logins' portals: no guess.
        assert_eq!(room(&accounts[0], "r3"), None);
    }

    #[test]
    fn portals_are_read_read_only_and_keep_only_matrix_rooms() {
        struct Rows;
        impl Run for Rows {
            fn run(
                &self,
                program: &str,
                args: &[&str],
                _: Option<&str>,
                _: Duration,
            ) -> std::io::Result<Ran> {
                assert_eq!(program, SQLITE);
                assert_eq!(args[0..2], ["-readonly", "-json"]);
                assert!(args[2].starts_with("file:") && args[2].ends_with("?immutable=1"));
                assert_eq!(args[3], "select receiver, id, mxid from portal");
                let rows = json!([{"receiver": "L", "id": "r", "mxid": "!m:x"},
                                  {"receiver": "L", "id": "r2", "mxid": null},
                                  {"receiver": "L", "id": "", "mxid": "!n:x"}]);
                Ok(Ran {
                    code: Some(0),
                    stdout: rows.to_string().into_bytes(),
                })
            }
        }
        let found = bridge_portals(&Rows, Path::new("/tmp/bridge.db")).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].receiver.as_str(), found[0].mxid.as_str()),
            ("L", "!m:x")
        );
    }
}

// Renewal.

/// rustls with ring, the provider the updater installs: reqwest is built without one.
#[allow(deprecated)] // ring lacks post-quantum key exchange; the updater uses it all the same.
pub(crate) fn install_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}

/// The HTTP client every Dot call uses: 30 s timeout, no redirects, proxies from the
/// environment, rustls with ring (as the updater sets it up).
pub fn http_client() -> reqwest::Client {
    install_provider();
    reqwest::Client::builder()
        .timeout(TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default()
}

#[cfg(test)]
pub fn test_client() -> reqwest::Client {
    install_provider();
    reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap()
}

pub(crate) enum ReadFailure {
    TooLarge,
    Transport,
}

/// A response body of at most `limit` bytes.
pub(crate) async fn read_limited(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, ReadFailure> {
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if body.len() + chunk.len() > limit {
                    return Err(ReadFailure::TooLarge);
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => return Ok(body),
            Err(error) => {
                let why = super::chatgpt::why(error);
                crate::base::log::error("dot", &format!("ChatGPT answer could not be read: {why}"));
                return Err(ReadFailure::Transport);
            }
        }
    }
}

/// `application/x-www-form-urlencoded`, or a URL path segment: all but unreserved escaped.
pub fn escape(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| format!("{}={}", escape(key), escape(value)))
        .collect::<Vec<_>>()
        .join("&")
}

pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64)
    })
}

/// Where renewal goes. Tests point all of it at a fake.
#[derive(Clone)]
pub struct Endpoints {
    pub auth: String,
    pub chatgpt: String,
    pub codex_auth: PathBuf,
}

impl Endpoints {
    pub fn live(codex_auth: PathBuf) -> Self {
        Self {
            auth: AUTH_ORIGIN.into(),
            chatgpt: CHATGPT_ORIGIN.into(),
            codex_auth,
        }
    }
}

/// An account's standing, for the status labels the window shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    SignedIn,
    /// Revoked or ended: only a new sign-in helps; nothing retries.
    NeedsSignIn,
    /// A renewal failed for a reason that may pass; the next try waits until `retry_at`.
    RenewalFailing {
        retry_at: i64,
    },
}

impl Status {
    /// The `label` of `/api/status`.
    pub fn label(self) -> &'static str {
        match self {
            Self::SignedIn | Self::RenewalFailing { .. } => "Connected",
            Self::NeedsSignIn => "Sign in",
        }
    }

    /// The `detail` override, when there is one.
    pub fn detail(self) -> Option<&'static str> {
        match self {
            Self::SignedIn => None,
            Self::NeedsSignIn => Some(RENEW_SESSION),
            Self::RenewalFailing { .. } => Some(ATTENTION),
        }
    }
}

/// What a backend-api call needs from a sign-in.
#[derive(Clone)]
pub struct Credentials {
    pub login: String,
    pub access_token: String,
    pub account: String,
    pub user: String,
    pub account_user: String,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("login", &self.login)
            .finish_non_exhaustive()
    }
}

impl Credentials {
    fn of(account: &Account) -> Result<Self, AccountError> {
        let who = identity(&account.access_token).ok_or(AccountError::NeedsSignIn)?;
        Ok(Self {
            login: account.login.clone(),
            access_token: account.access_token.clone(),
            account: who.account,
            user: who.user,
            account_user: who.account_user,
        })
    }
}

struct Data {
    account: Account,
    status: Status,
    /// The last backoff, seconds; 0 after a success.
    wait: i64,
    /// A renewed record Keychain has not taken yet; saving is retried on every use.
    unsaved: bool,
    removed: bool,
}

struct Slot {
    /// Held through a renewal, so a rotating refresh token is spent once.
    renew: tokio::sync::Mutex<()>,
    data: Mutex<Data>,
}

impl Slot {
    fn new(account: Account) -> Self {
        Self {
            renew: tokio::sync::Mutex::new(()),
            data: Mutex::new(Data {
                account,
                status: Status::SignedIn,
                wait: 0,
                unsaved: false,
                removed: false,
            }),
        }
    }
}

enum Fail {
    /// Only a new sign-in helps.
    Stop,
    /// May pass; back off.
    Transient(AccountError),
}

/// The accounts the core has signed in, each renewed by at most one caller at a time.
pub struct Accounts {
    vault: Vault,
    http: reqwest::Client,
    endpoints: Endpoints,
    clock: Clock,
    slots: Mutex<HashMap<String, Arc<Slot>>>,
}

impl Accounts {
    pub fn new(vault: Vault, http: reqwest::Client, endpoints: Endpoints, clock: Clock) -> Self {
        Self {
            vault,
            http,
            endpoints,
            clock,
            slots: Mutex::new(HashMap::new()),
        }
    }

    fn slot(&self, login: &str) -> Result<Arc<Slot>, AccountError> {
        if let Some(slot) = lock(&self.slots).get(login) {
            return Ok(slot.clone());
        }
        let account = self.vault.load(login)?.ok_or(AccountError::NotHere)?;
        Ok(lock(&self.slots)
            .entry(login.into())
            .or_insert_with(|| Arc::new(Slot::new(account)))
            .clone())
    }

    /// Saves a new or re-signed-in account and starts using it.
    pub fn insert(&self, account: Account) -> Result<(), AccountError> {
        self.vault.save(&account)?;
        let mut slots = lock(&self.slots);
        match slots.get(&account.login) {
            Some(slot) => {
                let mut data = lock(&slot.data);
                data.account = account;
                data.status = Status::SignedIn;
                data.wait = 0;
                data.unsaved = false;
            }
            None => {
                slots.insert(account.login.clone(), Arc::new(Slot::new(account)));
            }
        }
        Ok(())
    }

    /// Forgets an account. A renewal already under way does not bring it back.
    pub fn remove(&self, login: &str) {
        if let Some(slot) = lock(&self.slots).remove(login) {
            lock(&slot.data).removed = true;
        }
        self.vault.clear(login);
    }

    pub fn logins(&self) -> Result<Vec<String>, AccountError> {
        self.vault.logins()
    }

    /// A copy of the record (for its room state).
    pub fn account(&self, login: &str) -> Result<Account, AccountError> {
        Ok(lock(&self.slot(login)?.data).account.clone())
    }

    pub fn status(&self, login: &str) -> Result<Status, AccountError> {
        Ok(lock(&self.slot(login)?.data).status)
    }

    /// The attention text for a connected account: renewal failing, or a renewed sign-in
    /// that lives only in memory because Keychain would not take it.
    pub fn attention(&self, login: &str) -> Option<&'static str> {
        let slot = self.slot(login).ok()?;
        let data = lock(&slot.data);
        match data.status {
            Status::RenewalFailing { .. } => Some(ATTENTION),
            Status::SignedIn if data.unsaved => Some(ATTENTION),
            _ => None,
        }
    }

    fn retry_save(&self, slot: &Slot) {
        let pending = {
            let data = lock(&slot.data);
            (data.unsaved && !data.removed).then(|| data.account.clone())
        };
        if let Some(account) = pending {
            if self.vault.save(&account).is_ok() {
                let mut data = lock(&slot.data);
                if data.account == account {
                    data.unsaved = false;
                }
            }
        }
    }

    /// A sign-in fit for a call: renewed first when it has under an hour left.
    pub async fn credentials(&self, login: &str) -> Result<Credentials, AccountError> {
        let slot = self.slot(login)?;
        self.retry_save(&slot);
        let fresh = |data: &Data, now: i64| data.account.expires - now >= RENEW_BEFORE;
        {
            let data = lock(&slot.data);
            match data.status {
                Status::NeedsSignIn => return Err(AccountError::NeedsSignIn),
                _ if fresh(&data, (self.clock)()) => return Credentials::of(&data.account),
                _ => {}
            }
        }
        let _renewing = slot.renew.lock().await;
        let now = (self.clock)();
        {
            let data = lock(&slot.data);
            if data.removed {
                return Err(AccountError::NotHere);
            }
            match data.status {
                Status::NeedsSignIn => return Err(AccountError::NeedsSignIn),
                _ if fresh(&data, now) => return Credentials::of(&data.account),
                Status::RenewalFailing { retry_at } if now < retry_at => {
                    return if data.account.expires > now {
                        Credentials::of(&data.account)
                    } else {
                        Err(AccountError::Failing)
                    };
                }
                _ => {}
            }
        }
        match self.renew(&slot).await {
            Ok(credentials) => Ok(credentials),
            // A token that still works is better than none while renewal backs off.
            Err(
                error @ (AccountError::Network | AccountError::Refused | AccountError::Failing),
            ) => {
                let data = lock(&slot.data);
                if data.account.expires > (self.clock)() && !data.removed {
                    Credentials::of(&data.account)
                } else {
                    Err(error)
                }
            }
            Err(error) => Err(error),
        }
    }

    /// ChatGPT answered 401 to `rejected`: renew, unless another caller already did.
    pub async fn renew_rejected(
        &self,
        login: &str,
        rejected: &str,
    ) -> Result<Credentials, AccountError> {
        let slot = self.slot(login)?;
        let _renewing = slot.renew.lock().await;
        {
            let data = lock(&slot.data);
            if data.removed {
                return Err(AccountError::NotHere);
            }
            match data.status {
                Status::NeedsSignIn => return Err(AccountError::NeedsSignIn),
                _ if data.account.access_token != rejected => {
                    return Credentials::of(&data.account)
                }
                Status::RenewalFailing { retry_at } if (self.clock)() < retry_at => {
                    return Err(AccountError::Failing)
                }
                _ => {}
            }
        }
        self.renew(&slot).await
    }

    /// One renewal. The caller holds `slot.renew`.
    async fn renew(&self, slot: &Slot) -> Result<Credentials, AccountError> {
        let account = lock(&slot.data).account.clone();
        let outcome = match account.kind {
            Kind::Device => self.refresh_device(&account).await,
            Kind::Web => self.refresh_web(&account).await,
            Kind::Mac => self.reread_mac(&account),
        };
        let now = (self.clock)();
        match outcome {
            Ok(fresh) => {
                if lock(&slot.data).removed {
                    return Err(AccountError::NotHere);
                }
                // Saved before it is used: a rotated refresh or session token is now the
                // only one that works.
                let saved = self.vault.save(&fresh).is_ok();
                let mut data = lock(&slot.data);
                if data.removed {
                    let replaced = lock(&self.slots).contains_key(&fresh.login);
                    if saved && !replaced {
                        self.vault.clear(&fresh.login);
                    }
                    return Err(AccountError::NotHere);
                }
                data.account = fresh;
                data.status = Status::SignedIn;
                data.wait = 0;
                data.unsaved = !saved;
                Credentials::of(&data.account)
            }
            Err(Fail::Stop) => {
                lock(&slot.data).status = Status::NeedsSignIn;
                Err(AccountError::NeedsSignIn)
            }
            Err(Fail::Transient(error)) => {
                let mut data = lock(&slot.data);
                data.wait = if data.wait > 0 {
                    (data.wait * 2).min(BACKOFF_MOST)
                } else {
                    BACKOFF_FIRST
                };
                data.status = Status::RenewalFailing {
                    retry_at: now + data.wait,
                };
                Err(error)
            }
        }
    }

    /// Status and JSON object of an answer; `Network` when it never arrived.
    async fn answer(
        sent: reqwest::Result<reqwest::Response>,
    ) -> Result<(u16, Vec<String>, Map<String, Value>), Fail> {
        let response = sent.map_err(|_| Fail::Transient(AccountError::Network))?;
        let status = response.status().as_u16();
        let cookies = response
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok().map(String::from))
            .collect();
        let body = match read_limited(response, 1 << 20).await {
            Ok(body) => body,
            Err(ReadFailure::Transport) => return Err(Fail::Transient(AccountError::Network)),
            Err(ReadFailure::TooLarge) => Vec::new(),
        };
        let answer = match serde_json::from_slice(&body) {
            Ok(Value::Object(answer)) => answer,
            _ => Map::new(),
        };
        Ok((status, cookies, answer))
    }

    /// `CodexOAuth.refresh`: a refresh-token grant at auth.openai.com.
    async fn refresh_device(&self, account: &Account) -> Result<Account, Fail> {
        let Some(refresh) = account.secret.clone() else {
            return Err(Fail::Stop);
        };
        let sent = self
            .http
            .post(format!("{}/oauth/token", self.endpoints.auth))
            .header(reqwest::header::USER_AGENT, SAFARI)
            .header(reqwest::header::ACCEPT, "application/json")
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", &refresh),
                ("client_id", CLIENT_ID),
            ]))
            .send()
            .await;
        let (status, _, answer) = Self::answer(sent).await?;
        let code = match answer.get("error") {
            Some(Value::Object(error)) => error
                .get("code")
                .or(error.get("type"))
                .and_then(Value::as_str)
                .unwrap_or(""),
            Some(Value::String(code)) => code,
            _ => "",
        };
        if status == 401 || (status == 400 && REVOKED_CODES.contains(&code)) {
            return Err(Fail::Stop);
        }
        if status >= 500 || status == 429 {
            return Err(Fail::Transient(AccountError::Network));
        }
        let access = answer
            .get("access_token")
            .and_then(Value::as_str)
            .unwrap_or("");
        let Some(login) = login_id(access).filter(|_| status == 200) else {
            return Err(Fail::Transient(AccountError::Refused));
        };
        if login != account.login {
            return Err(Fail::Stop);
        }
        // OpenAI may answer without a new refresh token; the old one still holds then.
        let rotated = answer
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(String::from)
            .unwrap_or(refresh);
        account
            .renewed(access, Some(rotated))
            .ok_or(Fail::Transient(AccountError::Refused))
    }

    /// The website session: `GET /api/auth/session` with the session cookie answers a fresh
    /// access token, and may rotate the session token (in the body or in `Set-Cookie`).
    async fn refresh_web(&self, account: &Account) -> Result<Account, Fail> {
        let Some(session) = account.secret.clone() else {
            return Err(Fail::Stop);
        };
        if !cookie_safe(&session) {
            return Err(Fail::Stop);
        }
        let sent = self
            .http
            .get(format!("{}/api/auth/session", self.endpoints.chatgpt))
            .header(
                reqwest::header::COOKIE,
                format!("{SESSION_COOKIE}={session}"),
            )
            .header(reqwest::header::USER_AGENT, SAFARI)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await;
        let (status, cookies, answer) = Self::answer(sent).await?;
        if status >= 500 || status == 429 {
            return Err(Fail::Transient(AccountError::Network));
        }
        if status != 200 {
            return Err(Fail::Transient(AccountError::Refused));
        }
        if answer.get("error").is_some_and(|error| !error.is_null()) {
            return Err(Fail::Stop);
        }
        let Some(access) = answer
            .get("accessToken")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        else {
            return Err(Fail::Stop);
        };
        let Some(login) = login_id(access) else {
            return Err(Fail::Transient(AccountError::Refused));
        };
        if login != account.login {
            return Err(Fail::Stop);
        }
        let rotated = answer
            .get("sessionToken")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(String::from)
            .or_else(|| cookie_session(&cookies))
            .filter(|t| cookie_safe(t))
            .unwrap_or(session);
        account
            .renewed(access, Some(rotated))
            .ok_or(Fail::Transient(AccountError::Refused))
    }

    /// A Mac sign-in renews only when Codex has written a newer token for the same account.
    fn reread_mac(&self, account: &Account) -> Result<Account, Fail> {
        let Some(found) = read_local(&self.endpoints.codex_auth, (self.clock)()) else {
            return Err(Fail::Transient(AccountError::Failing));
        };
        if found.login != account.login {
            return Err(Fail::Stop);
        }
        if found.expires <= account.expires {
            return Err(Fail::Transient(AccountError::Failing));
        }
        account
            .renewed(&found.access_token, None)
            .ok_or(Fail::Transient(AccountError::Failing))
    }
}

// Codex's device-code sign-in (`CodexOAuth.device_start`, `device_poll`, `exchange`).

pub const DEVICE_PAGE: &str = "https://auth.openai.com/codex/device";
pub const DEVICE_REDIRECT: &str = "https://auth.openai.com/deviceauth/callback";
pub const DEVICE_OFF: &str =
    "Turn on device code sign-in for Codex in ChatGPT security settings, or sign in another way.";

/// A code OpenAI handed out for the person to approve on its device page.
#[derive(Clone)]
pub struct DeviceCode {
    pub device_auth_id: String,
    pub user_code: String,
    /// Seconds between polls.
    pub interval: u64,
}

/// What OpenAI answers once the person approved the code.
pub struct Grant {
    code: String,
    verifier: String,
}

fn field<'a>(answer: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    answer
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

/// `max(1, int(answer.get('interval') or 5))`, with 5 for anything `int` refuses.
fn interval(value: Option<&Value>) -> u64 {
    match value {
        Some(Value::Number(n)) => match n.as_f64() {
            Some(f) if f != 0.0 => (f.trunc() as i64).max(1) as u64,
            _ => 5,
        },
        Some(Value::String(text)) if !text.is_empty() => text
            .trim()
            .parse::<i64>()
            .map_or(5, |found| found.max(1) as u64),
        Some(Value::Bool(true)) => 1,
        _ => 5,
    }
}

impl Accounts {
    /// The clock the accounts use, Unix seconds.
    pub fn now(&self) -> i64 {
        (self.clock)()
    }

    /// Codex's `auth.json` on this Mac.
    pub fn codex_auth(&self) -> &Path {
        &self.endpoints.codex_auth
    }

    async fn post_auth(
        &self,
        path: &str,
        body: &Value,
    ) -> Result<(u16, Map<String, Value>), &'static str> {
        let sent = self
            .http
            .post(format!("{}{path}", self.endpoints.auth))
            .header(reqwest::header::USER_AGENT, SAFARI)
            .header(reqwest::header::ACCEPT, "application/json")
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .await;
        let (status, _, answer) = Self::answer(sent).await.map_err(|_| NETWORK)?;
        Ok((status, answer))
    }

    /// `device_start`: a new code for the person to approve.
    pub async fn device_start(&self) -> Result<DeviceCode, &'static str> {
        let (status, answer) = self
            .post_auth(
                "/api/accounts/deviceauth/usercode",
                &json!({ "client_id": CLIENT_ID }),
            )
            .await?;
        if status >= 500 {
            return Err(NETWORK);
        }
        let code = field(&answer, "user_code").or_else(|| field(&answer, "usercode"));
        let (Some(code), Some(id), 200) = (code, field(&answer, "device_auth_id"), status) else {
            return Err(DEVICE_OFF);
        };
        Ok(DeviceCode {
            device_auth_id: id.into(),
            user_code: code.into(),
            interval: interval(answer.get("interval")),
        })
    }

    /// `device_poll`: the grant once the person approved, or None while still waiting.
    pub async fn device_poll(&self, code: &DeviceCode) -> Result<Option<Grant>, &'static str> {
        let body = json!({"device_auth_id": code.device_auth_id, "user_code": code.user_code});
        let (status, answer) = self
            .post_auth("/api/accounts/deviceauth/token", &body)
            .await?;
        if status == 403 || status == 404 {
            return Ok(None);
        }
        if status >= 500 {
            return Err(NETWORK);
        }
        match (
            status,
            field(&answer, "authorization_code"),
            field(&answer, "code_verifier"),
        ) {
            (200, Some(code), Some(verifier)) => Ok(Some(Grant {
                code: code.into(),
                verifier: verifier.into(),
            })),
            _ => Err(REFUSED),
        }
    }

    /// `exchange`: the grant for tokens, as a device account (not saved yet).
    pub async fn exchange(&self, grant: &Grant) -> Result<Account, &'static str> {
        let sent = self
            .http
            .post(format!("{}/oauth/token", self.endpoints.auth))
            .header(reqwest::header::USER_AGENT, SAFARI)
            .header(reqwest::header::ACCEPT, "application/json")
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(form(&[
                ("grant_type", "authorization_code"),
                ("code", &grant.code),
                ("redirect_uri", DEVICE_REDIRECT),
                ("client_id", CLIENT_ID),
                ("code_verifier", &grant.verifier),
            ]))
            .send()
            .await;
        let (status, _, answer) = Self::answer(sent).await.map_err(|_| NETWORK)?;
        let code = match answer.get("error") {
            Some(Value::Object(error)) => error
                .get("code")
                .filter(|c| c.as_str().is_some_and(|c| !c.is_empty()))
                .or(error.get("type"))
                .and_then(Value::as_str)
                .unwrap_or(""),
            Some(Value::String(code)) => code,
            _ => "",
        };
        if status == 401 || (status == 400 && REVOKED_CODES.contains(&code)) {
            return Err(ENDED);
        }
        if status >= 500 || status == 429 {
            return Err(NETWORK);
        }
        let access = field(&answer, "access_token").unwrap_or("");
        if status != 200 || login_id(access).is_none() {
            return Err(REFUSED);
        }
        let refresh = field(&answer, "refresh_token").ok_or(REFUSED)?;
        Account::new(Kind::Device, access, Some(refresh.into())).ok_or(REFUSED)
    }
}

/// A token that can stand as a cookie value as it is.
fn cookie_safe(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b';' | b',' | b'"' | b'\\'))
}

/// The session token a `Set-Cookie` list carries: the whole cookie, or else its `.0`, `.1`, ...
/// chunks joined in order. Cleared (empty or `Max-Age=0`) cookies are ignored.
fn cookie_session(headers: &[String]) -> Option<String> {
    let mut whole = None;
    let mut chunks: BTreeMap<u32, String> = BTreeMap::new();
    for header in headers {
        let mut attributes = header.split(';');
        let Some((name, value)) = attributes.next().and_then(|pair| pair.split_once('=')) else {
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        let cleared = attributes.any(|attribute| {
            attribute
                .trim()
                .to_ascii_lowercase()
                .replace(' ', "")
                .starts_with("max-age=0")
        });
        if value.is_empty() || cleared {
            continue;
        }
        if name == SESSION_COOKIE {
            whole = Some(value.to_string());
        } else if let Some(index) = name
            .strip_prefix(SESSION_COOKIE)
            .and_then(|rest| rest.strip_prefix('.'))
            .and_then(|index| index.parse::<u32>().ok())
        {
            chunks.insert(index, value.to_string());
        }
    }
    if whole.is_some() {
        return whole;
    }
    let contiguous = chunks
        .keys()
        .enumerate()
        .all(|(at, index)| at as u32 == *index);
    (!chunks.is_empty() && contiguous).then(|| chunks.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dot::fake::{dead_origin, join, token, BrokenSecrets, Fake, MemorySecrets, Reply};
    use std::sync::atomic::{AtomicI64, Ordering};

    const NOW: i64 = 1_800_000_000;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn clock(at: &Arc<AtomicI64>) -> Clock {
        let at = at.clone();
        Arc::new(move || at.load(Ordering::SeqCst))
    }

    struct Setup {
        accounts: Accounts,
        secrets: Arc<MemorySecrets>,
        now: Arc<AtomicI64>,
    }

    fn setup(origin: &str, codex_auth: PathBuf) -> Setup {
        let secrets = Arc::new(MemorySecrets::default());
        let now = Arc::new(AtomicI64::new(NOW));
        let endpoints = Endpoints {
            auth: origin.into(),
            chatgpt: origin.into(),
            codex_auth,
        };
        let accounts = Accounts::new(
            Vault::new(secrets.clone()),
            test_client(),
            endpoints,
            clock(&now),
        );
        Setup {
            accounts,
            secrets,
            now,
        }
    }

    fn saved(setup: &Setup, login: &str) -> Account {
        Vault::new(setup.secrets.clone())
            .load(login)
            .unwrap()
            .unwrap()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("clovy-dot-{name}-{}", random_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Every token and secret the renewal tests use, to look for in error text.
    fn assert_no_secret(text: &str) {
        for secret in ["sig-", "refresh-", "session-", "eyJ"] {
            assert!(!text.contains(secret), "{text}");
        }
    }

    #[test]
    fn login_id_matches_the_bridge() {
        let expected: String = Sha256::digest(b"A\0U")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(login_id(&token("A", "U", NOW, "a")), Some(expected));
        assert_eq!(login_id("junk"), None);
        assert_eq!(login_id(""), None);
        assert_eq!(login_id("a.b.c"), None);
        let who = identity(&token("A", "U", NOW, "a")).unwrap();
        assert_eq!(
            (who.account.as_str(), who.user.as_str(), who.expires),
            ("A", "U", NOW)
        );
        assert_eq!(who.account_user, "U__A");
    }

    #[test]
    fn records_round_trip_through_json_and_hide_tokens_in_debug() {
        let mut account = Account::new(
            Kind::Web,
            &token("A", "U", NOW, "x"),
            Some("session-1".into()),
        )
        .unwrap();
        account.rooms.insert(
            "room-1".into(),
            json!({"dot_member": "d", "profile": {"id": "p"}}),
        );
        assert_eq!(
            Account::from_json(&account.to_json()),
            Some(account.clone())
        );
        assert_no_secret(&format!("{account:?}"));
        assert_no_secret(&format!("{:?}", Credentials::of(&account).unwrap()));
    }

    /// A stand-in for `/usr/bin/security` with a real item store behind it.
    #[derive(Default)]
    struct FakeSecurity {
        items: Mutex<HashMap<(String, String), String>>,
        calls: Mutex<Vec<(Vec<String>, Option<String>)>>,
        fail_reads: Mutex<bool>,
    }

    fn flag(args: &[&str], name: &str) -> String {
        let at = args.iter().position(|a| *a == name).unwrap();
        args[at + 1].to_string()
    }

    impl Run for FakeSecurity {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            stdin: Option<&str>,
            _: Duration,
        ) -> std::io::Result<Ran> {
            assert_eq!(program, SECURITY);
            self.calls.lock().unwrap().push((
                args.iter().map(|a| a.to_string()).collect(),
                stdin.map(String::from),
            ));
            let done = |code, stdout: &str| {
                Ok(Ran {
                    code: Some(code),
                    stdout: stdout.as_bytes().to_vec(),
                })
            };
            let mut items = self.items.lock().unwrap();
            match args[0] {
                "-i" => {
                    let line = stdin.unwrap();
                    assert!(line.len() < LINE_LIMIT);
                    let words: Vec<&str> = line.split_whitespace().collect();
                    assert_eq!(&words[..2], ["add-generic-password", "-U"]);
                    items.insert((flag(&words, "-s"), flag(&words, "-a")), flag(&words, "-w"));
                    done(0, "")
                }
                "find-generic-password" => {
                    if *self.fail_reads.lock().unwrap() {
                        return done(51, "");
                    }
                    match items.get(&(flag(args, "-s"), flag(args, "-a"))) {
                        Some(value) => done(0, &format!("{value}\n")),
                        None => done(NOT_FOUND, ""),
                    }
                }
                "delete-generic-password" => {
                    let gone = items.remove(&(flag(args, "-s"), flag(args, "-a")));
                    done(if gone.is_some() { 0 } else { NOT_FOUND }, "")
                }
                other => panic!("unexpected security command {other}"),
            }
        }
    }

    #[test]
    fn keychain_keeps_values_on_stdin_one_item_per_login() {
        let security = Arc::new(FakeSecurity::default());
        let keychain = Keychain::new(security.clone(), SERVICE);
        let vault = Vault::new(Arc::new(Keychain::new(security.clone(), SERVICE)));
        let account = Account::new(
            Kind::Device,
            &token("A", "U", NOW, "k"),
            Some("refresh-1".into()),
        )
        .unwrap();
        vault.save(&account).unwrap();
        assert_eq!(vault.load(&account.login).unwrap(), Some(account.clone()));
        assert_eq!(vault.logins().unwrap(), vec![account.login.clone()]);
        for (args, _) in security.calls.lock().unwrap().iter() {
            assert_no_secret(&args.join(" "));
            assert!(!args.iter().any(|a| a.contains("sig-k")));
        }
        let stored = security
            .items
            .lock()
            .unwrap()
            .get(&(SERVICE.to_string(), account.login.clone()))
            .cloned()
            .unwrap();
        assert_eq!(
            Account::from_json(&decode(&stored).unwrap()),
            Some(account.clone())
        );
        // Exit 44 is "no item"; any other failure is "could not read".
        assert_eq!(keychain.read(&"f".repeat(64)).unwrap(), None);
        *security.fail_reads.lock().unwrap() = true;
        assert_eq!(vault.load(&account.login), Err(AccountError::KeychainRead));
        *security.fail_reads.lock().unwrap() = false;
        vault.clear(&account.login);
        assert_eq!(vault.load(&account.login).unwrap(), None);
        assert!(vault.logins().unwrap().is_empty());
        vault.clear(&account.login); // a missing item is fine
                                     // A value that could break the command line is refused.
        assert_eq!(keychain.write("a b", "x"), Err(AccountError::Keychain));
        assert_eq!(keychain.write("ok", "x y"), Err(AccountError::Keychain));
    }

    #[test]
    fn keychain_splits_a_record_too_long_for_one_line() {
        let security = Arc::new(FakeSecurity::default());
        let vault = Vault::new(Arc::new(Keychain::new(security.clone(), SERVICE)));
        let long = format!("session-{}", "s".repeat(6000));
        let account = Account::new(Kind::Web, &token("A", "U", NOW, "l"), Some(long)).unwrap();
        vault.save(&account).unwrap();
        assert_eq!(vault.load(&account.login).unwrap(), Some(account.clone()));
        let count = |security: &FakeSecurity| security.items.lock().unwrap().len();
        // index + head + 4 parts
        assert!(count(&security) >= 5, "{}", count(&security));
        let short = Account {
            secret: Some("session-2".into()),
            ..account.clone()
        };
        vault.save(&short).unwrap();
        assert_eq!(vault.load(&account.login).unwrap(), Some(short));
        assert_eq!(count(&security), 2, "stale parts are deleted");
        vault.save(&account).unwrap();
        vault.clear(&account.login);
        assert_eq!(count(&security), 1, "only the index is left");
    }

    #[test]
    fn the_file_fallback_round_trips_with_mode_0600() {
        let dir = scratch("file");
        let path = dir.join("dot").join("core-accounts.json");
        let vault = Vault::new(Arc::new(FileSecrets::new(path.clone())));
        let account = Account::new(
            Kind::Device,
            &token("A", "U", NOW, "f"),
            Some("refresh-f".into()),
        )
        .unwrap();
        vault.save(&account).unwrap();
        assert_eq!(vault.load(&account.login).unwrap(), Some(account.clone()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        vault.clear(&account.login);
        assert_eq!(vault.load(&account.login).unwrap(), None);
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(vault.load(&account.login).unwrap(), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_memory_fake_round_trips() {
        let secrets = Arc::new(MemorySecrets::default());
        let vault = Vault::new(secrets.clone());
        let one = Account::new(Kind::Mac, &token("A", "U", NOW, "m1"), None).unwrap();
        let two = Account::new(
            Kind::Web,
            &token("B", "V", NOW, "m2"),
            Some("session-m".into()),
        )
        .unwrap();
        vault.save(&one).unwrap();
        vault.save(&two).unwrap();
        vault.save(&one).unwrap();
        assert_eq!(
            vault.logins().unwrap(),
            vec![one.login.clone(), two.login.clone()]
        );
        assert_eq!(vault.load(&two.login).unwrap(), Some(two));
        // A record saved under another login is not taken for this one.
        secrets
            .0
            .lock()
            .unwrap()
            .insert("0".repeat(64), encode(&one.to_json()));
        assert_eq!(vault.load(&"0".repeat(64)).unwrap(), None);
    }

    /// `sqlite3 -json` output shaped like the bridge's table.
    fn bridge_output() -> (String, [String; 4]) {
        let device = token("acct-d", "user-d", NOW + 864_000, "d");
        let mac = token("acct-m", "user-m", NOW + 864_000, "m");
        let web = token("acct-w", "user-w", NOW - 60, "w");
        let other = token("acct-o", "user-o", NOW, "o");
        let rooms = json!({
            "room-1": {
                "profile": {"id": "dot-1", "display_name": "Dot", "messaging_room_id": "room-1",
                            "active_root_thread_id": "t", "status": "x"},
                "dot_member": "dot-user", "human_member": "user-w", "linked": "2026-12-01T10:00:00Z",
                "baseline": "msg-0", "other": 1
            },
            "broken": "no profile"
        });
        let meta = |access: &str, session: &str| {
            json!({"credentials": {"access_token": access, "session_token": session}, "rooms": rooms})
                .to_string()
        };
        let rows = json!([
            {"id": login_id(&device).unwrap(), "metadata": meta(&device, "session-d")},
            {"id": login_id(&mac).unwrap(), "metadata": meta(&mac, "session-m")},
            {"id": login_id(&web).unwrap(), "metadata": meta(&web, "session-w")},
            {"id": "wrong-id", "metadata": meta(&other, "session-o")},
            {"id": "no-metadata", "metadata": null},
            {"id": "junk", "metadata": "not json"},
        ]);
        (rows.to_string(), [device, mac, web, other])
    }

    #[test]
    fn import_reads_the_bridges_logins_links_and_old_keychain() {
        let (output, [device, mac, web, _]) = bridge_output();
        let logins = parse_bridge_logins(&output).unwrap();
        assert_eq!(logins.len(), 6);
        assert_eq!(parse_bridge_logins("").unwrap().len(), 0);
        assert_eq!(
            parse_bridge_logins("{").unwrap_err(),
            AccountError::BridgeUnreadable
        );
        let (d, m, w) = (
            login_id(&device).unwrap(),
            login_id(&mac).unwrap(),
            login_id(&web).unwrap(),
        );
        let dir = scratch("links");
        let links_path = dir.join("links.json");
        std::fs::write(
            &links_path,
            json!({&d: {"source": "device", "linkedAt": 1}, &m: {"source": "mac", "linkedAt": 2},
                   "x": {"source": "carrier"}, "y": 3})
            .to_string(),
        )
        .unwrap();
        let links = read_links(&links_path);
        assert_eq!(links.len(), 2);
        assert!(read_links(&dir.join("missing.json")).is_empty());
        let old = MemorySecrets::default();
        old.write(&d, &encode(&json!({"refresh_token": "refresh-d"})))
            .unwrap();
        let found = import(&logins, &links, &old);
        let kinds: Vec<(Kind, Option<&str>)> = found
            .accounts
            .iter()
            .map(|a| (a.kind, a.secret.as_deref()))
            .collect();
        assert_eq!(
            kinds,
            vec![
                (Kind::Device, Some("refresh-d")),
                (Kind::Mac, None),
                (Kind::Web, Some("session-w")),
            ]
        );
        assert_eq!(found.accounts[2].login, w);
        assert_eq!(found.accounts[2].access_token, web);
        assert_eq!(found.skipped, vec!["wrong-id", "no-metadata", "junk"]);
        let room = &found.accounts[2].rooms["room-1"];
        assert_eq!(
            room,
            &json!({"profile": {"id": "dot-1", "messaging_room_id": "room-1"},
                    "dot_member": "dot-user", "human_member": "user-w",
                    "linked": "2026-12-01T10:00:00Z", "baseline": "msg-0"})
        );
        assert_eq!(found.accounts[2].rooms.len(), 1);
        // A device link whose Keychain item is gone renews with the session token instead.
        let found = import(&logins, &links, &MemorySecrets::default());
        assert_eq!(found.accounts[0].kind, Kind::Web);
        assert_eq!(found.accounts[0].secret.as_deref(), Some("session-d"));
        assert_no_secret(&format!("{found:?} {logins:?}"));
        let _ = std::fs::remove_dir_all(dir);
    }

    struct FakeSqlite(String, Mutex<Vec<Vec<String>>>);

    impl Run for FakeSqlite {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            stdin: Option<&str>,
            _: Duration,
        ) -> std::io::Result<Ran> {
            assert_eq!(program, SQLITE);
            assert!(stdin.is_none());
            self.1
                .lock()
                .unwrap()
                .push(args.iter().map(|a| a.to_string()).collect());
            Ok(Ran {
                code: Some(0),
                stdout: self.0.clone().into_bytes(),
            })
        }
    }

    #[test]
    fn bridge_logins_runs_sqlite3_read_only_and_immutable() {
        let (output, _) = bridge_output();
        let sqlite = FakeSqlite(output, Mutex::new(Vec::new()));
        let path = Path::new("/Users/x/Library/Application Support/Mossline/dot/bridge.db");
        assert_eq!(bridge_logins(&sqlite, path).unwrap().len(), 6);
        assert_eq!(
            sqlite.1.lock().unwrap()[0],
            vec![
                "-readonly",
                "-json",
                "file:/Users/x/Library/Application%20Support/Mossline/dot/bridge.db?immutable=1",
                "select id, metadata from user_login",
            ]
        );
    }

    fn device(setup: &Setup, expires: i64) -> Account {
        let account = Account::new(
            Kind::Device,
            &token("A", "U", expires, "old"),
            Some("refresh-old".into()),
        )
        .unwrap();
        setup.accounts.insert(account.clone()).unwrap();
        account
    }

    #[test]
    fn a_fresh_token_is_used_without_renewing() {
        let fake = Fake::queue(vec![]);
        let setup = setup(&fake.origin, PathBuf::new());
        let account = device(&setup, NOW + 7200);
        let rt = runtime();
        let got = rt
            .block_on(setup.accounts.credentials(&account.login))
            .unwrap();
        assert_eq!(got.access_token, account.access_token);
        assert_eq!((got.account.as_str(), got.user.as_str()), ("A", "U"));
        assert!(fake.seen().is_empty());
    }

    #[test]
    fn device_renewal_saves_a_rotated_refresh_token_before_using_it() {
        let fresh = token("A", "U", NOW + 36_000, "new");
        let fake = Fake::queue(vec![Reply::json(
            200,
            json!({"access_token": fresh, "refresh_token": "refresh-new"}),
        )]);
        let setup = setup(&fake.origin, PathBuf::new());
        let account = device(&setup, NOW + 600);
        let got = runtime()
            .block_on(setup.accounts.credentials(&account.login))
            .unwrap();
        assert_eq!(got.access_token, fresh);
        let stored = saved(&setup, &account.login);
        assert_eq!(stored.secret.as_deref(), Some("refresh-new"));
        assert_eq!(stored.access_token, fresh);
        assert_eq!(stored.expires, NOW + 36_000);
        let seen = fake.seen();
        assert_eq!(seen.len(), 1);
        assert_eq!(
            (seen[0].method.as_str(), seen[0].path()),
            ("POST", "/oauth/token")
        );
        assert_eq!(
            seen[0].body,
            format!("grant_type=refresh_token&refresh_token=refresh-old&client_id={CLIENT_ID}")
        );
        assert_eq!(
            seen[0].header("content-type"),
            Some("application/x-www-form-urlencoded")
        );
        assert_eq!(seen[0].header("accept"), Some("application/json"));
        assert_eq!(seen[0].header("user-agent"), Some(SAFARI));
        assert_eq!(setup.accounts.status(&account.login), Ok(Status::SignedIn));
    }

    #[test]
    fn device_renewal_keeps_an_unrotated_refresh_token() {
        let fresh = token("A", "U", NOW + 36_000, "new");
        let fake = Fake::queue(vec![Reply::json(200, json!({"access_token": fresh}))]);
        let setup = setup(&fake.origin, PathBuf::new());
        let account = device(&setup, NOW + 600);
        runtime()
            .block_on(setup.accounts.credentials(&account.login))
            .unwrap();
        let stored = saved(&setup, &account.login);
        assert_eq!(stored.secret.as_deref(), Some("refresh-old"));
        assert_eq!(stored.access_token, fresh);
    }

    #[test]
    fn invalid_grant_needs_a_new_sign_in_and_stops_trying() {
        let fake = Fake::queue(vec![Reply::json(
            400,
            json!({"error": "invalid_grant", "error_description": "refresh-old reused"}),
        )]);
        let setup = setup(&fake.origin, PathBuf::new());
        let account = device(&setup, NOW - 10);
        let rt = runtime();
        let error = rt
            .block_on(setup.accounts.credentials(&account.login))
            .unwrap_err();
        assert_eq!(error, AccountError::NeedsSignIn);
        assert_eq!(error.to_string(), ENDED);
        assert_eq!(
            setup.accounts.status(&account.login),
            Ok(Status::NeedsSignIn)
        );
        assert_eq!(Status::NeedsSignIn.label(), "Sign in");
        assert_eq!(
            rt.block_on(setup.accounts.credentials(&account.login))
                .unwrap_err(),
            AccountError::NeedsSignIn
        );
        assert_eq!(fake.seen().len(), 1, "no second try");
        // Another account's token is refused the same way.
        let other = token("B", "V", NOW + 36_000, "b");
        let fake = Fake::queue(vec![Reply::json(200, json!({"access_token": other}))]);
        let setup = self::setup(&fake.origin, PathBuf::new());
        let account = device(&setup, NOW - 10);
        assert_eq!(
            rt.block_on(setup.accounts.credentials(&account.login))
                .unwrap_err(),
            AccountError::NeedsSignIn
        );
    }

    #[test]
    fn a_transient_failure_backs_off_from_five_minutes_to_an_hour() {
        let setup = setup(&dead_origin(), PathBuf::new());
        let account = device(&setup, NOW - 10);
        let rt = runtime();
        let mut waits = Vec::new();
        for _ in 0..6 {
            let error = rt
                .block_on(setup.accounts.credentials(&account.login))
                .unwrap_err();
            assert_eq!(error, AccountError::Network);
            let now = setup.now.load(Ordering::SeqCst);
            let Ok(Status::RenewalFailing { retry_at }) = setup.accounts.status(&account.login)
            else {
                panic!("not backing off");
            };
            waits.push(retry_at - now);
            // While backing off, nothing is tried and the expired token is not handed out.
            assert_eq!(
                rt.block_on(setup.accounts.credentials(&account.login))
                    .unwrap_err(),
                AccountError::Failing
            );
            setup.now.store(retry_at, Ordering::SeqCst);
        }
        assert_eq!(waits, vec![300, 600, 1200, 2400, 3600, 3600]);
        assert_eq!(setup.accounts.attention(&account.login), Some(ATTENTION));
        assert_eq!(
            setup.accounts.status(&account.login).unwrap().label(),
            "Connected"
        );
    }

    #[test]
    fn a_failed_renewal_still_hands_out_a_token_that_works() {
        let fake = Fake::queue(vec![Reply::json(503, json!({}))]);
        let setup = setup(&fake.origin, PathBuf::new());
        let account = device(&setup, NOW + 600);
        let got = runtime()
            .block_on(setup.accounts.credentials(&account.login))
            .unwrap();
        assert_eq!(got.access_token, account.access_token);
        assert!(matches!(
            setup.accounts.status(&account.login),
            Ok(Status::RenewalFailing { .. })
        ));
    }

    #[test]
    fn two_callers_spend_a_rotating_refresh_token_once() {
        let fresh = token("A", "U", NOW + 36_000, "new");
        let fake = Fake::queue(vec![Reply::json(
            200,
            json!({"access_token": fresh, "refresh_token": "refresh-new"}),
        )]);
        let setup = setup(&fake.origin, PathBuf::new());
        let account = device(&setup, NOW + 60);
        let (one, two) = runtime().block_on(async {
            join(
                setup.accounts.credentials(&account.login),
                setup.accounts.credentials(&account.login),
            )
            .await
        });
        assert_eq!(one.unwrap().access_token, fresh);
        assert_eq!(two.unwrap().access_token, fresh);
        assert_eq!(fake.seen().len(), 1);
    }

    #[test]
    fn a_401_renews_once_even_for_two_callers() {
        let fresh = token("A", "U", NOW + 36_000, "new");
        let fake = Fake::queue(vec![Reply::json(200, json!({"access_token": fresh}))]);
        let setup = setup(&fake.origin, PathBuf::new());
        let account = device(&setup, NOW + 36_000);
        let rt = runtime();
        let got = rt
            .block_on(
                setup
                    .accounts
                    .renew_rejected(&account.login, &account.access_token),
            )
            .unwrap();
        assert_eq!(got.access_token, fresh);
        // A caller that was turned away with the old token gets the new one, unrenewed.
        let again = rt
            .block_on(
                setup
                    .accounts
                    .renew_rejected(&account.login, &account.access_token),
            )
            .unwrap();
        assert_eq!(again.access_token, fresh);
        assert_eq!(fake.seen().len(), 1);
    }

    #[test]
    fn a_renewal_keychain_will_not_take_is_kept_in_memory_with_attention() {
        let fresh = token("A", "U", NOW + 36_000, "new");
        let fake = Fake::queue(vec![Reply::json(
            200,
            json!({"access_token": fresh, "refresh_token": "refresh-new"}),
        )]);
        let accounts = Accounts::new(
            Vault::new(Arc::new(MemorySecrets::default())),
            test_client(),
            Endpoints {
                auth: fake.origin.clone(),
                chatgpt: fake.origin.clone(),
                codex_auth: PathBuf::new(),
            },
            Arc::new(|| NOW),
        );
        let account = Account::new(
            Kind::Device,
            &token("A", "U", NOW + 60, "old"),
            Some("refresh-old".into()),
        )
        .unwrap();
        accounts.insert(account.clone()).unwrap();
        // Swap in a store that refuses writes, as a locked Keychain would.
        let broken = Accounts {
            vault: Vault::new(Arc::new(BrokenSecrets)),
            ..accounts
        };
        let got = runtime()
            .block_on(broken.credentials(&account.login))
            .unwrap();
        assert_eq!(got.access_token, fresh);
        assert_eq!(broken.attention(&account.login), Some(ATTENTION));
        assert_eq!(
            broken.account(&account.login).unwrap().secret.as_deref(),
            Some("refresh-new")
        );
    }

    #[test]
    fn removing_an_account_mid_renewal_does_not_bring_it_back() {
        let fresh = token("A", "U", NOW + 36_000, "new");
        let fake = Fake::new(move |_| {
            std::thread::sleep(Duration::from_millis(300));
            Reply::json(200, json!({"access_token": fresh}))
        });
        let setup = setup(&fake.origin, PathBuf::new());
        let account = device(&setup, NOW - 10);
        let rt = runtime();
        let result = rt.block_on(async {
            let renewing = setup.accounts.credentials(&account.login);
            let removing = async {
                tokio::task::yield_now().await;
                setup.accounts.remove(&account.login);
            };
            join(renewing, removing).await.0
        });
        assert_eq!(result.unwrap_err(), AccountError::NotHere);
        assert_eq!(
            Vault::new(setup.secrets.clone()).load(&account.login),
            Ok(None)
        );
        assert!(setup.accounts.logins().unwrap().is_empty());
    }

    fn web(setup: &Setup, expires: i64) -> Account {
        let account = Account::new(
            Kind::Web,
            &token("A", "U", expires, "old"),
            Some("session-old".into()),
        )
        .unwrap();
        setup.accounts.insert(account.clone()).unwrap();
        account
    }

    #[test]
    fn web_renewal_reads_the_session_and_saves_its_rotated_token() {
        let fresh = token("A", "U", NOW + 36_000, "new");
        let fake = Fake::queue(vec![Reply::json(
            200,
            json!({"accessToken": fresh, "sessionToken": "session-new", "user": {}}),
        )
        .header(
            "Set-Cookie",
            &format!("{SESSION_COOKIE}=session-cookie; Path=/; Secure"),
        )]);
        let setup = setup(&fake.origin, PathBuf::new());
        let account = web(&setup, NOW - 10);
        let got = runtime()
            .block_on(setup.accounts.credentials(&account.login))
            .unwrap();
        assert_eq!(got.access_token, fresh);
        let stored = saved(&setup, &account.login);
        assert_eq!(stored.secret.as_deref(), Some("session-new"), "body first");
        let seen = &fake.seen()[0];
        assert_eq!(
            (seen.method.as_str(), seen.path()),
            ("GET", "/api/auth/session")
        );
        assert_eq!(
            seen.header("cookie"),
            Some(format!("{SESSION_COOKIE}=session-old").as_str())
        );
        assert_eq!(seen.header("user-agent"), Some(SAFARI));
        assert_eq!(seen.header("accept"), Some("application/json"));
    }

    #[test]
    fn web_renewal_joins_a_chunked_session_cookie() {
        let fresh = token("A", "U", NOW + 36_000, "new");
        let fake = Fake::queue(vec![Reply::json(200, json!({"accessToken": fresh}))
            .header("Set-Cookie", &format!("{SESSION_COOKIE}.1=-part2; Path=/"))
            .header("Set-Cookie", &format!("{SESSION_COOKIE}=; Max-Age=0"))
            .header(
                "Set-Cookie",
                &format!("{SESSION_COOKIE}.0=session-part1; Path=/"),
            )
            .header("Set-Cookie", "__cf_bm=other; Path=/")]);
        let setup = setup(&fake.origin, PathBuf::new());
        let account = web(&setup, NOW - 10);
        runtime()
            .block_on(setup.accounts.credentials(&account.login))
            .unwrap();
        assert_eq!(
            saved(&setup, &account.login).secret.as_deref(),
            Some("session-part1-part2")
        );
        // No new token at all: the old one stays.
        assert_eq!(cookie_session(&["a=b".into()]), None);
        assert_eq!(
            cookie_session(&[format!("{SESSION_COOKIE}.1=x")]),
            None,
            "a gap is not a token"
        );
    }

    #[test]
    fn web_renewal_without_an_access_token_or_with_an_error_needs_sign_in() {
        for answer in [
            json!({}),
            json!({"accessToken": ""}),
            json!({"accessToken": token("A", "U", NOW + 36_000, "e"), "error": "RefreshAccessTokenError"}),
        ] {
            let fake = Fake::queue(vec![Reply::json(200, answer)]);
            let setup = setup(&fake.origin, PathBuf::new());
            let account = web(&setup, NOW - 10);
            let error = runtime()
                .block_on(setup.accounts.credentials(&account.login))
                .unwrap_err();
            assert_eq!(error, AccountError::NeedsSignIn);
            assert_eq!(
                setup.accounts.status(&account.login),
                Ok(Status::NeedsSignIn)
            );
        }
        // A challenge page or an outage is not the end of the sign-in.
        for status in [403, 503] {
            let fake = Fake::queue(vec![Reply::json(status, json!({}))]);
            let setup = setup(&fake.origin, PathBuf::new());
            let account = web(&setup, NOW - 10);
            let _ = runtime().block_on(setup.accounts.credentials(&account.login));
            assert!(matches!(
                setup.accounts.status(&account.login),
                Ok(Status::RenewalFailing { .. })
            ));
        }
    }

    fn write_auth(path: &Path, access: &str, client: &str) {
        let email = token("x", "y", NOW, "id");
        std::fs::write(
            path,
            json!({"auth_mode": "chatgpt", "tokens": {"access_token": access, "id_token": email,
                   "oauth_provenance": {"client_id": client}}})
            .to_string(),
        )
        .unwrap();
    }

    #[test]
    fn mac_renewal_takes_only_a_newer_token_codex_wrote() {
        let dir = scratch("mac");
        let auth = dir.join("auth.json");
        let setup = setup(&dead_origin(), auth.clone());
        let account = Account::new(Kind::Mac, &token("A", "U", NOW + 600, "old"), None).unwrap();
        setup.accounts.insert(account.clone()).unwrap();
        let rt = runtime();
        // Nothing newer yet: the token that still works is used, and renewal backs off.
        let got = rt
            .block_on(setup.accounts.credentials(&account.login))
            .unwrap();
        assert_eq!(got.access_token, account.access_token);
        assert!(matches!(
            setup.accounts.status(&account.login),
            Ok(Status::RenewalFailing { .. })
        ));
        // Newer, same account: taken.
        let newer = token("A", "U", NOW + 5 * DAY, "newer");
        write_auth(&auth, &newer, CLIENT_ID);
        setup.now.store(NOW + 300, Ordering::SeqCst);
        let got = rt
            .block_on(setup.accounts.credentials(&account.login))
            .unwrap();
        assert_eq!(got.access_token, newer);
        assert_eq!(saved(&setup, &account.login).access_token, newer);
        // The read_local rules: a day or less left, or another client, is not used.
        assert!(read_local(&auth, NOW + 4 * DAY).is_none());
        write_auth(&auth, &newer, "app_other");
        assert!(read_local(&auth, NOW).is_none());
        write_auth(&auth, &newer, CLIENT_ID);
        let local = read_local(&auth, NOW).unwrap();
        assert_eq!(local.login, account.login);
        // Another account in auth.json: only a new sign-in helps.
        write_auth(&auth, &token("B", "V", NOW + 5 * DAY, "b"), CLIENT_ID);
        rt.block_on(setup.accounts.renew_rejected(&account.login, &newer))
            .unwrap_err();
        assert_eq!(
            setup.accounts.status(&account.login),
            Ok(Status::NeedsSignIn)
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn no_renewal_error_carries_a_token() {
        let mut texts = Vec::new();
        for answer in [
            Reply::json(
                400,
                json!({"error": "invalid_grant", "detail": "refresh-old"}),
            ),
            Reply::json(500, json!({"detail": "refresh-old sig-old"})),
            Reply::json(200, json!({"access_token": "sig-junk"})),
        ] {
            let fake = Fake::queue(vec![answer]);
            let setup = setup(&fake.origin, PathBuf::new());
            let account = device(&setup, NOW - 10);
            let error = runtime()
                .block_on(setup.accounts.credentials(&account.login))
                .unwrap_err();
            texts.push(format!("{error} {error:?}"));
            texts.push(format!("{:?}", setup.accounts.account(&account.login)));
        }
        for error in [
            AccountError::NeedsSignIn,
            AccountError::Network,
            AccountError::Refused,
            AccountError::Failing,
            AccountError::Keychain,
            AccountError::KeychainRead,
            AccountError::NotHere,
            AccountError::BridgeUnreadable,
        ] {
            texts.push(error.to_string());
        }
        for text in texts {
            assert_no_secret(&text);
        }
    }
}
