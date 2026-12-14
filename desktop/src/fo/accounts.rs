//! Fo sign-ins where Agent Hub kept them, in its formats, so nobody signs in again: the
//! login Keychain (service `com.clovy.fo.wajo`, account `clovy` for the main account and
//! `clovy-acct-<12 hex>` for each extra, value base64 of the session's compact JSON), or
//! on other systems `session.json` / `session-acct-<12 hex>.json` in Fo's folder. Also
//! `accounts.json` (the extras, no tokens), `route.json`, and the sign-in's PKCE steps.
//! No token is ever logged or put in an error.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, URL_SAFE_NO_PAD};
use base64::engine::DecodePaddingMode;
use base64::Engine;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::wire::{self, FoError, Session};
use crate::dot::accounts::{random_bytes, write_private, Keychain, Run, Secrets};

pub const SERVICE: &str = "com.clovy.fo.wajo";
pub const ACCOUNT: &str = "clovy";
pub const PRIMARY: &str = "primary";
/// `security -i` splits lines of 4096 bytes; Agent Hub refused a line this long.
const LINE_LIMIT: usize = 4000;

/// Where one account's session is kept.
pub trait Sessions: Send + Sync {
    /// The saved session; None when there is none or it cannot be read.
    fn load(&self) -> Option<Session>;
    fn save(&self, session: &Session) -> Result<(), FoError>;
    /// Tolerates a missing session.
    fn clear(&self);
}

/// The Keychain item name of an account slot.
pub fn keychain_account(slot: &str) -> String {
    if slot == PRIMARY {
        ACCOUNT.into()
    } else {
        format!("{ACCOUNT}-{slot}")
    }
}

/// Base64 as Python's `b64decode(validate=False)` reads it: other characters dropped.
const LENIENT: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);

/// A session in the login Keychain, as Agent Hub's `Keychain` kept it.
pub struct KeychainSession {
    keychain: Keychain,
    account: String,
}

impl KeychainSession {
    pub fn new(run: Arc<dyn Run>, slot: &str) -> Self {
        Self {
            keychain: Keychain::new(run, SERVICE),
            account: keychain_account(slot),
        }
    }
}

impl Sessions for KeychainSession {
    fn load(&self) -> Option<Session> {
        let saved = self.keychain.read(&self.account).ok()??;
        let kept: String = saved
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
            .collect();
        let raw = LENIENT.decode(kept.trim_end_matches('=')).ok()?;
        Session::from_value(&serde_json::from_slice(&raw).ok()?)
    }

    fn save(&self, session: &Session) -> Result<(), FoError> {
        let encoded = base64::engine::general_purpose::STANDARD.encode(session.to_json_text());
        // One item, as an older Clovy reads it: refuse what would not fit one line.
        let line = format!(
            "add-generic-password -U -a {} -s {SERVICE} -w {encoded}\n",
            self.account
        );
        if line.len() >= LINE_LIMIT {
            return Err(FoError::conflict(wire::KEYCHAIN_LARGE));
        }
        self.keychain
            .write(&self.account, &encoded)
            .map_err(|_| FoError::conflict(wire::KEYCHAIN_SAVE))?;
        if self.load().as_ref() != Some(session) {
            return Err(FoError::conflict(wire::KEYCHAIN_VERIFY));
        }
        Ok(())
    }

    fn clear(&self) {
        self.keychain.delete(&self.account);
    }
}

/// A session in a 0600 JSON file, as Agent Hub kept it off macOS.
pub struct FileSession {
    path: PathBuf,
}

impl FileSession {
    pub fn new(dir: &Path, slot: &str) -> Self {
        let name = if slot == PRIMARY {
            "session.json".to_string()
        } else {
            format!("session-{slot}.json")
        };
        Self {
            path: dir.join(name),
        }
    }
}

impl Sessions for FileSession {
    fn load(&self) -> Option<Session> {
        let raw = std::fs::read(&self.path).ok()?;
        Session::from_value(&serde_json::from_slice(&raw).ok()?)
    }

    fn save(&self, session: &Session) -> Result<(), FoError> {
        let value: Value = serde_json::from_str(&session.to_json_text())
            .map_err(|_| FoError::conflict(wire::FILE_SAVE))?;
        let text = serde_json::to_vec_pretty(&value).unwrap_or_default();
        write_private(&self.path, &text).map_err(|_| FoError::conflict(wire::FILE_SAVE))
    }

    fn clear(&self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Makes the store of an account slot.
pub type StoreFor = Arc<dyn Fn(&str) -> Arc<dyn Sessions> + Send + Sync>;

/// The stores this system uses: Keychain on macOS, else files in `dir`.
pub fn system_stores(run: Arc<dyn Run>, mac: bool, dir: PathBuf) -> StoreFor {
    Arc::new(move |slot: &str| -> Arc<dyn Sessions> {
        if mac {
            Arc::new(KeychainSession::new(run.clone(), slot))
        } else {
            Arc::new(FileSession::new(&dir, slot))
        }
    })
}

/// `acct-[a-f0-9]{12}`.
pub fn extra_slot(id: &str) -> bool {
    id.strip_prefix("acct-").is_some_and(|hex| {
        hex.len() == 12 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// The extra account slots in `accounts.json`, in order.
pub fn load_extras(dir: &Path) -> Vec<String> {
    let saved: Option<Value> = std::fs::read(dir.join("accounts.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok());
    let mut slots: Vec<String> = Vec::new();
    for entry in saved
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(id) = entry.get("id").and_then(Value::as_str) {
            if extra_slot(id) && !slots.iter().any(|known| known == id) {
                slots.push(id.into());
            }
        }
    }
    slots
}

/// Rewrites `accounts.json` with `slots`.
pub fn save_extras(dir: &Path, slots: &[String]) -> std::io::Result<()> {
    let rows: Vec<Value> = slots.iter().map(|id| json!({ "id": id })).collect();
    let text = serde_json::to_vec_pretty(&Value::Array(rows)).unwrap_or_default();
    write_private(&dir.join("accounts.json"), &text)
}

/// `route.json`: `account`, or `imessage` for anything else.
pub fn route(dir: &Path) -> &'static str {
    let saved: Option<Value> = std::fs::read(dir.join("route.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok());
    match saved
        .as_ref()
        .and_then(|v| v.get("route"))
        .and_then(Value::as_str)
    {
        Some("account") => "account",
        _ => "imessage",
    }
}

pub fn save_route(dir: &Path, route: &str) -> std::io::Result<()> {
    let text = serde_json::to_vec_pretty(&json!({ "route": route })).unwrap_or_default();
    write_private(&dir.join("route.json"), &text)
}

/// A new PKCE verifier and the sign-in page that goes with it.
pub fn begin_login() -> (String, String) {
    let verifier = URL_SAFE_NO_PAD.encode(random_bytes(32));
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let url = format!(
        "{}/?return_to=wajo%3A%2F%2Fauth&code_challenge={challenge}&code_challenge_method=S256",
        wire::LOGIN
    );
    (verifier, url)
}

fn unquote(text: &str) -> String {
    let raw = text.replace('+', " ");
    let bytes = raw.as_bytes();
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            if let (Some(h), Some(l)) = (
                bytes.get(at + 1).copied().and_then(hex),
                bytes.get(at + 2).copied().and_then(hex),
            ) {
                out.push(h << 4 | l);
                at += 3;
                continue;
            }
        }
        out.push(bytes[at]);
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The code of Fo's `wajo://auth?code=…` callback: scheme `wajo`, host `auth`, no path,
/// no fragment, no `error`, exactly one code of 1 to 4096 non-space characters.
pub fn callback_code(callback: Option<&Value>) -> Result<String, FoError> {
    let refused = || FoError::new(400, wire::BAD_CALLBACK);
    let text = callback.and_then(Value::as_str).unwrap_or("");
    let (rest, fragment) = text.split_once('#').unwrap_or((text, ""));
    let (scheme, rest) = rest.split_once(':').ok_or_else(refused)?;
    let rest = rest.strip_prefix("//").ok_or_else(refused)?;
    let (place, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (host, path) = match place.find('/') {
        Some(at) => (&place[..at], &place[at..]),
        None => (place, ""),
    };
    let mut codes = Vec::new();
    let mut error = false;
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        match unquote(name).as_str() {
            "code" => codes.push(unquote(value)),
            "error" => error = true,
            _ => {}
        }
    }
    let code_ok = |code: &String| {
        (1..=4096).contains(&code.chars().count()) && !code.chars().any(char::is_whitespace)
    };
    if !scheme.eq_ignore_ascii_case("wajo")
        || !host.eq_ignore_ascii_case("auth")
        || !path.is_empty()
        || !fragment.is_empty()
        || error
        || codes.len() != 1
        || !code_ok(&codes[0])
    {
        return Err(refused());
    }
    Ok(codes.remove(0))
}

#[cfg(test)]
pub mod fake {
    //! Sessions in memory, with a switch that makes saves fail as a locked Keychain does.
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    #[derive(Default)]
    pub struct Memory {
        pub session: Mutex<Option<Session>>,
        /// How many saves to refuse.
        pub refuse: AtomicUsize,
    }

    impl Memory {
        pub fn holding(session: Option<Session>) -> Arc<Self> {
            Arc::new(Self {
                session: Mutex::new(session),
                refuse: AtomicUsize::new(0),
            })
        }

        pub fn get(&self) -> Option<Session> {
            self.session.lock().unwrap().clone()
        }
    }

    impl Sessions for Memory {
        fn load(&self) -> Option<Session> {
            self.get()
        }

        fn save(&self, session: &Session) -> Result<(), FoError> {
            let refused = self
                .refuse
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok();
            if refused {
                return Err(FoError::conflict(wire::FILE_SAVE));
            }
            *self.session.lock().unwrap() = Some(session.clone());
            Ok(())
        }

        fn clear(&self) {
            *self.session.lock().unwrap() = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dot::accounts::Ran;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::Duration;

    /// A `security` stand-in holding items in memory, parsing what it is asked to do.
    #[derive(Default)]
    struct Security {
        items: Mutex<HashMap<String, String>>,
        lines: Mutex<Vec<String>>,
        fail_writes: bool,
    }

    impl Run for Security {
        fn run(
            &self,
            _: &str,
            args: &[&str],
            stdin: Option<&str>,
            _: Duration,
        ) -> std::io::Result<Ran> {
            let mut items = self.items.lock().unwrap();
            let done = |code: i32, out: &str| Ran {
                code: Some(code),
                stdout: out.as_bytes().to_vec(),
            };
            Ok(match args.first().copied() {
                Some("-i") => {
                    let line = stdin.unwrap_or("").trim_end().to_string();
                    self.lines.lock().unwrap().push(line.clone());
                    if self.fail_writes {
                        return Ok(done(1, ""));
                    }
                    let words: Vec<&str> = line.split(' ').collect();
                    assert_eq!(&words[..3], &["add-generic-password", "-U", "-a"]);
                    assert_eq!(words[4..6], ["-s", SERVICE]);
                    items.insert(words[3].into(), words[7].into());
                    done(0, "")
                }
                Some("find-generic-password") => match items.get(args[2]) {
                    Some(value) => done(0, &format!("{value}\n")),
                    None => done(44, ""),
                },
                Some("delete-generic-password") => {
                    items.remove(args[2]);
                    done(0, "")
                }
                _ => done(1, ""),
            })
        }
    }

    fn session() -> Session {
        Session {
            wajo_token: "access-1".into(),
            refresh_token: "refresh-1".into(),
            user_id: "user-1".into(),
            expires_at: "2099-01-01T00:00:00Z".into(),
        }
    }

    #[test]
    fn keychain_items_keep_agent_hubs_names_and_format() {
        let security = Arc::new(Security::default());
        // An item as Agent Hub wrote it is read as it is.
        let python = base64::engine::general_purpose::STANDARD.encode(
            r#"{"wajo_token":"access-1","refresh_token":"refresh-1","user_id":"user-1","session_expires_at":"2099-01-01T00:00:00Z"}"#,
        );
        security
            .items
            .lock()
            .unwrap()
            .insert("clovy".into(), python.clone());
        let main = KeychainSession::new(security.clone(), PRIMARY);
        assert_eq!(main.load(), Some(session()));
        let extra = KeychainSession::new(security.clone(), "acct-aaaaaaaaaaaa");
        assert_eq!(extra.load(), None);
        extra.save(&session()).unwrap();
        assert_eq!(
            security
                .items
                .lock()
                .unwrap()
                .get("clovy-acct-aaaaaaaaaaaa"),
            Some(&python)
        );
        // The value goes in on stdin, never in arguments.
        assert!(security.lines.lock().unwrap()[0].starts_with(
            "add-generic-password -U -a clovy-acct-aaaaaaaaaaaa -s com.clovy.fo.wajo -w "
        ));
        extra.clear();
        assert_eq!(extra.load(), None);
        assert_eq!(main.load(), Some(session()));
    }

    #[test]
    fn keychain_refusals_say_why() {
        let broken = Arc::new(Security {
            fail_writes: true,
            ..Default::default()
        });
        let store = KeychainSession::new(broken, PRIMARY);
        assert_eq!(
            store.save(&session()).unwrap_err().text,
            wire::KEYCHAIN_SAVE
        );
        let security = Arc::new(Security::default());
        let store = KeychainSession::new(security.clone(), PRIMARY);
        let mut big = session();
        big.wajo_token = "a".repeat(3000);
        assert_eq!(store.save(&big).unwrap_err().text, wire::KEYCHAIN_LARGE);
        assert!(security.lines.lock().unwrap().is_empty());
    }

    #[test]
    fn files_hold_sessions_off_macos() {
        let dir =
            std::env::temp_dir().join(format!("fo-files-{}", crate::dot::accounts::random_hex(6)));
        let main = FileSession::new(&dir, PRIMARY);
        main.save(&session()).unwrap();
        assert!(dir.join("session.json").is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("session.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(FileSession::new(&dir, PRIMARY).load(), Some(session()));
        let extra = FileSession::new(&dir, "acct-aaaaaaaaaaaa");
        extra.save(&session()).unwrap();
        assert!(dir.join("session-acct-aaaaaaaaaaaa.json").is_file());
        main.clear();
        assert_eq!(main.load(), None);
        std::fs::write(dir.join("session.json"), "[1]").unwrap();
        assert_eq!(main.load(), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn accounts_and_route_files_read_as_agent_hub_wrote_them() {
        let dir =
            std::env::temp_dir().join(format!("fo-lists-{}", crate::dot::accounts::random_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(load_extras(&dir).is_empty());
        std::fs::write(
            dir.join("accounts.json"),
            r#"[{"id": "acct-aaaaaaaaaaaa"}, {"id": "acct-AAAAAAAAAAAA"}, {"id": "primary"}, 5, {"id": "acct-bbbbbbbbbbbb"}, {"id": "acct-aaaaaaaaaaaa"}]"#,
        )
        .unwrap();
        assert_eq!(
            load_extras(&dir),
            vec!["acct-aaaaaaaaaaaa", "acct-bbbbbbbbbbbb"]
        );
        save_extras(&dir, &["acct-cccccccccccc".into()]).unwrap();
        let saved: Value =
            serde_json::from_slice(&std::fs::read(dir.join("accounts.json")).unwrap()).unwrap();
        assert_eq!(saved, json!([{"id": "acct-cccccccccccc"}]));
        assert_eq!(route(&dir), "imessage");
        save_route(&dir, "account").unwrap();
        assert_eq!(route(&dir), "account");
        std::fs::write(dir.join("route.json"), r#"{"route": "pigeon"}"#).unwrap();
        assert_eq!(route(&dir), "imessage");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sign_in_starts_with_an_s256_challenge_of_its_verifier() {
        let (verifier, url) = begin_login();
        assert_eq!(verifier.len(), 43);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        assert_eq!(
            url,
            format!("https://login.wajo.ai/?return_to=wajo%3A%2F%2Fauth&code_challenge={challenge}&code_challenge_method=S256")
        );
        assert_ne!(begin_login().0, verifier);
    }

    #[test]
    fn only_a_wajo_auth_callback_with_one_code_is_accepted() {
        let code = |text: &str| callback_code(Some(&json!(text)));
        assert_eq!(code("wajo://auth?code=abc123").unwrap(), "abc123");
        assert_eq!(code("WAJO://Auth?code=a%2Fb&state=x#").unwrap(), "a/b");
        for bad in [
            "https://auth?code=1",
            "wajo://evil?code=1",
            "wajo://auth?code=1&code=2",
            "wajo://auth?error=denied&code=1",
            "wajo://auth/path?code=1",
            "wajo://auth",
            "wajo://auth?code=",
            "wajo://auth?code=a+b",
            "wajo://auth?code=1#frag",
            "wajo:auth?code=1",
        ] {
            let refused = code(bad).unwrap_err();
            assert_eq!(
                (refused.status, refused.text.as_str()),
                (400, wire::BAD_CALLBACK),
                "{bad}"
            );
        }
        assert!(callback_code(None).is_err());
        assert!(callback_code(Some(&json!(5))).is_err());
        assert!(code(&format!("wajo://auth?code={}", "x".repeat(4097))).is_err());
    }
}
