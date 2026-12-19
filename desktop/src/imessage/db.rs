//! Reading `~/Library/Messages/chat.db` through `/usr/bin/sqlite3` (contract 2.1 to 2.3, D1).
//!
//! One invocation probes the schema and resolves the linked chats; a second reads a whole
//! history (messages, tapbacks, files, quoted originals) as `-json` sections separated by
//! `.print @@name` markers. BLOBs are selected as `hex(...)`. Results are cached per agent
//! under the (mtime, size) stamps of `chat.db`, `chat.db-wal` and `imessage.json`, so the
//! window's 5 s polling costs a `stat` unless Messages changed.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Map, Value};

use super::decode::{
    apple_timestamp, clean_text, fold_reactions, quote_text, rich_link, truncate_chars, Reaction,
    Tapback, URL_BALLOON,
};
use super::error::{
    MessagesError, ALREADY_LINKED, CHAT_CHANGED, NOT_FOUND, NOT_IN_CHAT, NOT_LINKED,
    NO_DIRECT_CHAT, ONLY_MACOS,
};
use super::links::{Linked, Links, Target};
use crate::dot::accounts::Run;

const SQLITE: &str = "/usr/bin/sqlite3";
const RUN_TIMEOUT: Duration = Duration::from_secs(20);
/// The newest messages the window sees; there is no paging.
const WINDOW: usize = 100;

/// A file a message shows (photo, PDF, contact card).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub size: Option<i64>,
}

/// A link preview with the picture ids resolved.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Link {
    pub url: String,
    pub title: Option<String>,
    pub summary: Option<String>,
    pub site: Option<String>,
    pub image: Option<String>,
    pub icon: Option<String>,
}

/// The message an inline reply answers, as a short quote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub id: String,
    pub is_self: bool,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub id: String,
    pub text: String,
    pub is_self: bool,
    pub timestamp: Option<String>,
    pub attachment: bool,
    pub files: Vec<File>,
    pub link: Option<Link>,
    pub reply_to: Option<Reply>,
    pub reactions: Vec<Reaction>,
}

impl Message {
    /// The window's `Message` JSON; keys are present only when set.
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("id".into(), json!(self.id));
        out.insert("text".into(), json!(self.text));
        out.insert("self".into(), json!(self.is_self));
        out.insert("timestamp".into(), json!(self.timestamp));
        if self.attachment {
            out.insert("attachment".into(), json!(true));
        }
        if !self.files.is_empty() {
            let files: Vec<Value> = self
                .files
                .iter()
                .map(|file| {
                    let mut item = Map::new();
                    item.insert("id".into(), json!(file.id));
                    item.insert("name".into(), json!(file.name));
                    item.insert("mime".into(), json!(file.mime));
                    if let Some(size) = file.size {
                        item.insert("size".into(), json!(size));
                    }
                    Value::Object(item)
                })
                .collect();
            out.insert("attachments".into(), Value::Array(files));
        }
        if let Some(link) = &self.link {
            let mut item = Map::new();
            item.insert("url".into(), json!(link.url));
            for (key, value) in [
                ("title", &link.title),
                ("summary", &link.summary),
                ("site", &link.site),
                ("image", &link.image),
                ("icon", &link.icon),
            ] {
                if let Some(value) = value {
                    item.insert(key.into(), json!(value));
                }
            }
            out.insert("link".into(), Value::Object(item));
        }
        if let Some(reply) = &self.reply_to {
            out.insert(
                "replyTo".into(),
                json!({"id": reply.id, "self": reply.is_self, "text": reply.text}),
            );
        }
        if !self.reactions.is_empty() {
            let reactions: Vec<Value> = self
                .reactions
                .iter()
                .map(|r| json!({"emoji": r.emoji, "self": r.is_self}))
                .collect();
            out.insert("reactions".into(), Value::Array(reactions));
        }
        Value::Object(out)
    }
}

/// The file behind an attachment id, as the chat's database lists it (before the path rules).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentRow {
    pub filename: String,
    pub mime: String,
    pub name: String,
}

/// A failed `link`: a shown error, or the disk refusing the write (Python let an `OSError`
/// escape here, which the hub answered 502).
#[derive(Debug)]
pub enum LinkFailure {
    Messages(MessagesError),
    Io(std::io::Error),
}

impl From<MessagesError> for LinkFailure {
    fn from(error: MessagesError) -> Self {
        Self::Messages(error)
    }
}

/// When the three files a history depends on last changed.
type Stamp = [Option<(u128, u64)>; 3];

struct Chat {
    rowid: i64,
    guid: String,
}

/// What the probe saw: the tables and columns present, and the direct chats for each
/// contact asked about (same order).
struct Probe {
    message: HashSet<String>,
    attachment: HashSet<String>,
    tables: HashSet<String>,
    chats: Vec<Vec<Chat>>,
}

pub struct Messages {
    run: Arc<dyn Run>,
    database: PathBuf,
    links: Links,
    cache: Mutex<HashMap<String, (Stamp, Vec<Message>)>>,
    /// Serialises `link`'s read-modify-write of the links file.
    writing: Mutex<()>,
}

impl Messages {
    pub fn new(run: Arc<dyn Run>, database: PathBuf, targets: PathBuf) -> Self {
        Self {
            run,
            database,
            links: Links::new(targets),
            cache: Mutex::new(HashMap::new()),
            writing: Mutex::new(()),
        }
    }

    pub fn links(&self) -> &Links {
        &self.links
    }

    // Opening the database.

    /// `chat.db` must exist and open; the same checks Python's `open_database` makes, with
    /// `EPERM`/`EACCES` on stat or open mapped to the Full Disk Access error (2.1). The
    /// shell's own stderr is not captured, so this is where permission is told apart.
    fn open_check(&self) -> Result<(), MessagesError> {
        match fs::metadata(&self.database) {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                return Err(MessagesError::access())
            }
            Err(error)
                if error.kind() == ErrorKind::NotFound || error.raw_os_error() == Some(20) =>
            {
                return Err(MessagesError::new(if cfg!(target_os = "macos") {
                    NOT_FOUND
                } else {
                    ONLY_MACOS
                }))
            }
            Err(_) => return Err(MessagesError::unavailable()),
        }
        // Any failure to open a database that exists is the access error, as in Python.
        fs::File::open(&self.database)
            .map(drop)
            .map_err(|_| MessagesError::access())
    }

    fn stamp(&self) -> Result<Stamp, MessagesError> {
        self.open_check()?;
        let of = |path: &Path| {
            let meta = fs::metadata(path).ok()?;
            let nanos = meta
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_nanos();
            Some((nanos, meta.len()))
        };
        let mut wal = self.database.clone().into_os_string();
        wal.push("-wal");
        Ok([
            of(&self.database),
            of(Path::new(&wal)),
            of(self.links.path()),
        ])
    }

    /// Runs a script of `.print @@name` markers and statements; the output per marker.
    fn exec(&self, script: &str) -> Result<HashMap<String, String>, MessagesError> {
        self.open_check()?;
        let path = fs::canonicalize(&self.database).map_err(|_| MessagesError::unavailable())?;
        let uri = format!("file:{}?mode=ro", uri_path(&path));
        let args = ["-readonly", "-json", uri.as_str()];
        let ran = self
            .run
            .run(SQLITE, &args, Some(script), RUN_TIMEOUT)
            .map_err(|_| MessagesError::unavailable())?;
        if ran.code != Some(0) {
            return Err(MessagesError::unavailable());
        }
        Ok(sections(&String::from_utf8_lossy(&ran.stdout)))
    }

    fn probe(&self, contacts: &[&str]) -> Result<Probe, MessagesError> {
        let mut script = String::from(
            ".timeout 1000\n.bail on\n.print @@chat\nSELECT ROWID FROM chat LIMIT 1;\n\
             .print @@columns\nPRAGMA table_info(message);\n\
             .print @@attachment_columns\nPRAGMA table_info(attachment);\n\
             .print @@tables\nSELECT name FROM sqlite_master WHERE type = 'table';\n",
        );
        for (i, contact) in contacts.iter().enumerate() {
            // A NUL cannot be sent through the shell and matches no handle.
            let query = if contact.contains('\0') {
                "SELECT 1 AS rowid, '' AS guid WHERE 0".to_string()
            } else {
                format!(
                    "SELECT DISTINCT c.ROWID AS rowid, c.guid AS guid FROM chat c \
                     JOIN chat_handle_join ch ON ch.chat_id = c.ROWID \
                     JOIN handle h ON h.ROWID = ch.handle_id \
                     WHERE c.style = 45 AND c.service_name = 'iMessage' \
                     AND (SELECT count(*) FROM chat_handle_join WHERE chat_id = c.ROWID) = 1 \
                     AND lower(h.id) = {}",
                    text_literal(contact)
                )
            };
            script.push_str(&format!(".print @@direct{i}\n{query};\n"));
        }
        let out = self.exec(&script)?;
        let names = |section: &str| -> Result<HashSet<String>, MessagesError> {
            Ok(rows(&out, section)?
                .iter()
                .filter_map(|row| row.get("name")?.as_str().map(str::to_string))
                .collect())
        };
        let mut chats = Vec::new();
        for i in 0..contacts.len() {
            chats.push(
                rows(&out, &format!("direct{i}"))?
                    .iter()
                    .filter_map(|row| {
                        Some(Chat {
                            rowid: row.get("rowid")?.as_i64()?,
                            guid: row.get("guid")?.as_str()?.to_string(),
                        })
                    })
                    .collect(),
            );
        }
        rows(&out, "chat")?;
        Ok(Probe {
            message: names("columns")?,
            attachment: names("attachment_columns")?,
            tables: names("tables")?,
            chats,
        })
    }

    // Choosing a chat.

    fn resolve(probe: &Probe, at: usize) -> Result<&Chat, MessagesError> {
        match probe.chats[at].as_slice() {
            [chat] => Ok(chat),
            _ => Err(MessagesError::linkable(NO_DIRECT_CHAT)),
        }
    }

    fn selected<'a>(
        probe: &'a Probe,
        at: usize,
        target: &Target,
    ) -> Result<&'a Chat, MessagesError> {
        let chat = Self::resolve(probe, at)?;
        if chat.guid != target.guid {
            return Err(MessagesError::linkable(CHAT_CHANGED));
        }
        Ok(chat)
    }

    /// For each agent, none when it is linked to the one direct chat it should be, else why
    /// not. A database-level error is the outer error and applies to every agent.
    pub fn check(
        &self,
        agents: &[&str],
    ) -> Result<Vec<(String, Option<MessagesError>)>, MessagesError> {
        self.open_check()?;
        let linked = self.links.read();
        let targets: Vec<Option<&Target>> = match &linked {
            Ok(linked) => agents.iter().map(|agent| linked.get(*agent)).collect(),
            Err(_) => vec![None; agents.len()],
        };
        let contacts: Vec<&str> = targets
            .iter()
            .flatten()
            .map(|target| target.contact.as_str())
            .collect();
        let probe = self.probe(&contacts)?;
        let mut next = 0;
        let mut result = Vec::new();
        for (agent, target) in agents.iter().zip(&targets) {
            let error = match (&linked, target) {
                (Err(error), _) => Some(error.clone()),
                (Ok(_), None) => Some(MessagesError::linkable(NOT_LINKED)),
                (Ok(_), Some(target)) => {
                    let at = next;
                    next += 1;
                    Self::selected(&probe, at, target).err()
                }
            };
            result.push((agent.to_string(), error));
        }
        Ok(result)
    }

    /// The chat guid an agent's messages go to (for sending), re-resolved each time.
    pub fn selected_guid(&self, agent: &str) -> Result<String, MessagesError> {
        self.open_check()?;
        let target = self.target(agent)?;
        let probe = self.probe(&[&target.contact])?;
        Ok(Self::selected(&probe, 0, &target)?.guid.clone())
    }

    fn target(&self, agent: &str) -> Result<Target, MessagesError> {
        self.links
            .read()?
            .remove(agent)
            .ok_or_else(|| MessagesError::linkable(NOT_LINKED))
    }

    /// Links an agent to the one direct chat of a normalised contact.
    pub fn link(&self, agent: &str, contact: &str) -> Result<(), LinkFailure> {
        self.open_check()?;
        let probe = self.probe(&[contact])?;
        let guid = Self::resolve(&probe, 0)?.guid.clone();
        let _writing = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        let mut linked: Linked = self.links.read()?;
        if linked
            .iter()
            .any(|(key, value)| key != agent && value.guid == guid)
        {
            return Err(MessagesError::new(ALREADY_LINKED).into());
        }
        linked.insert(
            agent.to_string(),
            Target {
                contact: contact.to_string(),
                guid,
            },
        );
        self.links.write(&linked).map_err(LinkFailure::Io)?;
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).clear();
        Ok(())
    }

    // Reading a chat.

    /// The newest 100 messages of an agent's chat, oldest first.
    pub fn history(&self, agent: &str) -> Result<Vec<Message>, MessagesError> {
        let stamp = self.stamp()?;
        if let Some((seen, messages)) = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent)
        {
            if *seen == stamp {
                return Ok(messages.clone());
            }
        }
        let target = self.target(agent)?;
        let probe = self.probe(&[&target.contact])?;
        let chat = Self::selected(&probe, 0, &target)?.rowid;
        let out = self.exec(&history_script(chat, &probe))?;
        let messages = build_history(&out)?;
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(agent.to_string(), (stamp, messages.clone()));
        Ok(messages)
    }

    /// The database row of one attachment, only when it belongs to this agent's chat.
    pub fn attachment_row(
        &self,
        agent: &str,
        attachment: &str,
    ) -> Result<AttachmentRow, MessagesError> {
        if attachment.is_empty()
            || attachment.len() > 12
            || !attachment.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(MessagesError::new(NOT_IN_CHAT));
        }
        self.open_check()?;
        let target = self.target(agent)?;
        let probe = self.probe(&[&target.contact])?;
        let chat = Self::selected(&probe, 0, &target)?.rowid;
        let id: i64 = attachment
            .parse()
            .map_err(|_| MessagesError::new(NOT_IN_CHAT))?;
        let out = self.exec(&format!(
            ".timeout 1000\n.bail on\n.print @@row\n\
             SELECT a.filename AS filename, a.mime_type AS mime, a.transfer_name AS name \
             FROM attachment a \
             JOIN message_attachment_join ma ON ma.attachment_id = a.ROWID \
             JOIN chat_message_join j ON j.message_id = ma.message_id \
             WHERE a.ROWID = {id} AND j.chat_id = {chat} LIMIT 1;\n"
        ))?;
        let row = rows(&out, "row")?.into_iter().next();
        let text = |key: &str| {
            row.as_ref()
                .and_then(|row| row.get(key)?.as_str())
                .unwrap_or("")
                .to_string()
        };
        let filename = text("filename");
        if filename.is_empty() {
            return Err(MessagesError::new(NOT_IN_CHAT));
        }
        Ok(AttachmentRow {
            filename,
            mime: text("mime"),
            name: text("name"),
        })
    }
}

// Building the statements.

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

/// A text literal that cannot end its quotes early or start a shell command: its bytes in hex.
fn text_literal(text: &str) -> String {
    let hex: String = text.bytes().map(|b| format!("{b:02x}")).collect();
    format!("CAST(x'{hex}' AS TEXT)")
}

/// The column when the table has it, else `NULL`.
fn column(have: &HashSet<String>, name: &str, sql: &str) -> String {
    if have.contains(name) {
        sql.to_string()
    } else {
        "NULL".into()
    }
}

/// The 100 newest ordinary messages of a chat, the columns of Python's `history` query.
fn top_sql(chat: i64, probe: &Probe) -> String {
    let balloon = column(&probe.message, "balloon_bundle_id", "m.balloon_bundle_id");
    let payload = column(&probe.message, "payload_data", "m.payload_data");
    let thread = column(
        &probe.message,
        "thread_originator_guid",
        "m.thread_originator_guid",
    );
    format!(
        "SELECT m.guid AS guid, m.text AS text, hex(m.attributedBody) AS body, m.date AS date, \
         m.is_from_me AS mine, m.cache_has_attachments AS files, m.ROWID AS mid, \
         {balloon} AS balloon, hex({payload}) AS payload, {thread} AS thread \
         FROM chat_message_join j JOIN message m ON m.ROWID = j.message_id \
         WHERE j.chat_id = {chat} AND m.service = 'iMessage' \
         AND coalesce(m.associated_message_type, 0) = 0 AND coalesce(m.item_type, 0) = 0 \
         ORDER BY m.date DESC, m.ROWID DESC LIMIT {WINDOW}"
    )
}

/// The messages that inline replies in the window answer, from this chat only.
fn originals_sql(chat: i64, probe: &Probe, top: &str) -> String {
    let balloon = column(&probe.message, "balloon_bundle_id", "m.balloon_bundle_id");
    let payload = column(&probe.message, "payload_data", "m.payload_data");
    format!(
        "SELECT m.guid AS guid, m.text AS text, hex(m.attributedBody) AS body, \
         m.is_from_me AS mine, m.cache_has_attachments AS files, m.ROWID AS mid, \
         {balloon} AS balloon, hex({payload}) AS payload \
         FROM chat_message_join j JOIN message m ON m.ROWID = j.message_id \
         WHERE j.chat_id = {chat} AND m.guid IN \
         (SELECT thread FROM ({top}) WHERE thread IS NOT NULL AND thread <> '') \
         ORDER BY m.ROWID"
    )
}

fn history_script(chat: i64, probe: &Probe) -> String {
    let top = top_sql(chat, probe);
    let originals = originals_sql(chat, probe, &top);
    let mut script = format!(".timeout 1000\n.bail on\n.print @@messages\n{top};\n");
    if probe.message.contains("associated_message_guid") {
        let emoji = column(
            &probe.message,
            "associated_message_emoji",
            "m.associated_message_emoji",
        );
        // Tapbacks since the oldest of the shown messages; no date, no tapbacks.
        script.push_str(&format!(
            ".print @@reactions\n\
             SELECT m.associated_message_type AS kind, m.associated_message_guid AS target, \
             {emoji} AS emoji, m.is_from_me AS mine \
             FROM chat_message_join j JOIN message m ON m.ROWID = j.message_id \
             WHERE j.chat_id = {chat} AND m.associated_message_type BETWEEN 2000 AND 3006 \
             AND m.date >= (SELECT date FROM ({top}) ORDER BY date ASC, mid ASC LIMIT 1) \
             ORDER BY m.date, m.ROWID;\n"
        ));
    }
    script.push_str(&format!(".print @@originals\n{originals};\n"));
    if ["attachment", "message_attachment_join"]
        .iter()
        .all(|table| probe.tables.contains(*table))
    {
        let hidden = column(
            &probe.attachment,
            "hide_attachment",
            "coalesce(a.hide_attachment, 0)",
        );
        let hidden = if hidden == "NULL" { "0".into() } else { hidden };
        let sticker = column(&probe.attachment, "is_sticker", "coalesce(a.is_sticker, 0)");
        let sticker = if sticker == "NULL" {
            "0".into()
        } else {
            sticker
        };
        script.push_str(&format!(
            ".print @@files\n\
             SELECT ma.message_id AS message, a.ROWID AS id, a.filename AS filename, \
             a.mime_type AS mime, a.transfer_name AS name, a.total_bytes AS size, a.uti AS uti \
             FROM message_attachment_join ma JOIN attachment a ON a.ROWID = ma.attachment_id \
             WHERE ma.message_id IN (SELECT mid FROM ({top}) WHERE files \
             UNION SELECT mid FROM ({originals}) WHERE files) \
             AND {hidden} = 0 AND {sticker} = 0 ORDER BY ma.message_id, a.ROWID;\n"
        ));
    }
    script
}

// Reading the output.

/// The output of each `@@name` marker.
fn sections(output: &str) -> HashMap<String, String> {
    let mut found: HashMap<String, String> = HashMap::new();
    let mut name: Option<String> = None;
    for line in output.lines() {
        if let Some(marker) = line.strip_prefix("@@") {
            found.entry(marker.to_string()).or_default();
            name = Some(marker.to_string());
        } else if let Some(name) = &name {
            let text = found.entry(name.clone()).or_default();
            text.push_str(line);
            text.push('\n');
        }
    }
    found
}

/// The rows of one section. An empty section is no rows; a missing or malformed one is the
/// "temporarily unavailable" error.
fn rows(out: &HashMap<String, String>, section: &str) -> Result<Vec<Value>, MessagesError> {
    let text = out.get(section).ok_or_else(MessagesError::unavailable)?;
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Array(rows)) => Ok(rows),
        _ => Err(MessagesError::unavailable()),
    }
}

/// `hex(blob)` back to bytes; anything that is not hex is no bytes.
fn unhex(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return Vec::new();
    }
    let digit = |b: u8| (b as char).to_digit(16);
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        match (digit(pair[0]), digit(pair[1])) {
            (Some(high), Some(low)) => out.push((high * 16 + low) as u8),
            _ => return Vec::new(),
        }
    }
    out
}

fn string(row: &Value, key: &str) -> Option<String> {
    row.get(key)?.as_str().map(str::to_string)
}

fn number(row: &Value, key: &str) -> Option<i64> {
    let value = row.get(key)?;
    value.as_i64().or_else(|| value.as_f64().map(|f| f as i64))
}

fn flag(row: &Value, key: &str) -> bool {
    number(row, key).is_some_and(|n| n != 0)
}

/// One message row of the history or originals queries.
struct Row {
    guid: String,
    text: Option<String>,
    body: Vec<u8>,
    date: Option<i64>,
    mine: bool,
    files: bool,
    mid: i64,
    balloon: Option<String>,
    payload: Vec<u8>,
    thread: Option<String>,
}

impl Row {
    /// A row without a guid or message id is corrupt and dropped.
    fn from(row: &Value) -> Option<Self> {
        Some(Self {
            guid: string(row, "guid")?,
            text: string(row, "text"),
            body: unhex(&string(row, "body").unwrap_or_default()),
            date: number(row, "date"),
            mine: flag(row, "mine"),
            files: flag(row, "files"),
            mid: number(row, "mid")?,
            balloon: string(row, "balloon"),
            payload: unhex(&string(row, "payload").unwrap_or_default()),
            thread: string(row, "thread").filter(|t| !t.is_empty()),
        })
    }

    fn link(&self) -> Option<super::decode::RichLink> {
        if self.balloon.as_deref() == Some(URL_BALLOON) && !self.payload.is_empty() {
            rich_link(&self.payload)
        } else {
            None
        }
    }
}

/// Each message's shown files, and apart from them the preview pictures of its link.
type Files = HashMap<i64, (Vec<File>, Vec<String>)>;

fn build_files(files: &[Value]) -> Files {
    let mut found = Files::new();
    for row in files {
        let (Some(message), Some(rowid)) = (number(row, "message"), number(row, "id")) else {
            continue;
        };
        let Some(filename) = string(row, "filename").filter(|f| !f.is_empty()) else {
            continue;
        };
        let (shown, previews) = found.entry(message).or_default();
        let label = string(row, "name")
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| file_name(&filename));
        let uti = string(row, "uti").unwrap_or_default();
        if label.ends_with(".pluginPayloadAttachment") || uti.starts_with("dyn.") {
            previews.push(rowid.to_string());
            continue;
        }
        shown.push(File {
            id: rowid.to_string(),
            name: truncate_chars(&label, 255),
            mime: string(row, "mime").unwrap_or_default(),
            size: row
                .get("size")
                .and_then(Value::as_i64)
                .filter(|&size| size > 0),
        });
    }
    found
}

/// Python's `Path(filename).name`: the last component.
fn file_name(path: &str) -> String {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string()
}

fn build_history(out: &HashMap<String, String>) -> Result<Vec<Message>, MessagesError> {
    let newest_first: Vec<Row> = rows(out, "messages")?
        .iter()
        .filter_map(Row::from)
        .collect();
    let reactions = match out.get("reactions") {
        Some(_) => fold_reactions(
            &rows(out, "reactions")?
                .iter()
                .map(|row| Tapback {
                    kind: number(row, "kind"),
                    target: string(row, "target"),
                    emoji: string(row, "emoji"),
                    outgoing: flag(row, "mine"),
                })
                .collect::<Vec<_>>(),
        ),
        None => HashMap::new(),
    };
    let files = match out.get("files") {
        Some(_) => build_files(&rows(out, "files")?),
        None => Files::new(),
    };
    let originals = build_originals(&rows(out, "originals")?, &files);
    let mut messages = Vec::new();
    for row in newest_first.iter().rev() {
        let text = clean_text(row.text.as_deref(), &row.body);
        let (shown, previews) = files.get(&row.mid).cloned().unwrap_or_default();
        let link = row.link().map(|link| {
            let picture = |index: Option<i128>| {
                let index = usize::try_from(index?).ok()?;
                previews.get(index).cloned()
            };
            Link {
                url: link.url,
                title: link.title,
                summary: link.summary,
                site: link.site,
                image: picture(link.image),
                icon: picture(link.icon),
            }
        });
        if text.is_empty() && !row.files && link.is_none() {
            continue;
        }
        messages.push(Message {
            id: row.guid.clone(),
            text,
            is_self: row.mine,
            timestamp: apple_timestamp(row.date),
            attachment: row.files && link.is_none(),
            files: shown,
            link,
            reply_to: row
                .thread
                .as_ref()
                .and_then(|thread| originals.get(thread).cloned()),
            reactions: reactions.get(&row.guid).cloned().unwrap_or_default(),
        });
    }
    Ok(messages)
}

fn build_originals(rows: &[Value], files: &Files) -> HashMap<String, Reply> {
    let mut found = HashMap::new();
    for row in rows.iter().filter_map(Row::from) {
        let text = clean_text(row.text.as_deref(), &row.body);
        let link = row.link();
        let first = files
            .get(&row.mid)
            .and_then(|(shown, _)| shown.first())
            .map(|file| (file.mime.as_str(), file.name.as_str()));
        let text = quote_text(&text, link.as_ref().and_then(|l| l.title.as_deref()), first);
        found.insert(
            row.guid.clone(),
            Reply {
                id: row.guid,
                is_self: row.mine,
                text,
            },
        );
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dot::accounts::{Ran, System};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The link preview of the Python fixture: https://example.com/talk, "Talk structure",
    /// "Gemini", picture index 0 (built by Python's plistlib).
    const TALK: &str = "62706c6973743030d40102030405061f225924617263686976657258246f626a656374735424746f70582476657273696f6e5f100f4e534b657965644172636869766572a807080d16191a1b1c55246e756c6cd2090a0b0c5f1015726963684c696e6b4973506c616365686f6c6465725f1010726963684c696e6b4d65746164617461088002d40e0f1011121314155355524c55696d61676558736974654e616d65557469746c658003800780068005d117185b4e532e72656c617469766580045f101868747470733a2f2f6578616d706c652e636f6d2f74616c6b5e54616c6b207374727563747572655647656d696e69d11d1e5f1026726963684c696e6b496d6167654174746163686d656e7453756273746974757465496e6465781000d1202154726f6f74800112000186a000080011001b0024002900320044004d005300580070008300840086008f0093009900a200a800aa00ac00ae00b000b300bf00c100dc00eb00f200f5011e012001230128012a000000000000020100000000000000230000000000000000000000000000012f";

    const NEEDS_ACCESS_TEXT: &str = "Allow Full Disk Access for the app that launched Clovy in System Settings, then check again.";
    const LINKS_UNREADABLE_TEXT: &str = "Clovy could not read its linked Messages chats.";
    const NO_DIRECT_CHAT_TEXT: &str =
        "Open the existing direct chat in Messages and enter its exact phone number or email.";

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "clovy-imessage-db-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    impl LinkFailure {
        fn into_messages(self) -> MessagesError {
            match self {
                Self::Messages(error) => error,
                Self::Io(error) => panic!("{error}"),
            }
        }
    }

    // A stand-in for `sqlite3` answering by the script it is given.

    type Answer = Box<dyn Fn(&str) -> std::io::Result<Ran> + Send + Sync>;

    struct Canned {
        calls: Mutex<Vec<(Vec<String>, String)>>,
        answer: Answer,
    }

    impl Canned {
        fn new(answer: impl Fn(&str) -> std::io::Result<Ran> + Send + Sync + 'static) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                answer: Box::new(answer),
            })
        }

        fn scripts(&self) -> Vec<String> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(|c| c.1.clone())
                .collect()
        }
    }

    impl Run for Canned {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            stdin: Option<&str>,
            _: Duration,
        ) -> std::io::Result<Ran> {
            assert_eq!(program, SQLITE);
            let script = stdin.expect("the script goes in on stdin").to_string();
            self.calls
                .lock()
                .unwrap()
                .push((args.iter().map(|a| a.to_string()).collect(), script.clone()));
            (self.answer)(&script)
        }
    }

    fn ok(stdout: &str) -> std::io::Result<Ran> {
        Ok(Ran {
            code: Some(0),
            stdout: stdout.as_bytes().to_vec(),
        })
    }

    fn probe_out(columns: &[&str], tables: &[&str], chats: &[(i64, &str)]) -> String {
        let names = |list: &[&str]| {
            serde_json::to_string(&list.iter().map(|n| json!({"name": n})).collect::<Vec<_>>())
                .unwrap()
        };
        let chats: Vec<Value> = chats
            .iter()
            .map(|(r, g)| json!({"rowid": r, "guid": g}))
            .collect();
        format!(
            "@@chat\n[{{\"ROWID\":1}}]\n@@columns\n{}\n@@attachment_columns\n\n@@tables\n{}\n@@direct0\n{}\n",
            names(columns),
            names(tables),
            serde_json::to_string(&chats).unwrap()
        )
    }

    /// A chat.db stand-in file, a linked `fo` and a `Messages` over the canned `sqlite3`.
    struct Canny {
        dir: PathBuf,
        database: PathBuf,
        run: Arc<Canned>,
        messages: Messages,
    }

    fn canny(answer: impl Fn(&str) -> std::io::Result<Ran> + Send + Sync + 'static) -> Canny {
        let dir = temp("canned");
        let database = dir.join("chat.db");
        fs::write(&database, b"not really a database").unwrap();
        fs::write(
            dir.join("imessage.json"),
            r#"{"fo": {"contact": "+15555550123", "guid": "fo-chat"}}"#,
        )
        .unwrap();
        let run = Canned::new(answer);
        let messages = Messages::new(run.clone(), database.clone(), dir.join("imessage.json"));
        Canny {
            dir,
            database,
            run,
            messages,
        }
    }

    const CORE_COLUMNS: [&str; 5] = ["guid", "text", "attributedBody", "date", "is_from_me"];

    /// A `sqlite3` that answers the probe with one chat and the history with these rows.
    fn with_rows(rows: Value, extra: &'static str) -> Canny {
        canny(move |script| {
            if script.contains("@@direct0") {
                ok(&probe_out(&CORE_COLUMNS, &["chat"], &[(1, "fo-chat")]))
            } else {
                ok(&format!("@@messages\n{rows}\n{extra}"))
            }
        })
    }

    #[test]
    fn the_probe_names_the_database_read_only_and_never_splices_a_contact() {
        let c = canny(|_| ok(&probe_out(&CORE_COLUMNS, &["chat"], &[(1, "fo-chat")])));
        let hostile = "a'; .shell touch /tmp/x\n--@b.co";
        c.messages.probe(&["+15555550123", hostile]).ok();
        let calls = c.run.calls.lock().unwrap();
        let (args, script) = &calls[0];
        let real = fs::canonicalize(&c.database).unwrap();
        assert_eq!(args[..2], ["-readonly", "-json"]);
        assert_eq!(args[2], format!("file:{}?mode=ro", uri_path(&real)));
        assert!(!args[2].contains("immutable"));
        assert!(script.starts_with(".timeout 1000\n.bail on\n"));
        assert!(script.contains(&format!(
            "lower(h.id) = CAST(x'{}' AS TEXT)",
            hex(b"+15555550123")
        )));
        assert!(script.contains(&hex(hostile.as_bytes())));
        assert!(!script.contains("touch") && !script.contains("+15555550123"));
        let _ = fs::remove_dir_all(&c.dir);
    }

    #[test]
    fn an_uncommon_path_is_percent_encoded_in_the_uri() {
        assert_eq!(
            uri_path(Path::new(
                "/Users/x/Library/Application Support/Mossline/é#?.db"
            )),
            "/Users/x/Library/Application%20Support/Mossline/%C3%A9%23%3F.db"
        );
    }

    #[test]
    fn history_maps_rows_to_messages_oldest_first() {
        let body = hex(b"\x04\x0bstreamtyped\x81\x84\x08NSString\x01+\x05Hello");
        let rows = json!([
            {"guid": "reply", "text": null, "body": body, "date": 3000000000_i64, "mine": 0,
             "files": 1, "mid": 4, "balloon": null, "payload": "", "thread": "test"},
            {"guid": "test", "text": "Recent Fo message", "body": "", "date": 1000000000, "mine": 1,
             "files": 0, "mid": 1, "balloon": null, "payload": "", "thread": null}
        ]);
        let originals = json!([{"guid": "test", "text": "Recent Fo message", "body": "", "mine": 1,
            "files": 0, "mid": 1, "balloon": null, "payload": ""}]);
        let c = canny(move |script| {
            if script.contains("@@direct0") {
                ok(&probe_out(&CORE_COLUMNS, &["chat"], &[(1, "fo-chat")]))
            } else {
                ok(&format!("@@messages\n{rows}\n@@originals\n{originals}\n"))
            }
        });
        let history = c.messages.history("fo").unwrap();
        let json: Vec<Value> = history.iter().map(Message::to_json).collect();
        assert_eq!(
            json,
            vec![
                json!({"id": "test", "text": "Recent Fo message", "self": true,
                       "timestamp": "2001-01-01T00:00:01+00:00"}),
                json!({"id": "reply", "text": "Hello", "self": false,
                       "timestamp": "2001-01-01T00:00:03+00:00", "attachment": true,
                       "replyTo": {"id": "test", "self": true, "text": "Recent Fo message"}}),
            ]
        );
        // No optional columns: they read as NULL, and there is no tapback or file query.
        let script = &c.run.scripts()[1];
        assert!(script.contains("NULL AS balloon, hex(NULL) AS payload, NULL AS thread"));
        assert!(!script.contains("@@reactions") && !script.contains("@@files"));
        assert!(script.contains("LIMIT 100") && script.contains("j.chat_id = 1 "));
        let _ = fs::remove_dir_all(&c.dir);
    }

    #[test]
    fn corrupt_rows_are_skipped_or_read_as_empty() {
        let rows = json!([
            {"text": "no guid", "mid": 9, "date": 1, "mine": 0, "files": 0},
            {"guid": "no-mid", "text": "x", "date": 1},
            {"guid": "numeric", "text": 42, "body": "zz", "date": "soon", "mine": "yes", "files": 1,
             "mid": 3, "balloon": 7, "payload": "abc", "thread": 5},
            {"guid": "odd-hex", "text": null, "body": "abc", "date": null, "mine": null, "files": 0, "mid": 2},
            {"guid": "ok", "text": "kept", "date": 2.5e9, "mine": 1.0, "files": 0, "mid": 1}
        ]);
        let c = with_rows(rows, "@@originals\n\n");
        let history = c.messages.history("fo").unwrap();
        // "numeric" has no text but has files; "odd-hex" has nothing to show.
        assert_eq!(ids(&history), vec!["ok", "numeric"]);
        assert_eq!(
            history[0].timestamp.as_deref(),
            Some("2001-01-01T00:00:02.500000+00:00")
        );
        assert!(history[0].is_self);
        assert_eq!(history[1].text, "");
        assert!(history[1].attachment && history[1].timestamp.is_none() && !history[1].is_self);
        let _ = fs::remove_dir_all(&c.dir);
    }

    #[test]
    fn a_bad_section_or_a_failed_run_is_temporarily_unavailable() {
        let unavailable = |c: &Canny| {
            let error = c.messages.history("fo").unwrap_err();
            assert_eq!(error, MessagesError::unavailable(), "{error}");
        };
        // The history section is not JSON.
        unavailable(&canny(|script| {
            if script.contains("@@direct0") {
                ok(&probe_out(&CORE_COLUMNS, &["chat"], &[(1, "fo-chat")]))
            } else {
                ok("@@messages\n[{\"guid\": \n@@originals\n\n")
            }
        }));
        // A section the run never reached.
        unavailable(&canny(|script| {
            if script.contains("@@direct0") {
                ok(&probe_out(&CORE_COLUMNS, &["chat"], &[(1, "fo-chat")]))
            } else {
                ok("@@messages\n[]\n")
            }
        }));
        // sqlite3 failing, being killed on its timeout, or never starting.
        for failure in [
            Ok(Ran {
                code: Some(1),
                stdout: b"@@chat\n".to_vec(),
            }),
            Ok(Ran {
                code: None,
                stdout: Vec::new(),
            }),
            Err(std::io::ErrorKind::TimedOut.into()),
            Err(std::io::ErrorKind::NotFound.into()),
        ] {
            let failure = Mutex::new(Some(failure));
            unavailable(&canny(move |_| failure.lock().unwrap().take().unwrap()));
        }
        // A JSON value that is not an array of rows.
        unavailable(&canny(|_| ok("@@chat\n{}\n")));
    }

    #[test]
    fn the_database_missing_never_reaches_sqlite() {
        #[cfg(target_os = "macos")]
        let expected = NOT_FOUND;
        #[cfg(not(target_os = "macos"))]
        let expected = ONLY_MACOS;
        let c = canny(|_| panic!("sqlite3 must not run"));
        fs::remove_file(&c.database).unwrap();
        let error = c.messages.history("fo").unwrap_err();
        assert_eq!(error.message, expected);
        assert!(!error.can_link && !error.needs_access);
        assert_eq!(c.messages.check(&["fo"]).unwrap_err().message, expected);
        // A file where a folder should be is missing too.
        let beyond = Messages::new(
            c.run.clone(),
            c.dir.join("imessage.json/chat.db"),
            c.dir.join("x.json"),
        );
        assert_eq!(beyond.history("fo").unwrap_err().message, expected);
        let _ = fs::remove_dir_all(&c.dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_permission_error_is_the_full_disk_access_row() {
        use std::os::unix::fs::PermissionsExt;
        let c = canny(|_| panic!("sqlite3 must not run"));
        fs::set_permissions(&c.database, fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads anything; the check is only meaningful otherwise.
        if fs::File::open(&c.database).is_err() {
            for error in [
                c.messages.history("fo").unwrap_err(),
                c.messages.check(&["fo"]).unwrap_err(),
                c.messages.selected_guid("fo").unwrap_err(),
                c.messages.attachment_row("fo", "1").unwrap_err(),
                c.messages
                    .link("fo", "+15555550123")
                    .unwrap_err()
                    .into_messages(),
            ] {
                assert!(error.needs_access && !error.can_link);
                assert_eq!(error.message, NEEDS_ACCESS_TEXT);
            }
        }
        fs::set_permissions(&c.database, fs::Permissions::from_mode(0o600)).unwrap();
        // A folder that cannot be searched refuses the stat itself (EACCES).
        let inner = c.dir.join("locked");
        fs::create_dir(&inner).unwrap();
        fs::write(inner.join("chat.db"), b"x").unwrap();
        fs::set_permissions(&inner, fs::Permissions::from_mode(0o000)).unwrap();
        let locked = Messages::new(c.run.clone(), inner.join("chat.db"), c.dir.join("x.json"));
        if fs::metadata(inner.join("chat.db")).is_err() {
            let error = locked.history("fo").unwrap_err();
            assert!(error.needs_access, "{error}");
        }
        fs::set_permissions(&inner, fs::Permissions::from_mode(0o700)).unwrap();
        let _ = fs::remove_dir_all(&c.dir);
    }

    #[test]
    fn the_stamp_cache_skips_sqlite_until_a_watched_file_changes() {
        let rows = json!([{"guid": "a", "text": "one", "body": "", "date": 1000000000, "mine": 0,
            "files": 0, "mid": 1}]);
        let c = with_rows(rows, "@@originals\n\n");
        let first = c.messages.history("fo").unwrap();
        assert_eq!(c.run.scripts().len(), 2);
        assert_eq!(c.messages.history("fo").unwrap(), first);
        assert_eq!(
            c.run.scripts().len(),
            2,
            "unchanged files are not read again"
        );
        // The write-ahead log appearing, then growing.
        let wal = c.dir.join("chat.db-wal");
        fs::write(&wal, b"1").unwrap();
        c.messages.history("fo").unwrap();
        assert_eq!(c.run.scripts().len(), 4);
        fs::write(&wal, b"12").unwrap();
        c.messages.history("fo").unwrap();
        assert_eq!(c.run.scripts().len(), 6);
        // The database itself, and the links file.
        fs::write(&c.database, b"not really a database, grown").unwrap();
        c.messages.history("fo").unwrap();
        assert_eq!(c.run.scripts().len(), 8);
        fs::write(
            c.dir.join("imessage.json"),
            r#"{"fo": {"contact": "+15555550123", "guid": "fo-chat"}, "boardy": {"contact": "x@y.zz", "guid": "g"}}"#,
        )
        .unwrap();
        c.messages.history("fo").unwrap();
        assert_eq!(c.run.scripts().len(), 10);
        // A failed read is not cached.
        fs::write(c.dir.join("imessage.json"), b"{").unwrap();
        assert_eq!(
            c.messages.history("fo").unwrap_err().message,
            LINKS_UNREADABLE_TEXT
        );
        assert_eq!(
            c.messages.history("fo").unwrap_err().message,
            LINKS_UNREADABLE_TEXT
        );
        let _ = fs::remove_dir_all(&c.dir);
    }

    #[test]
    fn statuses_follow_the_links_and_the_chats() {
        // fo: linked and found; boardy: linked, but now two chats; instinct: not linked.
        let c = canny(|_| {
            ok(&format!(
                "{}@@direct1\n[{{\"rowid\":2,\"guid\":\"b\"}},{{\"rowid\":3,\"guid\":\"c\"}}]\n",
                probe_out(&CORE_COLUMNS, &["chat"], &[(1, "fo-chat")])
            ))
        });
        fs::write(
            c.dir.join("imessage.json"),
            r#"{"fo": {"contact": "+15555550123", "guid": "fo-chat"}, "boardy": {"contact": "+15555550125", "guid": "b"}}"#,
        )
        .unwrap();
        let found = c.messages.check(&["instinct", "fo", "boardy"]).unwrap();
        assert_eq!(
            found[0],
            ("instinct".into(), Some(MessagesError::linkable(NOT_LINKED)))
        );
        assert_eq!(found[1], ("fo".into(), None));
        assert_eq!(
            found[2],
            (
                "boardy".into(),
                Some(MessagesError::linkable(NO_DIRECT_CHAT))
            )
        );
        // One probe covers all three agents, each contact as a hex literal.
        assert_eq!(c.run.scripts().len(), 1);
        assert!(
            c.run.scripts()[0].contains("@@direct1") && !c.run.scripts()[0].contains("@@direct2")
        );
        // The chat under the contact changed.
        fs::write(
            c.dir.join("imessage.json"),
            r#"{"fo": {"contact": "+15555550123", "guid": "old-guid"}}"#,
        )
        .unwrap();
        let found = c.messages.check(&["fo"]).unwrap();
        assert_eq!(found[0].1, Some(MessagesError::linkable(CHAT_CHANGED)));
        // An unreadable links file is each agent's error and is not linkable.
        fs::write(c.dir.join("imessage.json"), b"nope").unwrap();
        for (_, error) in c.messages.check(&["fo", "boardy"]).unwrap() {
            assert_eq!(error, Some(MessagesError::new(LINKS_UNREADABLE_TEXT)));
        }
        let _ = fs::remove_dir_all(&c.dir);
    }

    #[test]
    fn attachment_ids_are_checked_before_anything_runs() {
        let c = canny(|_| panic!("sqlite3 must not run"));
        for bad in ["", "1; rm", "-1", "1234567890123", "١", "1 ", "0x1"] {
            let error = c.messages.attachment_row("fo", bad).unwrap_err();
            assert_eq!(error, MessagesError::new(NOT_IN_CHAT), "{bad:?}");
        }
        let _ = fs::remove_dir_all(&c.dir);
    }

    // The real `sqlite3` over a database built the way the Python tests build it.

    const FIXTURE: &str = "
        CREATE TABLE chat (guid TEXT, style INTEGER, service_name TEXT);
        CREATE TABLE handle (id TEXT);
        CREATE TABLE chat_handle_join (chat_id INTEGER, handle_id INTEGER);
        CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
        CREATE TABLE message (guid TEXT, text TEXT, attributedBody BLOB, date INTEGER,
            is_from_me INTEGER, cache_has_attachments INTEGER, service TEXT,
            associated_message_type INTEGER, item_type INTEGER);
        INSERT INTO chat VALUES ('fo-chat',45,'iMessage'), ('private',45,'iMessage'),
            ('sms',45,'SMS'), ('group',43,'iMessage');
        INSERT INTO handle VALUES ('+15555550123'), ('+15555550124');
        INSERT INTO chat_handle_join VALUES (1,1), (2,2), (3,1), (4,1), (4,2);
        INSERT INTO message VALUES ('test', 'Recent Fo message',NULL,1000000000,1,0,'iMessage',0,0),
            ('unrelated','Unrelated message',NULL,2000000000,0,0,'iMessage',0,0),
            ('reaction','Reaction',NULL,4000000000,0,0,'iMessage',2000,0);
        INSERT INTO chat_message_join VALUES (1,1), (2,2), (1,3);
    ";

    struct Fixture {
        dir: PathBuf,
        database: PathBuf,
        targets: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = temp(name);
            let fixture = Self {
                database: dir.join("chat.db"),
                targets: dir.join("imessage.json"),
                dir,
            };
            fixture.sql(FIXTURE);
            fixture
        }

        /// Runs statements against the fixture with the system `sqlite3`, as a writer.
        fn sql(&self, script: &str) {
            let mut child = Command::new("/usr/bin/sqlite3")
                .arg(&self.database)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            std::io::Write::write_all(&mut child.stdin.take().unwrap(), script.as_bytes()).unwrap();
            let done = child.wait_with_output().unwrap();
            assert!(
                done.status.success(),
                "{}",
                String::from_utf8_lossy(&done.stderr)
            );
        }

        fn messages(&self) -> Messages {
            Messages::new(
                Arc::new(System),
                self.database.clone(),
                self.targets.clone(),
            )
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn ids(history: &[Message]) -> Vec<&str> {
        history.iter().map(|m| m.id.as_str()).collect()
    }

    fn by_id(history: &[Message]) -> HashMap<&str, Value> {
        history
            .iter()
            .map(|m| (m.id.as_str(), m.to_json()))
            .collect()
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_linked_chat_survives_restart_and_syncs_new_rows() {
        let f = Fixture::new("restart");
        f.messages().link("fo", "+15555550123").unwrap();
        let reopened = f.messages();
        assert_eq!(
            reopened.check(&["fo"]).unwrap(),
            vec![("fo".to_string(), None)]
        );
        assert_eq!(ids(&reopened.history("fo").unwrap()), vec!["test"]);
        f.sql(&format!(
            "INSERT INTO message VALUES ('reply',NULL,x'{}',3000000000,0,1,'iMessage',0,0);
             INSERT INTO chat_message_join VALUES (1,4);",
            hex(b"\x04\x0bstreamtyped\x81\x84\x08NSString\x01+\x05Hello")
        ));
        let newest = reopened.history("fo").unwrap().pop().unwrap();
        assert_eq!(
            newest.to_json(),
            json!({"id": "reply", "text": "Hello", "self": false,
                   "timestamp": "2001-01-01T00:00:03+00:00", "attachment": true})
        );
        assert_eq!(
            reopened.history("instinct").unwrap_err(),
            MessagesError::linkable(NOT_LINKED)
        );
        match reopened.link("instinct", "+15555550123") {
            Err(LinkFailure::Messages(error)) => assert_eq!(error.message, ALREADY_LINKED),
            other => panic!("{other:?}"),
        }
        let text = fs::read_to_string(&f.targets).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&text).unwrap(),
            json!({"fo": {"contact": "+15555550123", "guid": "fo-chat"}})
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn tapbacks_attach_to_their_message_and_removals_take_them_off() {
        let f = Fixture::new("tapbacks");
        let messages = f.messages();
        messages.link("fo", "+15555550123").unwrap();
        f.sql("
            ALTER TABLE message ADD COLUMN associated_message_guid TEXT;
            ALTER TABLE message ADD COLUMN associated_message_emoji TEXT;
            INSERT INTO message VALUES ('second','Second',NULL,1500000000,1,0,'iMessage',0,0,NULL,NULL),
                ('eyes',NULL,NULL,1600000000,0,0,'iMessage',2006,0,'p:0/test','👀'),
                ('check',NULL,NULL,1700000000,0,0,'iMessage',2006,0,'p:0/test','✅'),
                ('liked',NULL,NULL,1800000000,0,0,'iMessage',2001,0,'p:0/second',NULL),
                ('mine',NULL,NULL,1810000000,1,0,'iMessage',2000,0,'p:0/second',NULL),
                ('unliked',NULL,NULL,1900000000,0,0,'iMessage',3001,0,'p:0/second',NULL),
                ('sticker',NULL,NULL,1950000000,0,0,'iMessage',2007,0,'p:0/test',NULL);
            INSERT INTO chat_message_join VALUES (1,4), (1,5), (1,6), (1,7), (1,8), (1,9), (1,10);
        ");
        let history = messages.history("fo").unwrap();
        assert_eq!(ids(&history), vec!["test", "second"]);
        assert_eq!(
            history[0].to_json()["reactions"],
            json!([{"emoji": "✅", "self": false}])
        );
        assert_eq!(
            history[1].to_json()["reactions"],
            json!([{"emoji": "❤️", "self": true}])
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn link_previews_and_attachments_come_with_their_message() {
        let f = Fixture::new("previews");
        let messages = f.messages();
        messages.link("fo", "+15555550123").unwrap();
        f.sql(&format!(
            "ALTER TABLE message ADD COLUMN balloon_bundle_id TEXT;
             ALTER TABLE message ADD COLUMN payload_data BLOB;
             CREATE TABLE attachment (filename TEXT, mime_type TEXT, transfer_name TEXT,
                 total_bytes INTEGER, uti TEXT, hide_attachment INTEGER);
             CREATE TABLE message_attachment_join (message_id INTEGER, attachment_id INTEGER);
             INSERT INTO attachment VALUES
                 ('/A/deck.pdf','application/pdf','deck.pdf',8,'com.adobe.pdf',0),
                 ('/A/photo.png','image/png','photo.png',24,'public.png',0),
                 ('/A/x.pluginPayloadAttachment',NULL,'x.pluginPayloadAttachment',0,'dyn.abc',0),
                 ('/outside/secret.png','image/png','secret.png',8,'public.png',0),
                 ('/A/hidden.png','image/png','hidden.png',8,'public.png',1),
                 (NULL,'image/png','nameless.png',8,'public.png',0);
             INSERT INTO message_attachment_join VALUES (4,1), (5,2), (6,3), (7,4), (5,5), (5,6);
             INSERT INTO message VALUES ('deck','',NULL,1100000000,0,1,'iMessage',0,0,NULL,NULL),
                 ('photo','',NULL,1200000000,0,1,'iMessage',0,0,NULL,NULL),
                 ('link','https://example.com/t',NULL,1300000000,1,1,'iMessage',0,0,'{URL_BALLOON}',x'{TALK}'),
                 ('escape','',NULL,1400000000,0,1,'iMessage',0,0,NULL,NULL);
             INSERT INTO chat_message_join VALUES (1,4), (1,5), (1,6), (1,7), (2,2);"
        ));
        let history = messages.history("fo").unwrap();
        let by_id = by_id(&history);
        assert_eq!(
            by_id["deck"]["attachments"],
            json!([{"id": "1", "name": "deck.pdf", "mime": "application/pdf", "size": 8}])
        );
        // A hidden file and a file with no name on disk are not shown.
        assert_eq!(
            by_id["photo"]["attachments"],
            json!([{"id": "2", "name": "photo.png", "mime": "image/png", "size": 24}])
        );
        assert_eq!(
            by_id["link"]["link"],
            json!({"url": "https://example.com/talk", "title": "Talk structure",
                   "site": "Gemini", "image": "3"})
        );
        assert!(by_id["link"].get("attachment").is_none());
        assert!(by_id["link"].get("attachments").is_none());
        assert_eq!(
            by_id["escape"]["attachments"][0]["name"],
            json!("secret.png")
        );
        // Attachment rows belong to this chat only; the file rules are for the route.
        assert_eq!(
            messages.attachment_row("fo", "1").unwrap(),
            AttachmentRow {
                filename: "/A/deck.pdf".into(),
                mime: "application/pdf".into(),
                name: "deck.pdf".into()
            }
        );
        // 99 is not in the chat, 6 has no file name, 1; rm is not an id.
        for id in ["99", "6", "1; rm"] {
            assert_eq!(
                messages.attachment_row("fo", id).unwrap_err().message,
                NOT_IN_CHAT,
                "{id}"
            );
        }
        assert_eq!(
            messages.attachment_row("boardy", "1").unwrap_err(),
            MessagesError::linkable(NOT_LINKED)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn inline_replies_carry_the_message_they_answer_from_the_same_chat_only() {
        let f = Fixture::new("replies");
        let messages = f.messages();
        messages.link("fo", "+15555550123").unwrap();
        f.sql("
            ALTER TABLE message ADD COLUMN thread_originator_guid TEXT;
            INSERT INTO message VALUES ('answer','Here you go',NULL,1100000000,0,0,'iMessage',0,0,'test'),
                ('sneaky','Reply',NULL,1200000000,0,0,'iMessage',0,0,'unrelated');
            INSERT INTO chat_message_join VALUES (1,4), (1,5);
        ");
        let history = messages.history("fo").unwrap();
        let by_id = by_id(&history);
        assert_eq!(
            by_id["answer"]["replyTo"],
            json!({"id": "test", "self": true, "text": "Recent Fo message"})
        );
        assert!(by_id["sneaky"].get("replyTo").is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn boardy_links_to_its_own_chat_and_two_chats_for_one_handle_block_delivery() {
        let f = Fixture::new("boardy");
        f.sql("
            INSERT INTO chat VALUES ('boardy-chat',45,'iMessage');
            INSERT INTO handle VALUES ('+15555550125');
            INSERT INTO chat_handle_join VALUES (5,3);
            INSERT INTO message VALUES ('boardy-reply','Boardy reply',NULL,5000000000,0,0,'iMessage',0,0);
            INSERT INTO chat_message_join VALUES (5,4);
        ");
        let messages = f.messages();
        messages.link("fo", "+15555550123").unwrap();
        let found = messages.check(&["fo", "boardy"]).unwrap();
        assert_eq!(found[1].1, Some(MessagesError::linkable(NOT_LINKED)));
        messages
            .link(
                "boardy",
                &crate::imessage::decode::contact_id("+1 (555) 555-0125"),
            )
            .unwrap();
        assert!(messages
            .check(&["fo", "boardy"])
            .unwrap()
            .iter()
            .all(|(_, e)| e.is_none()));
        assert_eq!(
            ids(&messages.history("boardy").unwrap()),
            vec!["boardy-reply"]
        );
        assert_eq!(ids(&messages.history("fo").unwrap()), vec!["test"]);
        assert_eq!(messages.selected_guid("boardy").unwrap(), "boardy-chat");
        // A second direct chat appears for the same handle: nothing resolves any more.
        f.sql(
            "
            INSERT INTO chat VALUES ('boardy-twin',45,'iMessage');
            INSERT INTO chat_handle_join VALUES (6,3);
        ",
        );
        let blocked = MessagesError::linkable(NO_DIRECT_CHAT);
        assert_eq!(messages.selected_guid("boardy").unwrap_err(), blocked);
        assert_eq!(messages.history("boardy").unwrap_err(), blocked);
        assert_eq!(messages.check(&["boardy"]).unwrap()[0].1, Some(blocked));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_contact_with_quotes_and_unicode_resolves_safely() {
        let f = Fixture::new("quotes");
        f.sql(
            "
            INSERT INTO handle VALUES ('O''Brien+x@Exämple.com'), ('Ä@Example.com');
            INSERT INTO chat VALUES ('quote-chat',45,'iMessage'), ('umlaut-chat',45,'iMessage');
            INSERT INTO chat_handle_join VALUES (5,3), (6,4);
        ",
        );
        let messages = f.messages();
        messages.link("fo", "o'brien+x@exämple.com").unwrap();
        assert_eq!(messages.selected_guid("fo").unwrap(), "quote-chat");
        // SQLite's lower() is ASCII-only, so a stored capital umlaut never equals the
        // lower-cased contact; Python behaves the same.
        let error = messages
            .link("boardy", "ä@example.com")
            .unwrap_err()
            .into_messages();
        assert_eq!(error.message, NO_DIRECT_CHAT_TEXT);
        // A NUL never reaches the shell and matches nothing.
        let error = messages
            .link("boardy", "a\0b@c.co")
            .unwrap_err()
            .into_messages();
        assert_eq!(error.message, NO_DIRECT_CHAT_TEXT);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_window_holds_the_newest_hundred_and_odd_rows_do_not_break_it() {
        let f = Fixture::new("window");
        let messages = f.messages();
        messages.link("fo", "+15555550123").unwrap();
        f.sql("
            WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 150)
            INSERT INTO message SELECT 'm' || i, 'text ' || i, NULL, 1000000000 + i * 1000000000,
                0, 0, 'iMessage', 0, 0 FROM n;
            INSERT INTO chat_message_join SELECT 1, ROWID FROM message WHERE guid LIKE 'm%';
            INSERT INTO message VALUES ('nulldate','No date',NULL,NULL,0,0,'iMessage',0,0),
                ('zero','Zero',NULL,0,0,0,'iMessage',0,0),
                ('future','Future',NULL,9223372036854775807,0,0,'iMessage',0,0),
                ('past','Past',NULL,-9223372036854775808,0,0,'iMessage',0,0),
                ('garbage','',x'040b73747265616d74797065648184084e53537472696e67012b09ff',5,0,0,'iMessage',0,0),
                ('sms','Wrong service',NULL,6,0,0,'SMS',0,0),
                ('status','Group event',NULL,7,0,0,'iMessage',0,1),
                ('control','Tab	quote\" and \\ é 😀',NULL,8,0,0,'iMessage',0,0);
            INSERT INTO chat_message_join SELECT 1, ROWID FROM message WHERE guid IN
                ('nulldate','zero','future','past','garbage','sms','status','control');
        ");
        let history = messages.history("fo").unwrap();
        assert_eq!(history.len(), 100);
        // Newest by date: the odd rows with small or NULL dates fall outside the 100.
        assert_eq!(history[0].id, "m52");
        assert_eq!(history[98].id, "m150");
        let last = &history[99];
        assert_eq!(last.id, "future");
        assert_eq!(
            last.timestamp.as_deref(),
            Some("2293-04-11T23:47:16.854775+00:00")
        );
        // With only the odd rows left in the chat they all read.
        f.sql("DELETE FROM chat_message_join WHERE message_id IN (SELECT ROWID FROM message WHERE guid LIKE 'm%');");
        let history = messages.history("fo").unwrap();
        let by_id: HashMap<&str, &Message> = history.iter().map(|m| (m.id.as_str(), m)).collect();
        assert_eq!(by_id["nulldate"].timestamp, None);
        assert_eq!(by_id["zero"].timestamp, None);
        assert_eq!(
            by_id["past"].timestamp.as_deref(),
            Some("1708-09-22T00:12:43.145224+00:00")
        );
        assert_eq!(by_id["control"].text, "Tab\tquote\" and \\ é 😀");
        // Unreadable text and no files shows nothing; other services and events never show.
        for hidden in ["garbage", "sms", "status", "reaction"] {
            assert!(!by_id.contains_key(hidden), "{hidden}");
        }
    }

    struct Counting(AtomicUsize);

    impl Run for Counting {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            stdin: Option<&str>,
            timeout: Duration,
        ) -> std::io::Result<Ran> {
            self.0.fetch_add(1, Ordering::SeqCst);
            System.run(program, args, stdin, timeout)
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn real_reads_are_cached_until_the_database_changes() {
        let f = Fixture::new("cache");
        let counting = Arc::new(Counting(AtomicUsize::new(0)));
        let messages = Messages::new(counting.clone(), f.database.clone(), f.targets.clone());
        messages.link("fo", "+15555550123").unwrap();
        let calls = || counting.0.load(Ordering::SeqCst);
        let before = calls();
        let first = messages.history("fo").unwrap();
        assert_eq!(calls() - before, 2);
        assert_eq!(messages.history("fo").unwrap(), first);
        assert_eq!(calls() - before, 2);
        f.sql("INSERT INTO message VALUES ('later','Later',NULL,5000000000,0,0,'iMessage',0,0); INSERT INTO chat_message_join VALUES (1,4);");
        assert_eq!(ids(&messages.history("fo").unwrap()), vec!["test", "later"]);
        assert_eq!(calls() - before, 4);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_broken_schema_or_file_is_temporarily_unavailable() {
        let f = Fixture::new("schema");
        let messages = f.messages();
        messages.link("fo", "+15555550123").unwrap();
        // A missing required column breaks the read, as in Python.
        f.sql("ALTER TABLE message DROP COLUMN item_type;");
        assert_eq!(
            messages.history("fo").unwrap_err(),
            MessagesError::unavailable()
        );
        let broken = Fixture::new("nochat");
        broken.sql("DROP TABLE chat;");
        assert_eq!(
            broken.messages().check(&["fo"]).unwrap_err(),
            MessagesError::unavailable()
        );
        // Not a database at all.
        fs::write(
            &broken.database,
            b"this is not a sqlite file, just text padding.....",
        )
        .unwrap();
        assert_eq!(
            broken.messages().check(&["fo"]).unwrap_err(),
            MessagesError::unavailable()
        );
    }
}
