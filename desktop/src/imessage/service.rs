//! The iMessage service: what Agent Hub's `Inbox` and `MacMessages` answered for Instinct, Fo
//! and Boardy, with the same texts (contract sections 1 and 2). On macOS it reads Messages
//! through [`Messages`] and sends, converts pictures and opens files with child programs; on
//! any other platform it answers with the "Connect Beeper" constants Agent Hub showed.

use std::cmp::Reverse;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use super::db::{LinkFailure, Messages};
use super::decode::{contact_id, image_type, strip, valid_contact};
use super::error::MessagesError;
use crate::dot::accounts::Run;
use crate::dot::service::{suffix, OPENABLE};

/// The three agents Apple Messages serves, in `NAMES` order.
pub const AGENTS: [&str; 3] = ["instinct", "fo", "boardy"];

const OSASCRIPT: &str = "/usr/bin/osascript";
const SIPS: &str = "/usr/bin/sips";
const OPEN: &str = "/usr/bin/open";
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
const SIPS_TIMEOUT: Duration = Duration::from_secs(20);
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a whole status answer is kept (Agent Hub's 12 s).
pub const STATUS_TTL: Duration = Duration::from_secs(12);
const MAX_DIRECT_IMAGE: u64 = 4 * 1024 * 1024;
const MAX_PREVIEW_IMAGE: u64 = 10 * 1024 * 1024;
const MAX_CACHE_FILES: usize = 128;
const PREVIEW_EDGE: &str = "1600";

/// System Settings, Privacy and Security, Full Disk Access.
pub const FULL_DISK_ACCESS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";

/// The same script Agent Hub ran: launch Messages if it is not running, then send. Text and
/// chat guid arrive as arguments, never inside the script.
pub const SEND_SCRIPT: &str = "on run arguments
    if not (application id \"com.apple.MobileSMS\" is running) then
        do shell script \"/usr/bin/open -g -j -b com.apple.MobileSMS\"
        repeat 20 times
            if application id \"com.apple.MobileSMS\" is running then exit repeat
            delay 0.1
        end repeat
        delay 0.3
    end if
    tell application id \"com.apple.MobileSMS\" to send (item 1 of arguments) to chat id (item 2 of arguments)
end run";

pub const BEEPER_LABEL: &str = "Connect Beeper";
pub const BEEPER_DETAIL: &str = "Open Connections to authorize Beeper Desktop.";
const CONNECTED_DETAIL: &str = "Syncing from Apple Messages on this Mac.";
pub const BAD_TEXT: &str = "Enter a message between 1 and 10,000 characters.";
pub const NO_ATTACHMENTS: &str = "This connection does not support sending attachments.";
const NUL_TEXT: &str = "Messages cannot send text containing NUL bytes.";
const UNCONFIRMED_TIMEOUT: &str =
    "Messages did not confirm the send. Check the chat before retrying.";
const UNCONFIRMED: &str =
    "Messages did not confirm the send. Check your Apple account and chat before retrying.";
const NOT_REACHED: &str = "Messages could not be reached on this Mac.";
const AUTOMATION: &str =
    "Allow the launcher to control Messages in System Settings \u{2192} Privacy & Security \u{2192} Automation.";
const FILE_GONE: &str = "Messages no longer has that attachment on this Mac.";
const NOT_A_PICTURE: &str = "That attachment is not a picture Clovy can show.";
const TOO_LARGE: &str = "That attachment is too large for Clovy to preview.";
const NOT_OPENED: &str = "macOS could not open that attachment.";
pub const BAD_CONTACT: &str =
    "Enter the iMessage phone number with a country code or the email address.";
const ONLY_MACOS_ACCESS: &str = "Full Disk Access settings are only available on macOS.";
const CONNECTOR: &str =
    "The connector could not complete this request. Check the conversation before retrying a send.";

/// An error with the status Agent Hub answered it with: a `MessagesError` is a 409, an
/// `OSError` that escaped (the links file could not be written) a 502, a bad request a 400.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImessageError {
    pub status: u16,
    pub text: String,
}

impl ImessageError {
    fn new(status: u16, text: &str) -> Self {
        Self {
            status,
            text: text.into(),
        }
    }

    fn connector() -> Self {
        Self::new(502, CONNECTOR)
    }
}

impl From<MessagesError> for ImessageError {
    fn from(error: MessagesError) -> Self {
        Self::new(409, &error.message)
    }
}

impl From<LinkFailure> for ImessageError {
    fn from(failure: LinkFailure) -> Self {
        match failure {
            LinkFailure::Messages(error) => error.into(),
            LinkFailure::Io(_) => Self::connector(),
        }
    }
}

// Child programs.

/// What a finished child program left.
pub struct Output {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// A child program that did not finish: it ran past its time (and was killed), or could not
/// be started.
pub enum Failure {
    TimedOut,
    Spawn(std::io::Error),
}

/// Runs `osascript`, `sips` and `open`; tests answer instead. (`Run` leaves out stderr, which
/// the Automation permission error is read from.)
pub trait Programs: Send + Sync {
    fn run(
        &self,
        program: &str,
        args: &[&str],
        stdin: Option<&str>,
        timeout: Duration,
    ) -> Result<Output, Failure>;
}

/// The real programs.
pub struct SystemPrograms;

impl Programs for SystemPrograms {
    fn run(
        &self,
        program: &str,
        args: &[&str],
        stdin: Option<&str>,
        timeout: Duration,
    ) -> Result<Output, Failure> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(Failure::Spawn)?;
        if let (Some(text), Some(mut input)) = (stdin, child.stdin.take()) {
            // A thread, so a program that stops reading cannot hold the timeout hostage.
            let text = text.to_string();
            std::thread::spawn(move || {
                let _ = input.write_all(text.as_bytes());
            });
        }
        let drain = |pipe: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                if let Some(mut pipe) = pipe {
                    let _ = pipe.read_to_end(&mut bytes);
                }
                bytes
            })
        };
        let stdout = drain(child.stdout.take().map(|p| Box::new(p) as _));
        let stderr = drain(child.stderr.take().map(|p| Box::new(p) as _));
        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(error) => return Err(Failure::Spawn(error)),
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failure::TimedOut);
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        Ok(Output {
            code: status.code(),
            stdout: stdout.join().unwrap_or_default(),
            stderr: stderr.join().unwrap_or_default(),
        })
    }
}

// The service.

/// Where things live, and how long a status answer is kept.
pub struct Config {
    /// Whether this is macOS: Apple Messages is read and written; otherwise the Beeper
    /// constants are answered.
    pub mac: bool,
    /// `~/Library/Messages/chat.db`.
    pub database: PathBuf,
    /// `~/Library/Messages/Attachments`: the only folder a file may be served from.
    pub attachments: PathBuf,
    /// The support folder: `imessage.json` and `attachment-cache/` live in it.
    pub support: PathBuf,
    /// `~` in a file name Messages stored.
    pub home: Option<PathBuf>,
    pub ttl: Duration,
}

impl Config {
    pub fn live(home: &Path, support: PathBuf, mac: bool) -> Self {
        let messages = home.join("Library/Messages");
        Self {
            mac,
            database: messages.join("chat.db"),
            attachments: messages.join("Attachments"),
            support,
            home: Some(home.to_path_buf()),
            ttl: STATUS_TTL,
        }
    }
}

pub struct Imessage {
    mac: bool,
    messages: Messages,
    programs: Arc<dyn Programs>,
    attachments: PathBuf,
    cache: PathBuf,
    home: Option<PathBuf>,
    ttl: Duration,
    /// The last whole status answer; held across a check so checks never overlap.
    status: tokio::sync::Mutex<Option<(Instant, Map<String, Value>)>>,
}

fn status(label: &str, detail: &str, ready: bool) -> Value {
    json!({"label": label, "detail": detail, "ready": ready})
}

impl Imessage {
    pub fn new(config: Config, run: Arc<dyn Run>, programs: Arc<dyn Programs>) -> Arc<Self> {
        Arc::new(Self {
            mac: config.mac,
            messages: Messages::new(run, config.database, config.support.join("imessage.json")),
            programs,
            attachments: config.attachments,
            cache: config.support.join("attachment-cache"),
            home: config.home,
            ttl: config.ttl,
            status: tokio::sync::Mutex::new(None),
        })
    }

    pub fn is_mac(&self) -> bool {
        self.mac
    }

    /// Runs `work` where blocking is fine; a panic in it is the connector error.
    async fn blocking<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl FnOnce(&Imessage) -> Result<T, ImessageError> + Send + 'static,
    ) -> Result<T, ImessageError> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || work(&this))
            .await
            .unwrap_or_else(|_| Err(ImessageError::connector()))
    }

    // Status.

    /// The status of each of the three agents: kept 12 s, `force` (`?refresh=1`) checks again.
    pub async fn statuses(self: &Arc<Self>, force: bool) -> Map<String, Value> {
        let mut held = self.status.lock().await;
        if !force {
            if let Some((at, found)) = held.as_ref() {
                if at.elapsed() < self.ttl {
                    return found.clone();
                }
            }
        }
        let found = if self.mac {
            let this = self.clone();
            tokio::task::spawn_blocking(move || this.check())
                .await
                .unwrap_or_else(|_| Self::failed(&MessagesError::unavailable()))
        } else {
            AGENTS
                .iter()
                .map(|agent| {
                    (
                        agent.to_string(),
                        status(BEEPER_LABEL, BEEPER_DETAIL, false),
                    )
                })
                .collect()
        };
        *held = Some((Instant::now(), found.clone()));
        found
    }

    fn needs_setup(error: &MessagesError) -> Value {
        let mut found = status("Needs setup", &error.message, false);
        found["canLink"] = json!(error.can_link);
        if error.needs_access {
            found["needsAccess"] = json!(true);
        }
        found
    }

    /// A database-level error applies to every agent.
    fn failed(error: &MessagesError) -> Map<String, Value> {
        AGENTS
            .iter()
            .map(|agent| (agent.to_string(), Self::needs_setup(error)))
            .collect()
    }

    fn check(&self) -> Map<String, Value> {
        match self.messages.check(&AGENTS) {
            Err(error) => Self::failed(&error),
            Ok(checked) => checked
                .into_iter()
                .map(|(agent, error)| {
                    let found = match error {
                        Some(error) => Self::needs_setup(&error),
                        None => status("Connected", CONNECTED_DETAIL, true),
                    };
                    (agent, found)
                })
                .collect(),
        }
    }

    /// The agents whose chat is ready, for Agent Hub's bug report.
    pub async fn ready_agents(self: &Arc<Self>) -> Vec<&'static str> {
        let found = self.statuses(false).await;
        AGENTS
            .into_iter()
            .filter(|agent| found.get(*agent).is_some_and(|s| s["ready"] == json!(true)))
            .collect()
    }

    async fn forget_status(&self) {
        self.status.lock().await.take();
    }

    // Reading and sending.

    /// `GET /api/messages/<agent>`: the newest 100 messages, oldest first.
    pub async fn history(self: &Arc<Self>, agent: &str) -> Result<Value, ImessageError> {
        if !self.mac {
            return Err(ImessageError::new(409, BEEPER_DETAIL));
        }
        let agent = agent.to_string();
        self.blocking(move |this| {
            let history = this.messages.history(&agent)?;
            Ok(Value::Array(history.iter().map(|m| m.to_json()).collect()))
        })
        .await
    }

    /// `POST /api/messages/<agent>` `{text}`: the stripped text is sent.
    pub async fn send(self: &Arc<Self>, agent: &str, text: &Value) -> Result<Value, ImessageError> {
        let text = text
            .as_str()
            .map(strip)
            .filter(|text| !text.is_empty() && text.chars().count() <= 10_000)
            .ok_or_else(|| ImessageError::new(400, BAD_TEXT))?
            .to_string();
        if !self.mac {
            return Err(ImessageError::new(409, BEEPER_DETAIL));
        }
        let agent = agent.to_string();
        self.blocking(move |this| this.send_blocking(&agent, &text))
            .await?;
        Ok(json!({"queued": false}))
    }

    fn send_blocking(&self, agent: &str, text: &str) -> Result<(), ImessageError> {
        if text.contains('\0') {
            return Err(MessagesError::new(NUL_TEXT).into());
        }
        let guid = self.messages.selected_guid(agent)?;
        let ran = self.programs.run(
            OSASCRIPT,
            &["-", text, &guid],
            Some(SEND_SCRIPT),
            SEND_TIMEOUT,
        );
        match ran {
            Err(Failure::TimedOut) => Err(MessagesError::new(UNCONFIRMED_TIMEOUT).into()),
            Err(Failure::Spawn(_)) => Err(MessagesError::new(NOT_REACHED).into()),
            Ok(output) if output.code == Some(0) => Ok(()),
            Ok(output) if String::from_utf8_lossy(&output.stderr).contains("-1743") => {
                Err(MessagesError::new(AUTOMATION).into())
            }
            Ok(_) => Err(MessagesError::new(UNCONFIRMED).into()),
        }
    }

    // Attachments.

    /// The file behind one attachment, only when it belongs to this agent's chat and lives in
    /// Messages' own attachments folder (symbolic links and `..` followed first).
    fn attachment_path(&self, agent: &str, attachment: &str) -> Result<PathBuf, MessagesError> {
        let row = self.messages.attachment_row(agent, attachment)?;
        let gone = || MessagesError::new(FILE_GONE);
        let folder = fs::canonicalize(&self.attachments).map_err(|_| gone())?;
        let path = fs::canonicalize(expand_user(&row.filename, self.home.as_deref()))
            .map_err(|_| gone())?;
        let inside = path.ancestors().skip(1).any(|parent| parent == folder);
        if !inside || !path.is_file() {
            return Err(gone());
        }
        Ok(path)
    }

    /// `GET /api/messages/<agent>/attachments/<n>`: the content type and the picture.
    pub async fn attachment(
        self: &Arc<Self>,
        agent: &str,
        attachment: &str,
    ) -> Result<(&'static str, Vec<u8>), ImessageError> {
        let (agent, attachment) = (agent.to_string(), attachment.to_string());
        self.blocking(move |this| Ok(this.attachment_image(&agent, &attachment)?))
            .await
    }

    /// An attachment as a picture the window can draw: as it is when it already is one of a
    /// web type and small, else a JPEG made with `sips` and kept in the cache.
    fn attachment_image(
        &self,
        agent: &str,
        attachment: &str,
    ) -> Result<(&'static str, Vec<u8>), MessagesError> {
        let path = self.attachment_path(agent, attachment)?;
        let gone = || MessagesError::new(FILE_GONE);
        let mut head = [0u8; 16];
        let (read, meta) = fs::File::open(&path)
            .and_then(|mut file| {
                let read = read_up_to(&mut file, &mut head)?;
                Ok((read, file.metadata()?))
            })
            .map_err(|_| gone())?;
        if let Some(kind) = image_type(&head[..read]) {
            if meta.len() <= MAX_DIRECT_IMAGE {
                return fs::read(&path)
                    .map(|bytes| (kind, bytes))
                    .map_err(|_| gone());
            }
        }
        let not_a_picture = || MessagesError::new(NOT_A_PICTURE);
        make_private_dir(&self.cache).map_err(|_| not_a_picture())?;
        let seconds = meta
            .modified()
            .ok()
            .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        let out = self
            .cache
            .join(format!("{attachment}-{seconds}-{}.jpg", meta.len()));
        if !out.is_file() {
            self.convert(&path, &out, attachment)?;
            prune(&self.cache);
        }
        match fs::metadata(&out) {
            Ok(meta) if meta.len() > MAX_PREVIEW_IMAGE => Err(MessagesError::new(TOO_LARGE)),
            Ok(_) => fs::read(&out)
                .map(|bytes| ("image/jpeg", bytes))
                .map_err(|_| not_a_picture()),
            Err(_) => Err(not_a_picture()),
        }
    }

    /// `sips` into a private temporary file in the cache, then renamed over `out`.
    fn convert(&self, source: &Path, out: &Path, attachment: &str) -> Result<(), MessagesError> {
        let failed = || MessagesError::new(NOT_A_PICTURE);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let temporary = self
            .cache
            .join(format!(".{attachment}-{}-{nanos}.jpg", std::process::id()));
        let done = (|| {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            options.open(&temporary).ok()?;
            let (source, target) = (source.to_str()?, temporary.to_str()?);
            let output = self
                .programs
                .run(
                    SIPS,
                    &[
                        "-s",
                        "format",
                        "jpeg",
                        "-Z",
                        PREVIEW_EDGE,
                        source,
                        "--out",
                        target,
                    ],
                    None,
                    SIPS_TIMEOUT,
                )
                .ok()?;
            if output.code != Some(0) {
                return None;
            }
            #[cfg(unix)]
            fs::set_permissions(
                &temporary,
                std::os::unix::fs::PermissionsExt::from_mode(0o600),
            )
            .ok()?;
            fs::rename(&temporary, out).ok()
        })();
        if done.is_none() {
            let _ = fs::remove_file(&temporary);
            return Err(failed());
        }
        Ok(())
    }

    /// `POST /api/messages/<agent>/attachments/<n>/open`: open the file in its app when its
    /// kind is on the openable list, else reveal it in Finder.
    pub async fn open_attachment(
        self: &Arc<Self>,
        agent: &str,
        attachment: &str,
    ) -> Result<Value, ImessageError> {
        let (agent, attachment) = (agent.to_string(), attachment.to_string());
        self.blocking(move |this| {
            let path = this.attachment_path(&agent, &attachment)?;
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            let extension = suffix(name.as_deref().unwrap_or(""))
                .to_lowercase()
                .trim_start_matches('.')
                .to_string();
            let openable = OPENABLE.contains(&extension.as_str());
            let failed = || ImessageError::from(MessagesError::new(NOT_OPENED));
            let path = path.to_str().ok_or_else(failed)?;
            let args: Vec<&str> = if openable {
                vec![path]
            } else {
                vec!["-R", path]
            };
            match this.programs.run(OPEN, &args, None, OPEN_TIMEOUT) {
                Ok(output) if output.code == Some(0) => Ok(json!({"opened": openable})),
                _ => Err(failed()),
            }
        })
        .await
    }

    // Linking and Full Disk Access.

    /// `POST /api/target/<agent>` `{contact}`: link the agent to the one direct chat of a
    /// phone number or email. Off macOS only Fo takes one, and nothing reads it (Beeper is
    /// gone), so it is checked and forgotten.
    pub async fn link(
        self: &Arc<Self>,
        agent: &str,
        contact: &Value,
    ) -> Result<Value, ImessageError> {
        let normalized = contact.as_str().map(contact_id).unwrap_or_default();
        if !valid_contact(&normalized) {
            return Err(ImessageError::new(400, BAD_CONTACT));
        }
        if self.mac {
            let agent = agent.to_string();
            self.blocking(move |this| Ok(this.messages.link(&agent, &normalized)?))
                .await?;
        }
        self.forget_status().await;
        Ok(json!({"saved": true}))
    }

    /// `POST /api/system/full-disk-access`: opens that pane of System Settings; a failure to
    /// open it is ignored, as it was.
    pub async fn open_full_disk_access(self: &Arc<Self>) -> Result<Value, ImessageError> {
        if !self.mac {
            return Err(ImessageError::new(400, ONLY_MACOS_ACCESS));
        }
        self.blocking(|this| {
            let _ = this
                .programs
                .run(OPEN, &[FULL_DISK_ACCESS], None, OPEN_TIMEOUT);
            Ok(json!({"ok": true}))
        })
        .await
    }
}

/// Python's `Path.expanduser` for the cases Messages writes: a leading `~` or `~/`.
fn expand_user(name: &str, home: Option<&Path>) -> PathBuf {
    match (name, home) {
        ("~", Some(home)) => home.to_path_buf(),
        (_, Some(home)) if name.starts_with("~/") => home.join(&name[2..]),
        _ => PathBuf::from(name),
    }
}

/// Reads until `buffer` is full or the file ends; the bytes read.
fn read_up_to(file: &mut fs::File, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

/// The folder, made and kept 0700.
fn make_private_dir(folder: &Path) -> std::io::Result<()> {
    let mut dirs = fs::DirBuilder::new();
    dirs.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut dirs, 0o700);
    dirs.create(folder)?;
    #[cfg(unix)]
    let _ = fs::set_permissions(folder, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    Ok(())
}

/// Keeps the newest 128 previews; files starting with a dot (conversions under way) stay.
fn prune(folder: &Path) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            meta.is_file()
                .then_some((meta.modified().ok()?, entry.path()))
        })
        .collect();
    files.sort_by_key(|(modified, _)| Reverse(*modified));
    for (_, stale) in files.into_iter().skip(MAX_CACHE_FILES) {
        let _ = fs::remove_file(stale);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_user_takes_a_leading_tilde_only() {
        let home = Path::new("/Users/someone");
        assert_eq!(
            expand_user("~/Library/Messages/a.png", Some(home)),
            Path::new("/Users/someone/Library/Messages/a.png")
        );
        assert_eq!(expand_user("~", Some(home)), home);
        for name in ["~other/a.png", "/abs/~/a.png", "a/~", "~a"] {
            assert_eq!(expand_user(name, Some(home)), Path::new(name), "{name}");
        }
        assert_eq!(expand_user("~/a", None), Path::new("~/a"));
    }

    #[test]
    fn a_failed_link_write_is_a_502_and_a_shown_error_a_409() {
        let io = LinkFailure::Io(std::io::Error::other("read-only"));
        assert_eq!(ImessageError::from(io), ImessageError::new(502, CONNECTOR));
        let shown = LinkFailure::Messages(MessagesError::new("Shown."));
        assert_eq!(
            ImessageError::from(shown),
            ImessageError::new(409, "Shown.")
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_real_programs_report_output_stderr_exit_code_timeout_and_spawn_failure() {
        let run = |program: &str, args: &[&str], stdin: Option<&str>, ms: u64| {
            SystemPrograms.run(program, args, stdin, Duration::from_millis(ms))
        };
        let done = run(
            "/bin/sh",
            &["-c", "echo out; echo err >&2; exit 3"],
            None,
            5000,
        )
        .ok()
        .unwrap();
        assert_eq!(done.code, Some(3));
        assert_eq!(done.stdout, b"out\n");
        assert_eq!(done.stderr, b"err\n");
        // Arguments and stdin arrive as given, never through a shell.
        let echoed = run("/bin/cat", &["-"], Some("a 'quoted' $HOME script"), 5000)
            .ok()
            .unwrap();
        assert_eq!(echoed.stdout, b"a 'quoted' $HOME script");
        let args = run("/bin/echo", &["a;b", "$HOME", "`x`"], None, 5000)
            .ok()
            .unwrap();
        assert_eq!(args.stdout, b"a;b $HOME `x`\n");
        let started = Instant::now();
        assert!(matches!(
            run("/bin/sleep", &["5"], None, 100),
            Err(Failure::TimedOut)
        ));
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(matches!(
            run("/nonexistent/program", &[], None, 100),
            Err(Failure::Spawn(_))
        ));
    }
}
