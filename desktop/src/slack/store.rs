//! The saved Slack connection: the two tokens, the Instinct DM and who and where it is.
//!
//! The same item Agent Hub's `slack_direct.py` kept, so an upgrade needs no migration. On
//! macOS it is one Keychain generic password (service `com.clovy.instinct.slack`, account
//! `clovy`) whose value is the base64 of the compact JSON of the connection, in the key order
//! `user, app, channel, actor, team, workspace`. Elsewhere it is `slack/connection.json` in
//! Clovy's data folder, written like every private file (0600 in a 0700 folder).
//!
//! A saved connection is never written in the chunked Keychain form: an older Clovy could not
//! read it back.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use base64::engine::DecodePaddingMode;
use base64::Engine;
use serde_json::{json, Map, Value};

use super::wire::{SlackError, FILE_SAVE, KEYCHAIN_SAVE};
use super::Watch;
use crate::dot::accounts::{write_private, Keychain, Run, Secrets, System};
use crate::grok::transcript::py_truthy;

pub const SERVICE: &str = "com.clovy.instinct.slack";
pub const ACCOUNT: &str = "clovy";
/// A saved connection is a few hundred bytes; past this it would need the chunked form.
const LARGEST: usize = 3000;

/// One saved connection.
#[derive(Clone, PartialEq, Eq)]
pub struct Connection {
    /// The User OAuth token, `xoxp-...`.
    pub user: String,
    /// The app-level token, `xapp-...`.
    pub app: String,
    /// The Instinct DM, `D...`.
    pub channel: String,
    /// The signed-in Slack user's id.
    pub actor: String,
    /// The Slack team's id.
    pub team: String,
    /// The workspace's name, as shown to the person. Any JSON, as saved.
    pub workspace: Value,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("channel", &self.channel)
            .field("team", &self.team)
            .field("workspace", &self.workspace)
            .finish_non_exhaustive()
    }
}

impl Connection {
    /// A saved object with all of `user, app, channel, actor, team` set (the rule
    /// `SlackDirect.start` applies). Fields that are not strings do not count.
    pub fn from_json(saved: &Value) -> Option<Self> {
        let field = |name: &str| {
            saved
                .get(name)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(String::from)
        };
        Some(Self {
            user: field("user")?,
            app: field("app")?,
            channel: field("channel")?,
            actor: field("actor")?,
            team: field("team")?,
            workspace: saved.get("workspace").cloned().unwrap_or(Value::Null),
        })
    }

    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        for (key, value) in [
            ("user", json!(self.user)),
            ("app", json!(self.app)),
            ("channel", json!(self.channel)),
            ("actor", json!(self.actor)),
            ("team", json!(self.team)),
            ("workspace", self.workspace.clone()),
        ] {
            map.insert(key.into(), value);
        }
        Value::Object(map)
    }

    /// `json.dumps(connection, separators=(',', ':'))`: the key order the file was always
    /// written in, and only ASCII (non-ASCII text as `\uXXXX`, as Python writes it).
    pub fn to_compact(&self) -> String {
        let fields = [
            ("user", json!(self.user)),
            ("app", json!(self.app)),
            ("channel", json!(self.channel)),
            ("actor", json!(self.actor)),
            ("team", json!(self.team)),
            ("workspace", self.workspace.clone()),
        ];
        let body: Vec<String> = fields
            .iter()
            .map(|(key, value)| format!("\"{key}\":{}", ascii(&value.to_string())))
            .collect();
        format!("{{{}}}", body.join(","))
    }

    /// What the live socket follows: the app token, the DM, the team and the actor.
    pub fn watch(&self) -> Watch {
        Watch {
            app: self.app.clone(),
            channel: self.channel.clone(),
            team: self.team.clone(),
            actor: self.actor.clone(),
        }
    }

    /// The workspace name, as `status` shows it.
    pub fn workspace(&self) -> Value {
        self.workspace.clone()
    }
}

/// Python's `ensure_ascii`: every non-ASCII character as `\uXXXX` (pairs above U+FFFF).
fn ascii(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut units = [0u16; 2];
            for unit in c.encode_utf16(&mut units) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

/// Python's `base64.b64decode(value, validate=False)`: characters outside the alphabet are
/// skipped, so a trailing newline or wrapped lines read fine.
fn lenient_decode(text: &str) -> Option<Vec<u8>> {
    let kept: String = text
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/'))
        .collect();
    let engine = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    engine.decode(kept).ok()
}

enum Backend {
    Keychain(Keychain),
    File(PathBuf),
}

/// Where the connection lives.
pub struct Store {
    backend: Backend,
}

impl Store {
    /// The Keychain item, through `security` (`run` is faked in tests).
    pub fn keychain(run: Arc<dyn Run>) -> Self {
        Self {
            backend: Backend::Keychain(Keychain::new(run, SERVICE)),
        }
    }

    /// A file, off macOS.
    pub fn file(path: PathBuf) -> Self {
        Self {
            backend: Backend::File(path),
        }
    }

    /// Keychain on macOS, the file in Clovy's data folder elsewhere.
    pub fn system() -> Self {
        if cfg!(target_os = "macos") {
            return Self::keychain(Arc::new(System));
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let xdg = std::env::var("XDG_DATA_HOME").ok();
        Self::file(file_path(xdg.as_deref(), &home))
    }

    /// What is saved, whatever it holds. None when there is nothing readable.
    pub fn read(&self) -> Option<Value> {
        match &self.backend {
            Backend::File(path) => {
                let saved: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
                saved.is_object().then_some(saved)
            }
            Backend::Keychain(keychain) => {
                let text = keychain.read(ACCOUNT).ok()??;
                serde_json::from_slice(&lenient_decode(&text)?).ok()
            }
        }
    }

    /// The saved connection, when it has all five fields; anything else reads as "not
    /// connected".
    pub fn load(&self) -> Option<Connection> {
        Connection::from_json(&self.read()?)
    }

    /// Saves `connection`. On macOS the item is read back and compared: `security -i` exits 0
    /// even when a command in it failed.
    pub fn save(&self, connection: &Connection) -> Result<(), SlackError> {
        match &self.backend {
            Backend::File(path) => {
                let text = serde_json::to_string_pretty(&connection.to_json())
                    .map_err(|_| SlackError::conflict(FILE_SAVE))?;
                write_private(path, text.as_bytes()).map_err(|_| SlackError::conflict(FILE_SAVE))
            }
            Backend::Keychain(keychain) => {
                let value = STANDARD.encode(connection.to_compact());
                if value.len() > LARGEST {
                    return Err(SlackError::conflict(KEYCHAIN_SAVE));
                }
                keychain
                    .write(ACCOUNT, &value)
                    .map_err(|_| SlackError::conflict(KEYCHAIN_SAVE))?;
                let saved = self.read();
                let same = saved
                    .as_ref()
                    .is_some_and(|saved| py_truthy(Some(saved)) && *saved == connection.to_json());
                if same {
                    Ok(())
                } else {
                    Err(SlackError::conflict(KEYCHAIN_SAVE))
                }
            }
        }
    }
}

/// `slack/connection.json` in Clovy's data folder off macOS: `$XDG_DATA_HOME/mossline`, or
/// `~/.local/share/mossline` when that is empty.
pub fn file_path(xdg: Option<&str>, home: &Path) -> PathBuf {
    let base = match xdg.map(str::trim).filter(|xdg| !xdg.is_empty()) {
        Some(xdg) => PathBuf::from(xdg),
        None => home.join(".local/share"),
    };
    base.join("mossline/slack/connection.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dot::accounts::{random_hex, Ran};
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::Duration;

    const SECURITY: &str = "/usr/bin/security";

    /// A stand-in for `/usr/bin/security` with a real item store behind it.
    #[derive(Default)]
    struct FakeSecurity {
        items: Mutex<HashMap<(String, String), String>>,
        calls: Mutex<Vec<(Vec<String>, Option<String>)>>,
        /// `find` exits with this instead of finding.
        fail_reads: Mutex<Option<i32>>,
        /// `-i` runs the command but does not keep the item (as when a command fails).
        drop_writes: Mutex<bool>,
        /// `-i` itself fails.
        fail_writes: Mutex<bool>,
    }

    fn flag(args: &[&str], name: &str) -> String {
        let at = args.iter().position(|a| *a == name).unwrap();
        args[at + 1].to_string()
    }

    impl FakeSecurity {
        fn put(&self, value: &str) {
            self.items
                .lock()
                .unwrap()
                .insert((SERVICE.into(), ACCOUNT.into()), value.into());
        }

        fn value(&self) -> Option<String> {
            self.items
                .lock()
                .unwrap()
                .get(&(SERVICE.into(), ACCOUNT.into()))
                .cloned()
        }

        fn commands(&self) -> Vec<String> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(|(args, _)| args[0].clone())
                .collect()
        }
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
            match args[0] {
                "-i" => {
                    if *self.fail_writes.lock().unwrap() {
                        return done(1, "");
                    }
                    let line = stdin.unwrap();
                    assert!(line.len() < 4000 && line.ends_with('\n'));
                    let words: Vec<&str> = line.split_whitespace().collect();
                    assert_eq!(&words[..2], ["add-generic-password", "-U"]);
                    if !*self.drop_writes.lock().unwrap() {
                        self.items
                            .lock()
                            .unwrap()
                            .insert((flag(&words, "-s"), flag(&words, "-a")), flag(&words, "-w"));
                    }
                    done(0, "")
                }
                "find-generic-password" => {
                    if let Some(code) = *self.fail_reads.lock().unwrap() {
                        return done(code, "");
                    }
                    match self
                        .items
                        .lock()
                        .unwrap()
                        .get(&(flag(args, "-s"), flag(args, "-a")))
                    {
                        Some(value) => done(0, &format!("{value}\n")),
                        None => done(44, ""),
                    }
                }
                other => panic!("unexpected security command {other}"),
            }
        }
    }

    fn connection() -> Connection {
        Connection {
            user: "xoxp-111-aaa".into(),
            app: "xapp-1-BBB-222".into(),
            channel: "D0123456789".into(),
            actor: "U1".into(),
            team: "T1".into(),
            workspace: json!("Acme"),
        }
    }

    const COMPACT: &str = r#"{"user":"xoxp-111-aaa","app":"xapp-1-BBB-222","channel":"D0123456789","actor":"U1","team":"T1","workspace":"Acme"}"#;

    fn store(fake: &Arc<FakeSecurity>) -> Store {
        Store::keychain(fake.clone())
    }

    #[test]
    fn it_reads_the_item_agent_hub_wrote() {
        let fake = Arc::new(FakeSecurity::default());
        // Agent Hub's value: base64 of `json.dumps(connection, separators=(',', ':'))`.
        fake.put(&STANDARD.encode(COMPACT));
        assert_eq!(store(&fake).load(), Some(connection()));
        let args = fake.calls.lock().unwrap()[0].0.clone();
        assert_eq!(
            args,
            [
                "find-generic-password",
                "-a",
                "clovy",
                "-s",
                "com.clovy.instinct.slack",
                "-w"
            ]
        );
    }

    #[test]
    fn it_reads_the_value_as_leniently_as_python_does() {
        let fake = Arc::new(FakeSecurity::default());
        let encoded = STANDARD.encode(COMPACT);
        let wrapped: String = encoded
            .as_bytes()
            .chunks(20)
            .map(|part| format!("{}\r\n", std::str::from_utf8(part).unwrap()))
            .collect();
        fake.put(&wrapped);
        assert_eq!(store(&fake).load(), Some(connection()));
        // Without the padding too.
        fake.put(encoded.trim_end_matches('='));
        assert_eq!(store(&fake).load(), Some(connection()));
    }

    #[test]
    fn it_writes_the_same_bytes_agent_hub_would() {
        let fake = Arc::new(FakeSecurity::default());
        store(&fake).save(&connection()).unwrap();
        let encoded = STANDARD.encode(COMPACT);
        assert_eq!(fake.value().as_deref(), Some(encoded.as_str()));
        let calls = fake.calls.lock().unwrap().clone();
        let write = calls.iter().find(|(args, _)| args[0] == "-i").unwrap();
        assert_eq!(
            write.1.as_deref(),
            Some(
                format!(
                    "add-generic-password -U -a clovy -s com.clovy.instinct.slack -w {encoded}\n"
                )
                .as_str()
            )
        );
        // The tokens go in on stdin and in no argument of any call.
        for (args, _) in &calls {
            assert!(args
                .iter()
                .all(|a| !a.contains("xoxp") && !a.contains("xapp")));
        }
        // And what it wrote reads back.
        assert_eq!(store(&fake).load(), Some(connection()));
        // Python's compact order, not the sorted one `serde_json` would write.
        assert_eq!(connection().to_compact(), COMPACT);
    }

    #[test]
    fn non_ascii_text_is_written_as_python_escapes_it() {
        let mut saved = connection();
        saved.workspace = json!("Café \u{1F600} \"q\"");
        assert_eq!(
            saved.to_compact(),
            COMPACT.replace("\"Acme\"", "\"Caf\\u00e9 \\ud83d\\ude00 \\\"q\\\"\"")
        );
        let fake = Arc::new(FakeSecurity::default());
        store(&fake).save(&saved).unwrap();
        assert_eq!(store(&fake).load(), Some(saved));
    }

    #[test]
    fn a_save_that_does_not_stick_is_an_error() {
        let fake = Arc::new(FakeSecurity::default());
        *fake.drop_writes.lock().unwrap() = true;
        let error = store(&fake).save(&connection()).unwrap_err();
        assert_eq!(
            error,
            SlackError::new(409, "Could not save the Slack connection in Keychain.")
        );
        // An older value left in place is not mistaken for the new one.
        let mut older = connection();
        older.team = "T0".into();
        fake.put(&STANDARD.encode(older.to_compact()));
        assert!(store(&fake).save(&connection()).is_err());
        assert_eq!(store(&fake).load(), Some(older));
        // `security` failing outright is the same error.
        *fake.drop_writes.lock().unwrap() = false;
        *fake.fail_writes.lock().unwrap() = true;
        assert_eq!(
            store(&fake).save(&connection()),
            Err(SlackError::conflict(KEYCHAIN_SAVE))
        );
        // A read that fails after the write cannot confirm it.
        *fake.fail_writes.lock().unwrap() = false;
        *fake.fail_reads.lock().unwrap() = Some(51);
        assert!(store(&fake).save(&connection()).is_err());
    }

    #[test]
    fn it_never_writes_the_chunked_form() {
        let fake = Arc::new(FakeSecurity::default());
        let mut big = connection();
        big.workspace = json!("w".repeat(4000));
        assert_eq!(
            store(&fake).save(&big),
            Err(SlackError::conflict(KEYCHAIN_SAVE))
        );
        assert!(fake.commands().iter().all(|c| c != "-i"));
        assert_eq!(fake.value(), None);
    }

    #[test]
    fn anything_unreadable_is_not_connected() {
        let fake = Arc::new(FakeSecurity::default());
        assert_eq!(store(&fake).load(), None, "no item");
        fake.put(&STANDARD.encode(COMPACT));
        *fake.fail_reads.lock().unwrap() = Some(51);
        assert_eq!(store(&fake).load(), None, "security failed");
        *fake.fail_reads.lock().unwrap() = None;
        for bad in [
            "!!!!",
            "",
            "e30",
            &STANDARD.encode("not json"),
            &STANDARD.encode([0xff, 0xfe]),
        ] {
            fake.put(bad);
            assert_eq!(store(&fake).load(), None, "{bad}");
        }
    }

    #[test]
    fn a_connection_needs_all_five_fields() {
        let full = connection().to_json();
        assert_eq!(Connection::from_json(&full), Some(connection()));
        for field in ["user", "app", "channel", "actor", "team"] {
            let mut missing = full.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert_eq!(Connection::from_json(&missing), None, "{field} missing");
            for empty in [json!(""), json!(null), json!(0), json!(false), json!(7)] {
                let mut blank = full.clone();
                blank[field] = empty.clone();
                assert_eq!(Connection::from_json(&blank), None, "{field} = {empty}");
            }
        }
        // The workspace is free-form; a missing one shows as null.
        let mut bare = full.clone();
        bare.as_object_mut().unwrap().remove("workspace");
        assert_eq!(
            Connection::from_json(&bare).unwrap().workspace(),
            json!(null)
        );
        assert_eq!(Connection::from_json(&json!(["x"])), None);
        // A saved value that is not an object reads, but is not a connection.
        let fake = Arc::new(FakeSecurity::default());
        fake.put(&STANDARD.encode("[1]"));
        assert_eq!(store(&fake).read(), Some(json!([1])));
        assert_eq!(store(&fake).load(), None);
    }

    #[test]
    fn the_watch_never_carries_the_user_token() {
        let watch = connection().watch();
        assert_eq!(
            (
                watch.app.as_str(),
                watch.channel.as_str(),
                watch.team.as_str(),
                watch.actor.as_str()
            ),
            ("xapp-1-BBB-222", "D0123456789", "T1", "U1")
        );
        assert!(!format!("{:?}", connection()).contains("xoxp"));
        assert!(!format!("{:?}", connection()).contains("xapp"));
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("clovy-slack-store-{}", random_hex(6)));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn off_macos_it_keeps_a_private_file() {
        let dir = Dir::new();
        let path = file_path(Some(dir.0.to_str().unwrap()), Path::new("/nowhere"));
        assert_eq!(path, dir.0.join("mossline/slack/connection.json"));
        let store = Store::file(path.clone());
        assert_eq!(store.load(), None);
        store.save(&connection()).unwrap();
        assert_eq!(store.load(), Some(connection()));
        let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved, connection().to_json());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
        }
        // Saving again replaces it.
        let mut other = connection();
        other.team = "T2".into();
        store.save(&other).unwrap();
        assert_eq!(store.load(), Some(other));
        // A file that is not an object reads as nothing.
        std::fs::write(&path, "[1]").unwrap();
        assert_eq!((store.read(), store.load()), (None, None));
        std::fs::write(&path, "{broken").unwrap();
        assert_eq!(store.load(), None);
    }

    #[test]
    fn a_file_that_cannot_be_written_is_the_save_error() {
        let dir = Dir::new();
        let blocker = dir.0.join("blocker");
        std::fs::write(&blocker, "x").unwrap();
        let store = Store::file(blocker.join("slack/connection.json"));
        assert_eq!(
            store.save(&connection()),
            Err(SlackError::new(409, "Could not save the Slack connection."))
        );
    }

    #[test]
    fn the_data_folder_follows_xdg_or_home() {
        let home = Path::new("/home/me");
        assert_eq!(
            file_path(None, home),
            Path::new("/home/me/.local/share/mossline/slack/connection.json")
        );
        assert_eq!(
            file_path(Some("  "), home),
            Path::new("/home/me/.local/share/mossline/slack/connection.json")
        );
        assert_eq!(
            file_path(Some(" /data "), home),
            Path::new("/data/mossline/slack/connection.json")
        );
    }
}
