//! Dot's chats, served by the core itself: one entry per signed-in
//! ChatGPT account, its Dot room from the account's saved room state, its live messages
//! from ChatGPT's messages endpoint, its older pages and on-disk archive, its open questions,
//! its files, and the long-poll the window waits on for changes.
//!
//! Ports the account, archive, card and file rules of the Python Dot service and `DotConversation` in
//! the removed `agent-hub/dot_matrix.py` and `open_private_file` in `agent-hub/local_files.py`; those
//! were the reference. What Python read from Matrix comes from ChatGPT here, with the same
//! history mapper for live and older messages, so ids are `dot-history:<chatgpt id>` in both.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use super::accounts::{self, AccountError, Accounts, Run, Status};
use super::chatgpt::{self, ChatGpt, Cursor, Error};
use super::history;
use super::live::{self, Dial, Signal, Sink, Timing};

pub mod features;
pub mod signin;

pub const ATTACHMENT_LIMIT: usize = 20 << 20;
pub const FILE_LIMIT: usize = 50 << 20;
const ARCHIVE_VERSION: i64 = 2;
/// The live window holds the newest this many messages.
const LIVE_LIMIT: usize = 100;
/// ChatGPT pages hold at most `history::PAGE` (32) messages; a larger limit is a 422.
const LIVE_PAGES: usize = 4;
const VERIFY_EVERY: Duration = Duration::from_secs(300);
const RECHECK_FAILED: Duration = Duration::from_secs(60);
/// How long the first check of a room may hold up `/api/status`.
const FIRST_CHECK: Duration = Duration::from_secs(5);
/// A live page read this recently is served again while the socket is up and nothing
/// changed since.
const LIVE_FRESH: Duration = Duration::from_secs(30);
pub const UPDATES_WAIT: Duration = Duration::from_secs(15);
const LOG_LIMIT: usize = 512;
pub const CURSOR_LIMIT: usize = 512;
const IMPORTED: &str = "core-import.json";

pub const NO_LONGER_LINKED: &str = "This Dot account is no longer linked.";
pub const CONNECT_EXISTING: &str = "Connect your existing Dot in Settings.";
pub const REFRESH_FAILED: &str = "Could not refresh the Dot conversation.";
pub const LINK_FIRST: &str = "Link a Dot before starting live sync.";
pub const CONNECT_OLDER: &str = "Connect Dot to load older messages.";
pub const DOT_CHANGED: &str = "The linked Dot changed. Reload the chat.";
pub const OLDER_FAILED: &str = "Could not load and cache older Dot messages. Try again.";
pub const BAD_HISTORY_CURSOR: &str = "The message history cursor is invalid. Reload the Dot chat.";
pub const NOT_WAITING: &str = "That question is no longer waiting for you.";
pub const IN_CHATGPT: &str = "Answer this one in ChatGPT.";
pub const CHANGED_ANSWER: &str =
    "The Dot account changed. Check the active chat before answering again.";
pub const CHANGED_SEND: &str =
    "The Dot account changed. Check the active chat before sending again.";
pub const CANNOT_OPEN: &str = "Clovy cannot open this file. Open it in ChatGPT.";
pub const FILE_TOO_LARGE: &str = "This file is larger than 50 MiB. Open it in ChatGPT.";
/// Python said "The local Matrix server did not send the file"; there is no Matrix now.
pub const FILE_NOT_SENT: &str = "ChatGPT did not send the file. Try again.";
/// Python's texts named the local Matrix server, which the core does not have.
pub const UPLOAD_SIZE: &str = "ChatGPT rejected this file size. Try a smaller file.";
pub const UPLOAD_FAILED: &str = "Could not upload the attachment to ChatGPT.";
/// New: ChatGPT answered a send with a refusal (not a failure that may have delivered).
pub const SEND_REFUSED: &str =
    "ChatGPT did not accept this message. Check the conversation before retrying.";
/// New: an answer to a question could not be confirmed.
pub const CARD_FAILED: &str =
    "Could not send this answer to ChatGPT. Check the chat before answering again.";
pub const SIGN_IN: &str = "Sign in with the ChatGPT account that owns your Dot.";
pub const WAITING: &str = "The bridge is creating your Dot conversation.";
/// New: the core reads its sign-ins at start, before anything else is known.
pub const STARTING: &str = "Loading your ChatGPT sign-ins.";
/// New: Python said "Syncing through the local Dots bridge.", which no longer runs.
pub const SYNCING: &str = "Syncing with ChatGPT.";
pub const CHECKING: &str = "Checking your Dot with ChatGPT.";
pub const UNVERIFIED: &str = "The Dot room could not be verified.";

/// A file to send: its name, media type and bytes.
pub type Upload = (String, String, Vec<u8>);

/// A failure the window shows: `{"error": text}` with `status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DotError {
    pub status: u16,
    pub text: String,
}

fn refuse(text: &str) -> DotError {
    DotError {
        status: 409,
        text: text.into(),
    }
}

fn bad(text: &str) -> DotError {
    DotError {
        status: 400,
        text: text.into(),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `route_of`: `dot` for the primary account, else `dot-` and the first 24 hex of the
/// sha256 of its login id.
pub fn route_of(login: &str, primary: Option<&str>) -> String {
    if Some(login) == primary {
        "dot".into()
    } else {
        format!("dot-{}", &sha256_hex(login)[..24])
    }
}

/// Whether `route` is a Dot route (`dot` or `dot-<24 hex>`).
pub fn is_route(route: &str) -> bool {
    route == "dot"
        || route.strip_prefix("dot-").is_some_and(|hex| {
            hex.len() == 24 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

/// What the service needs from the machine. Tests point every part at fakes.
pub struct Config {
    /// `~/Library/Application Support/Mossline/dot`.
    pub dir: PathBuf,
    pub backend: String,
    /// Runs `xattr` and `open` for files.
    pub run: Arc<dyn Run>,
    pub timing: Timing,
    /// How long a responding heartbeat shows Dot as typing.
    pub typing_hold: Duration,
    /// The socket addresses; `None` asks ChatGPT.
    pub dial: Option<Arc<dyn Dial>>,
    pub retry_delay: Duration,
    /// ChatGPT's `webview.asar`, for its characters; `None` finds the installed app.
    pub asar: Option<PathBuf>,
    /// One second of a device-code poll interval.
    pub poll_unit: Duration,
}

impl Config {
    pub fn live(dir: PathBuf) -> Self {
        Self {
            dir,
            backend: chatgpt::BACKEND.into(),
            run: Arc::new(accounts::System),
            timing: Timing::default(),
            typing_hold: Duration::from_secs(3),
            dial: None,
            retry_delay: Duration::from_secs(1),
            asar: None,
            poll_unit: Duration::from_secs(1),
        }
    }
}

/// A room ChatGPT confirmed.
#[derive(Debug, Clone)]
struct Room {
    messaging: String,
    state: Value,
    human: String,
    name: String,
    /// The Dot's profile id (`/tbo/<dot>`).
    dot: String,
    /// Its picture as ChatGPT lists the Dot's member, and what identifies it.
    avatar_url: String,
    avatar_id: String,
}

#[derive(Debug, Clone)]
enum Check {
    Ok,
    SignedOut,
    Unverified,
    Unreachable,
}

struct Cache {
    generation: u64,
    at: Instant,
    rows: Vec<Value>,
    messages: Vec<Value>,
}

/// One route's account and what the core knows of its Dot.
struct Conv {
    login: String,
    /// The key of the chosen room in the account's saved rooms.
    room: Option<String>,
    /// That room's saved state.
    saved: Value,
    /// The last good check, and the last outcome.
    good: Option<Room>,
    check: Option<Check>,
    checked_at: Option<Instant>,
    checking: bool,
    /// Bumped whenever the live messages may have changed.
    generation: u64,
    cache: Option<Cache>,
    typing: bool,
    typing_until: Instant,
    archive: Option<Value>,
}

#[derive(Debug, Clone)]
enum Change {
    Changed(String),
    Typing(String, bool),
}

#[derive(Default)]
struct State {
    loaded: bool,
    failure: Option<String>,
    convs: BTreeMap<String, Conv>,
    numbers: BTreeMap<String, u64>,
    seq: u64,
    log: VecDeque<(u64, Change)>,
    sockets: HashMap<String, live::Live>,
    up: HashSet<String>,
    labels: BTreeMap<String, String>,
}

pub struct Service {
    accounts: Arc<Accounts>,
    http: reqwest::Client,
    config: Config,
    on_status: Box<dyn Fn() + Send + Sync>,
    state: Mutex<State>,
    seq: tokio::sync::watch::Sender<u64>,
    archive_lock: tokio::sync::Mutex<()>,
    boot: String,
    me: Weak<Service>,
    characters: super::characters::Characters,
    looks: Mutex<features::Looks>,
    sign_in: Mutex<signin::SignIn>,
    /// Held while `clovy-kept-characters.json` or `links.json` is rewritten.
    kept_lock: Mutex<()>,
}

/// Passes an account's socket signals to the service, if it is still there.
struct Signals(Weak<Service>);

impl Sink for Signals {
    fn signal(&self, login: &str, signal: Signal) {
        if let Some(service) = self.0.upgrade() {
            service.on_signal(login, signal);
        }
    }

    fn connected(&self, login: &str, up: bool) {
        if let Some(service) = self.0.upgrade() {
            let mut state = lock(&service.state);
            if up {
                state.up.insert(login.into());
            } else {
                state.up.remove(login);
                for conv in state.convs.values_mut().filter(|c| c.login == login) {
                    conv.generation += 1;
                }
            }
        }
    }

    fn signed_out(&self, login: &str) {
        if let Some(service) = self.0.upgrade() {
            let _ = login;
            service.labels_changed();
        }
    }
}

/// Reads the accounts Agent Hub's Dot had (the bridge's `bridge.db`, `links.json` and the old
/// Keychain items) into the core's vault, once: a marker file records that it ran. Accounts
/// the vault already holds are kept as they are. Returns how many were added.
pub fn import_once(
    accounts: &Accounts,
    run: Arc<dyn Run>,
    dir: &Path,
) -> Result<usize, AccountError> {
    let marker = dir.join(IMPORTED);
    if marker.exists() {
        return Ok(0);
    }
    let bridge = dir.join("bridge.db");
    if !bridge.exists() {
        return Ok(0);
    }
    let have = accounts.logins()?;
    let found = accounts::import_from_disk(run, &bridge, &dir.join("links.json"))?;
    let mut added = 0;
    for account in found.accounts {
        if have.contains(&account.login) {
            continue;
        }
        accounts.insert(account)?;
        added += 1;
    }
    let note = json!({"imported": added, "skipped": found.skipped.len()});
    accounts::write_private(&marker, note.to_string().as_bytes())
        .map_err(|_| AccountError::Keychain)?;
    Ok(added)
}

/// The room an account's Dot lives in: its only saved room, else the one linked last.
fn choose_room(rooms: &BTreeMap<String, Value>) -> Option<String> {
    rooms
        .iter()
        .max_by_key(|(_, state)| {
            state
                .get("linked")
                .and_then(|linked| history::instant(linked).ok().flatten())
                .map_or((i64::MIN, 0), |at| (at.seconds, at.nanos))
        })
        .map(|(room, _)| room.clone())
}

/// `account_numbers`: the primary is 1; every other keeps the number it got when first seen.
fn account_numbers(dir: &Path, routes: &[String]) -> BTreeMap<String, u64> {
    let path = dir.join("account-order.json");
    let saved: Value = std::fs::read(&path)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or(Value::Null);
    let mut order: Vec<String> = saved
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .filter(|route| *route != "dot")
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let mut fresh: Vec<&String> = routes
        .iter()
        .filter(|route| *route != "dot" && !order.contains(route))
        .collect();
    fresh.sort();
    if !fresh.is_empty() {
        order.extend(fresh.into_iter().cloned());
        let _ = accounts::write_private(&path, json!(order).to_string().as_bytes());
    }
    let mut numbers = BTreeMap::from([("dot".to_string(), 1)]);
    for (index, route) in order.into_iter().enumerate() {
        numbers.insert(route, index as u64 + 2);
    }
    numbers
}

fn linked_key(state: &Value) -> (i64, i64) {
    state
        .get("linked")
        .filter(|v| !v.is_null())
        .and_then(|linked| history::instant(linked).ok().flatten())
        .map_or((-1 << 62, 0), |at| (at.seconds, at.nanos))
}

fn entry(label: &str, detail: &str, ready: bool) -> Map<String, Value> {
    let mut found = Map::new();
    found.insert("label".into(), json!(label));
    found.insert("detail".into(), json!(detail));
    found.insert("ready".into(), json!(ready));
    found
}

fn sign_in_text(error: &Error) -> Option<String> {
    match error {
        Error::SignIn(error) => Some(error.to_string()),
        _ => None,
    }
}

impl Service {
    pub fn new(
        accounts: Arc<Accounts>,
        http: reqwest::Client,
        config: Config,
        on_status: Box<dyn Fn() + Send + Sync>,
    ) -> Arc<Self> {
        let characters = super::characters::Characters::new(config.asar.clone());
        Arc::new_cyclic(|me| Self {
            accounts,
            http,
            characters,
            looks: Mutex::new(features::Looks::default()),
            sign_in: Mutex::new(signin::SignIn::default()),
            kept_lock: Mutex::new(()),
            config,
            on_status,
            state: Mutex::new(State::default()),
            seq: tokio::sync::watch::channel(0).0,
            archive_lock: tokio::sync::Mutex::new(()),
            boot: accounts::random_hex(6),
            me: me.clone(),
        })
    }

    /// At start: import once, read the accounts, open their sockets, check their rooms.
    pub async fn boot(self: Arc<Self>) {
        let me = self.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            let imported = import_once(&me.accounts, me.config.run.clone(), &me.config.dir);
            me.load();
            if let Err(error) = imported {
                let mut state = lock(&me.state);
                if state.convs.is_empty() {
                    state.failure = Some(error.to_string());
                }
            }
        })
        .await;
        if loaded.is_err() {
            lock(&self.state).loaded = true;
        }
        self.start_live();
        (self.on_status)();
        let _ = self.statuses().await;
    }

    /// Reads the signed-in accounts and their saved rooms into routes.
    pub fn load(&self) {
        let logins = match self.accounts.logins() {
            Ok(logins) => logins,
            Err(error) => {
                let mut state = lock(&self.state);
                state.failure = Some(error.to_string());
                state.loaded = true;
                return;
            }
        };
        let primary_path = self.config.dir.join("primary-account.json");
        let mut primary = std::fs::read(&primary_path)
            .ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .and_then(|saved| saved.get("id").and_then(Value::as_str).map(String::from));
        if primary.is_none() {
            if let Some(first) = logins.first() {
                primary = Some(first.clone());
                let _ = accounts::write_private(
                    &primary_path,
                    json!({"id": first}).to_string().as_bytes(),
                );
            }
        }
        let mut convs = BTreeMap::new();
        for login in logins {
            let route = route_of(&login, primary.as_deref());
            let rooms = self
                .accounts
                .account(&login)
                .map(|account| account.rooms)
                .unwrap_or_default();
            let room = choose_room(&rooms);
            let saved = room
                .as_ref()
                .and_then(|room| rooms.get(room).cloned())
                .unwrap_or(Value::Null);
            convs.insert(
                route,
                Conv {
                    login,
                    room,
                    saved,
                    good: None,
                    check: None,
                    checked_at: None,
                    checking: false,
                    generation: 0,
                    cache: None,
                    typing: false,
                    typing_until: Instant::now(),
                    archive: None,
                },
            );
        }
        let routes: Vec<String> = convs.keys().cloned().collect();
        let numbers = account_numbers(&self.config.dir, &routes);
        let mut state = lock(&self.state);
        state.convs = convs;
        state.numbers = numbers;
        state.loaded = true;
    }

    fn client(&self, login: &str) -> ChatGpt {
        ChatGpt::new(self.http.clone(), self.accounts.clone(), login)
            .with_base(&self.config.backend)
            .with_retry_delay(self.config.retry_delay)
    }

    fn dial(&self) -> Arc<dyn Dial> {
        if let Some(dial) = &self.config.dial {
            return dial.clone();
        }
        let (http, accounts, backend) = (
            self.http.clone(),
            self.accounts.clone(),
            self.config.backend.clone(),
        );
        Arc::new(live::ChatGptDial(Arc::new(move |login: &str| {
            ChatGpt::new(http.clone(), accounts.clone(), login).with_base(&backend)
        })))
    }

    /// One socket per account that has a Dot room.
    pub fn start_live(&self) {
        let dial = self.dial();
        let sink: Arc<dyn Sink> = Arc::new(Signals(self.me.clone()));
        let mut state = lock(&self.state);
        let logins: Vec<String> = state
            .convs
            .values()
            .filter(|conv| conv.room.is_some())
            .map(|conv| conv.login.clone())
            .collect();
        for login in logins {
            if let std::collections::hash_map::Entry::Vacant(slot) = state.sockets.entry(login) {
                let socket =
                    live::spawn(slot.key(), dial.clone(), sink.clone(), self.config.timing);
                slot.insert(socket);
            }
        }
    }

    fn push(&self, state: &mut State, change: Change) {
        state.seq += 1;
        let seq = state.seq;
        state.log.push_back((seq, change));
        while state.log.len() > LOG_LIMIT {
            state.log.pop_front();
        }
        self.seq.send_replace(seq);
    }

    fn on_signal(&self, login: &str, signal: Signal) {
        let mut state = lock(&self.state);
        let Some(route) = state
            .convs
            .iter()
            .find(|(_, conv)| conv.login == login)
            .map(|(route, _)| route.clone())
        else {
            return;
        };
        let hold = self.config.typing_hold;
        let conv = state.convs.get_mut(&route).expect("found above");
        let ours = |room: &str| {
            conv.good
                .as_ref()
                .is_some_and(|good| good.messaging == room)
                || conv.room.as_deref() == Some(room)
                || conv
                    .saved
                    .pointer("/profile/messaging_room_id")
                    .and_then(Value::as_str)
                    == Some(room)
        };
        let change = match signal {
            Signal::Resync => {
                conv.generation += 1;
                Some(Change::Changed(route.clone()))
            }
            Signal::Changed { room } if ours(&room) => {
                conv.generation += 1;
                Some(Change::Changed(route.clone()))
            }
            Signal::Typing {
                room,
                typing,
                source,
            } if ours(&room) => {
                let human = conv
                    .good
                    .as_ref()
                    .map(|good| good.human.clone())
                    .or_else(|| {
                        conv.saved
                            .get("human_member")
                            .and_then(Value::as_str)
                            .map(String::from)
                    });
                if source.is_some() && source == human {
                    None // the person typing in ChatGPT, not Dot
                } else if typing {
                    let until = Instant::now() + hold;
                    conv.typing_until = until;
                    if let Some(me) = self.me.upgrade() {
                        let route = route.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep_until(until).await;
                            me.expire_typing(&route);
                        });
                    }
                    (!conv.typing).then(|| {
                        conv.typing = true;
                        Change::Typing(route.clone(), true)
                    })
                } else {
                    conv.typing.then(|| {
                        conv.typing = false;
                        Change::Typing(route.clone(), false)
                    })
                }
            }
            _ => None,
        };
        if let Some(change) = change {
            self.push(&mut state, change);
        }
    }

    fn expire_typing(&self, route: &str) {
        let mut state = lock(&self.state);
        let Some(conv) = state.convs.get_mut(route) else {
            return;
        };
        if conv.typing && Instant::now() >= conv.typing_until {
            conv.typing = false;
            self.push(&mut state, Change::Typing(route.into(), false));
        }
    }

    /// Marks `route`'s live messages stale and tells the window.
    fn changed(&self, route: &str) {
        let mut state = lock(&self.state);
        if let Some(conv) = state.convs.get_mut(route) {
            conv.generation += 1;
            conv.cache = None;
            self.push(&mut state, Change::Changed(route.into()));
        }
    }

    // Rooms.

    fn label_of(&self, conv: &Conv) -> (&'static str, String, bool) {
        match self.accounts.status(&conv.login) {
            Err(_) | Ok(Status::NeedsSignIn) => ("Sign in", accounts::RENEW_SESSION.into(), false),
            Ok(_) => match (&conv.room, &conv.check, &conv.good) {
                (None, _, _) => ("Waiting for Dot", WAITING.into(), false),
                (_, Some(Check::SignedOut), _) => {
                    ("Sign in", accounts::RENEW_SESSION.into(), false)
                }
                (_, Some(_), Some(_)) => {
                    let detail = self.accounts.attention(&conv.login).unwrap_or(SYNCING);
                    ("Connected", detail.into(), true)
                }
                (_, Some(Check::Unreachable), None) => {
                    ("Service unavailable", accounts::NETWORK.into(), false)
                }
                (_, Some(_), None) => ("Service unavailable", UNVERIFIED.into(), false),
                (_, None, _) => ("Checking", CHECKING.into(), false),
            },
        }
    }

    fn labels(&self, state: &State) -> BTreeMap<String, String> {
        state
            .convs
            .iter()
            .map(|(route, conv)| {
                let (label, detail, _) = self.label_of(conv);
                (route.clone(), format!("{label}\0{detail}"))
            })
            .collect()
    }

    /// Publishes `status` when any account's label or detail changed since last time.
    fn labels_changed(&self) {
        let changed = {
            let mut state = lock(&self.state);
            let now = self.labels(&state);
            let changed = now != state.labels;
            state.labels = now;
            changed
        };
        if changed {
            (self.on_status)();
        }
    }

    /// Checks `route`'s room with ChatGPT and records what it found.
    async fn verify(&self, route: &str) -> Option<Check> {
        let (login, room) = {
            let mut state = lock(&self.state);
            let conv = state.convs.get_mut(route)?;
            let room = conv.room.clone()?;
            conv.checking = true;
            (conv.login.clone(), room)
        };
        let found = self.client(&login).room(&room).await;
        let (check, good) = match found {
            Ok(verified) => {
                let messaging = verified
                    .state
                    .pointer("/profile/messaging_room_id")
                    .and_then(Value::as_str)
                    .unwrap_or(&room)
                    .to_string();
                let member = verified
                    .room
                    .get("members")
                    .and_then(Value::as_array)
                    .and_then(|members| {
                        members.iter().find(|member| {
                            member.get("account_user_id").and_then(Value::as_str)
                                == Some(verified.dot_member.as_str())
                        })
                    })
                    .cloned()
                    .unwrap_or(Value::Null);
                let name = member
                    .get("name")
                    .and_then(Value::as_str)
                    .map(|name| history::strip(name).to_string())
                    .unwrap_or_default();
                let dot = verified
                    .state
                    .pointer("/profile/id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let good = Room {
                    messaging,
                    state: verified.state,
                    human: verified.human_member,
                    name,
                    dot,
                    avatar_url: member
                        .get("avatar_url")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    avatar_id: features::avatar_id(&member),
                };
                (Check::Ok, Some(good))
            }
            Err(Error::SignIn(AccountError::NeedsSignIn)) => (Check::SignedOut, None),
            Err(Error::SignIn(_)) => (Check::Unreachable, None),
            Err(_) => (Check::Unverified, None),
        };
        {
            let mut state = lock(&self.state);
            if let Some(conv) = state.convs.get_mut(route).filter(|c| c.login == login) {
                conv.check = Some(check.clone());
                conv.checked_at = Some(Instant::now());
                conv.checking = false;
                if let Some(good) = good {
                    conv.good = Some(good);
                } else if matches!(check, Check::SignedOut) {
                    conv.good = None;
                }
            }
        }
        self.labels_changed();
        Some(check)
    }

    /// The checked room of `route`, checking it first when that is due. `fallback` is the
    /// text when ChatGPT could not confirm it.
    async fn ready(&self, route: &str, fallback: &str) -> Result<(String, Room), DotError> {
        let due = {
            let state = lock(&self.state);
            let Some(conv) = state.convs.get(route) else {
                return Err(refuse(if route == "dot" && state.loaded {
                    CONNECT_EXISTING
                } else {
                    NO_LONGER_LINKED
                }));
            };
            if conv.room.is_none() {
                return Err(refuse(CONNECT_EXISTING));
            }
            if let Ok(Status::NeedsSignIn) = self.accounts.status(&conv.login) {
                return Err(refuse(accounts::RENEW_SESSION));
            }
            let fresh = conv
                .checked_at
                .is_some_and(|at| at.elapsed() < VERIFY_EVERY);
            match (&conv.good, fresh) {
                (Some(good), true) => return Ok((conv.login.clone(), good.clone())),
                _ => true,
            }
        };
        if due {
            let check = self.verify(route).await;
            if let Some(Check::SignedOut) = check {
                return Err(refuse(accounts::RENEW_SESSION));
            }
        }
        let state = lock(&self.state);
        match state.convs.get(route) {
            Some(conv) => match &conv.good {
                Some(good) => Ok((conv.login.clone(), good.clone())),
                None => Err(refuse(fallback)),
            },
            None => Err(refuse(NO_LONGER_LINKED)),
        }
    }

    /// Starts the room checks that are due; waits (briefly) for first ones.
    async fn refresh_checks(&self) {
        let (first, later): (Vec<String>, Vec<String>) = {
            let state = lock(&self.state);
            let mut first = Vec::new();
            let mut later = Vec::new();
            for (route, conv) in &state.convs {
                if conv.room.is_none()
                    || conv.checking
                    || matches!(
                        self.accounts.status(&conv.login),
                        Err(_) | Ok(Status::NeedsSignIn)
                    )
                {
                    continue;
                }
                match (&conv.check, conv.checked_at) {
                    (None, _) | (_, None) => first.push(route.clone()),
                    (Some(Check::Ok), Some(at)) if at.elapsed() >= VERIFY_EVERY => {
                        later.push(route.clone())
                    }
                    (Some(Check::Ok), _) => {}
                    (Some(_), Some(at)) if at.elapsed() >= RECHECK_FAILED => {
                        later.push(route.clone())
                    }
                    _ => {}
                }
            }
            (first, later)
        };
        let Some(me) = self.me.upgrade() else {
            return;
        };
        for route in later {
            let me = me.clone();
            tokio::spawn(async move { me.verify(&route).await });
        }
        let waits: Vec<_> = first
            .into_iter()
            .map(|route| {
                let me = me.clone();
                tokio::spawn(async move { me.verify(&route).await })
            })
            .collect();
        let deadline = Instant::now() + FIRST_CHECK;
        for wait in waits {
            let _ = tokio::time::timeout_at(deadline, wait).await;
        }
    }

    // Status.

    /// The Dot entries of `/api/status`'s `statuses`, from what the core already knows.
    pub async fn statuses(&self) -> Map<String, Value> {
        self.refresh_checks().await;
        let mut state = lock(&self.state);
        let mut found = Map::new();
        if !state.loaded {
            let mut dot = entry("Starting", STARTING, false);
            dot.insert("dotNumber".into(), json!(1));
            found.insert("dot".into(), Value::Object(dot));
            return found;
        }
        if let Some(failure) = &state.failure {
            let mut dot = entry("Service unavailable", failure, false);
            dot.insert("dotNumber".into(), json!(1));
            found.insert("dot".into(), Value::Object(dot));
            return found;
        }
        if !state.convs.contains_key("dot") {
            let mut dot = entry("Sign in", SIGN_IN, false);
            dot.insert("dotNumber".into(), json!(1));
            found.insert("dot".into(), Value::Object(dot));
        }
        for (route, conv) in &state.convs {
            let number = state.numbers.get(route).copied().unwrap_or(1);
            let (label, detail, ready) = self.label_of(conv);
            let mut item = entry(label, &detail, ready);
            item.insert("dotNumber".into(), json!(number));
            item.insert("canRemove".into(), json!(true));
            if ready {
                let mut profile = Map::new();
                if let Some(name) = conv
                    .good
                    .as_ref()
                    .map(|g| &g.name)
                    .filter(|n| !n.is_empty())
                {
                    profile.insert("name".into(), json!(name));
                }
                if let Some(key) = conv
                    .good
                    .as_ref()
                    .and_then(|good| Self::avatar_key(conv, good))
                {
                    profile.insert("avatar".into(), json!(format!("/api/{route}/avatar/{key}")));
                }
                if let Some(Some(appearance)) = self.appearance_of(route, conv) {
                    profile.insert("appearance".into(), appearance);
                }
                item.insert("dotProfile".into(), Value::Object(profile));
                // `computer_available`: the room is checked and names its Dot's profile.
                let computer = conv.good.as_ref().is_some_and(|good| !good.dot.is_empty());
                item.insert("dotComputer".into(), json!(computer));
                item.insert("dotLive".into(), json!(true));
                item.insert("attachmentLimit".into(), json!(ATTACHMENT_LIMIT));
                if let Some(key) = archive_key(conv) {
                    item.insert("older".into(), json!(true));
                    item.insert("archiveKey".into(), json!(key));
                }
            }
            if number > 1 {
                let profile = item
                    .entry("dotProfile")
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Some(profile) = profile.as_object_mut() {
                    profile.insert("accountLabel".into(), json!(format!("Account {number}")));
                }
            }
            found.insert(route.clone(), Value::Object(item));
        }
        state.labels = self.labels(&state);
        let (look, appearance) = self.looks_due(&state);
        drop(state);
        self.start_looks(look, appearance);
        found
    }

    /// How many Dots are ready, from what the core already knows (for bug reports).
    pub fn ready_count(&self) -> usize {
        let state = lock(&self.state);
        state
            .convs
            .values()
            .filter(|conv| self.label_of(conv).2)
            .count()
    }

    // Live messages.

    async fn live_rows(&self, client: &ChatGpt, room: &Room) -> Result<Vec<Value>, Error> {
        let linked = linked_key(&room.state);
        let mut rows: Vec<Value> = Vec::new();
        let mut cursor = String::new();
        for _ in 0..LIVE_PAGES {
            let page = if cursor.is_empty() {
                client
                    .messages(&room.messaging, Cursor::Newest, history::PAGE)
                    .await?
            } else {
                client
                    .messages(&room.messaging, Cursor::Before(&cursor), history::PAGE)
                    .await?
            };
            let full = page.items.len() >= history::PAGE;
            let reached = page
                .items
                .iter()
                .any(|row| history::created_key(row) <= linked);
            let next = if page.prev.is_empty() || page.prev == cursor {
                String::new()
            } else {
                page.prev.clone()
            };
            rows.extend(page.items);
            let after = rows
                .iter()
                .filter(|row| history::created_key(row) > linked)
                .count();
            if !full || reached || next.is_empty() || after >= LIVE_LIMIT {
                break;
            }
            cursor = next;
        }
        Ok(rows)
    }

    /// `GET /api/messages/<route>`: the newest messages since the Dot was linked, oldest
    /// first.
    pub async fn messages(&self, route: &str) -> Result<Vec<Value>, DotError> {
        let (login, room) = self.ready(route, REFRESH_FAILED).await?;
        let generation = {
            let state = lock(&self.state);
            let conv = state
                .convs
                .get(route)
                .ok_or_else(|| refuse(NO_LONGER_LINKED))?;
            if let Some(cache) = &conv.cache {
                if cache.generation == conv.generation
                    && state.up.contains(&login)
                    && cache.at.elapsed() < LIVE_FRESH
                {
                    return Ok(cache.messages.clone());
                }
            }
            conv.generation
        };
        let client = self.client(&login);
        let rows = self.live_rows(&client, &room).await.map_err(|error| {
            crate::base::log::error(
                "dot",
                &format!("live messages for {route} could not be read: {error}"),
            );
            refuse(REFRESH_FAILED)
        })?;
        let mut messages = history::project_live(&room.state, &rows).map_err(|error| {
            crate::base::log::error(
                "dot",
                &format!("live messages for {route} could not be shown: {error:?}"),
            );
            refuse(REFRESH_FAILED)
        })?;
        if messages.len() > LIVE_LIMIT {
            messages.drain(..messages.len() - LIVE_LIMIT);
        }
        let mut state = lock(&self.state);
        if let Some(conv) = state.convs.get_mut(route).filter(|c| c.login == login) {
            conv.cache = Some(Cache {
                generation,
                at: Instant::now(),
                rows,
                messages: messages.clone(),
            });
        }
        Ok(messages)
    }

    /// The row behind a message id: from the last live read, else asked of ChatGPT.
    async fn row(&self, route: &str, client: &ChatGpt, room: &Room, id: &str) -> Option<Value> {
        let cached = {
            let state = lock(&self.state);
            state.convs.get(route).and_then(|conv| {
                conv.cache.as_ref().and_then(|cache| {
                    cache
                        .rows
                        .iter()
                        .find(|row| row.get("id").and_then(Value::as_str) == Some(id))
                        .cloned()
                })
            })
        };
        if cached.is_some() {
            return cached;
        }
        let page = client
            .messages(&room.messaging, Cursor::Around(id), 5)
            .await
            .ok()?;
        page.items
            .into_iter()
            .find(|row| row.get("id").and_then(Value::as_str) == Some(id))
    }

    fn same_account(&self, route: &str, login: &str) -> bool {
        lock(&self.state)
            .convs
            .get(route)
            .is_some_and(|conv| conv.login == login)
    }

    /// `POST /api/messages/<route>`: text, or one file with an optional caption.
    pub async fn send(
        &self,
        route: &str,
        text: &str,
        file: Option<Upload>,
    ) -> Result<(), DotError> {
        let (login, room) = self.ready(route, accounts::NETWORK).await?;
        let client = self.client(&login);
        let mut content = json!({"text": text});
        if let Some((name, mime, bytes)) = file {
            let id = match client.upload(&room.messaging, &name, &mime, &bytes).await {
                Ok(id) => id,
                Err(Error::Upstream { status: 413, .. }) | Err(Error::TooLarge) => {
                    return Err(refuse(UPLOAD_SIZE))
                }
                Err(error) => {
                    return Err(refuse(
                        &sign_in_text(&error).unwrap_or(UPLOAD_FAILED.into()),
                    ))
                }
            };
            content["attachments"] = json!([{"type": "file", "file_id": id}]);
        }
        if !self.same_account(route, &login) {
            return Err(refuse(CHANGED_SEND));
        }
        let sent = client
            .post_message(&room.messaging, json!({"content": content}))
            .await;
        self.changed(route);
        match sent {
            Ok(_) => Ok(()),
            Err(Error::BadText) => Err(bad(chatgpt::BAD_TEXT)),
            Err(Error::SignIn(error)) => Err(refuse(&error.to_string())),
            Err(Error::Upstream { status, .. }) if (400..500).contains(&status) => {
                Err(refuse(SEND_REFUSED))
            }
            Err(_) => Err(refuse(chatgpt::UNCONFIRMED)),
        }
    }

    // Cards.

    /// `POST /api/<route>/card`: answers one of Dot's open questions or confirmations.
    pub async fn answer_card(
        &self,
        route: &str,
        entry: &str,
        action: &str,
        value: Option<&str>,
    ) -> Result<(), DotError> {
        let (login, room) = self.ready(route, accounts::NETWORK).await?;
        let client = self.client(&login);
        let id = entry
            .strip_prefix("dot-history:")
            .filter(|id| !id.is_empty() && !id.contains('#'))
            .ok_or_else(|| refuse(NOT_WAITING))?;
        let row = self
            .row(route, &client, &room, id)
            .await
            .ok_or_else(|| refuse(NOT_WAITING))?;
        let card = history::live_card(&row).ok_or_else(|| refuse(NOT_WAITING))?;
        let ask = card.get("ask").and_then(Value::as_str).unwrap_or("");
        let choice = |value: Option<&str>| -> Option<usize> {
            let index: usize = value?.strip_prefix("choice-")?.parse().ok()?;
            index.checked_sub(1)
        };
        let elicitation = row
            .pointer("/content/elicitation")
            .and_then(Value::as_object)
            .cloned();
        if !self.same_account(route, &login) {
            return Err(refuse(CHANGED_ANSWER));
        }
        let Some(elicitation) = elicitation else {
            // An option picker: answered with a reply that names the option.
            let index = match (ask, action) {
                ("question", "answer") => choice(value).ok_or_else(|| refuse(IN_CHATGPT))?,
                _ => return Err(refuse(IN_CHATGPT)),
            };
            let (options, selected) =
                history::option_picker(&row).ok_or_else(|| refuse(NOT_WAITING))?;
            if selected.is_some() {
                return Err(refuse(NOT_WAITING));
            }
            let option = options.get(index).ok_or_else(|| refuse(IN_CHATGPT))?;
            let body = json!({
                "content": {"text": option},
                "reply_to": {"message_id": id},
                "message_metadata": {"option_picker": {"selection": index}},
            });
            let sent = client.post_message(&room.messaging, body).await;
            self.changed(route);
            return match sent {
                Ok(_) => Ok(()),
                Err(Error::SignIn(error)) => Err(refuse(&error.to_string())),
                Err(_) => Err(refuse(CARD_FAILED)),
            };
        };
        let result = match (ask, action) {
            ("question", "answer") => {
                let index = choice(value).ok_or_else(|| refuse(IN_CHATGPT))?;
                let content =
                    question_content(&elicitation, index).ok_or_else(|| refuse(IN_CHATGPT))?;
                json!({"action": "accept", "content": content, "_meta": null})
            }
            ("question", "dismiss") | ("approval", "deny") => {
                json!({"action": "decline", "content": null, "_meta": null})
            }
            ("approval", "approve") => {
                json!({"action": "accept", "content": approval_content(&elicitation), "_meta": null})
            }
            ("approval", "session" | "always") => {
                if card.get(action).and_then(Value::as_bool) != Some(true) {
                    return Err(refuse(IN_CHATGPT));
                }
                json!({"action": "accept", "content": approval_content(&elicitation),
                       "_meta": {"persist": action}})
            }
            _ => return Err(refuse(IN_CHATGPT)),
        };
        let inspected = match client.elicitation(&room.messaging, id).await {
            Ok(inspected) => inspected,
            Err(Error::Upstream {
                status: 404 | 409 | 410,
                ..
            }) => return Err(refuse(NOT_WAITING)),
            Err(error) => return Err(refuse(&sign_in_text(&error).unwrap_or(CARD_FAILED.into()))),
        };
        let fingerprint = inspected
            .get("request_fingerprint")
            .and_then(Value::as_str)
            .filter(|f| !f.is_empty());
        let still_open = inspected.get("can_respond").and_then(Value::as_bool) != Some(false)
            && inspected
                .get("runtime_status")
                .and_then(Value::as_str)
                .is_none_or(|status| status == "pending")
            && inspected
                .get("elicitation")
                .and_then(Value::as_object)
                .is_none_or(history::elicitation_open);
        let Some(fingerprint) = fingerprint.filter(|_| still_open) else {
            return Err(refuse(NOT_WAITING));
        };
        let body = json!({"request_fingerprint": fingerprint, "result": result});
        let answered = client.answer_elicitation(&room.messaging, id, &body).await;
        self.changed(route);
        match answered {
            Ok(answer) => match answer.get("status").and_then(Value::as_str) {
                None | Some("applied") => Ok(()),
                Some(_) => Err(refuse(NOT_WAITING)),
            },
            Err(Error::Upstream {
                status: 404 | 409 | 410,
                ..
            }) => Err(refuse(NOT_WAITING)),
            Err(error) => Err(refuse(&sign_in_text(&error).unwrap_or(CARD_FAILED.into()))),
        }
    }

    // Files.

    /// `POST /api/<route>/file`: downloads one of the chat's files into Clovy's private
    /// folder and opens it (or shows it in Finder).
    pub async fn open_file(&self, route: &str, entry: &str) -> Result<Value, DotError> {
        let (login, room) = self.ready(route, accounts::NETWORK).await?;
        let client = self.client(&login);
        let rest = entry
            .strip_prefix("dot-history:")
            .ok_or_else(|| refuse(CANNOT_OPEN))?;
        let (id, index) = match rest.split_once('#') {
            Some((id, index)) => (
                id,
                index
                    .parse::<usize>()
                    .ok()
                    .filter(|i| *i > 0)
                    .ok_or_else(|| refuse(CANNOT_OPEN))?,
            ),
            None => (rest, 0),
        };
        if id.is_empty() {
            return Err(refuse(CANNOT_OPEN));
        }
        let row = self
            .row(route, &client, &room, id)
            .await
            .ok_or_else(|| refuse(CANNOT_OPEN))?;
        let attachment = row
            .pointer("/content/attachments")
            .and_then(Value::as_array)
            .and_then(|files| files.get(index))
            .and_then(Value::as_object)
            .ok_or_else(|| refuse(CANNOT_OPEN))?;
        let file_id = ["file_id", "id"]
            .iter()
            .find_map(|key| attachment.get(*key).and_then(Value::as_str))
            .filter(|id| !id.is_empty())
            .ok_or_else(|| refuse(CANNOT_OPEN))?;
        if attachment
            .get("size_bytes")
            .and_then(Value::as_u64)
            .is_some_and(|size| size > FILE_LIMIT as u64)
        {
            return Err(refuse(FILE_TOO_LARGE));
        }
        let found = client
            .file(&room.messaging, file_id)
            .await
            .map_err(|error| refuse(&sign_in_text(&error).unwrap_or(FILE_NOT_SENT.into())))?;
        let name = ["name", "file_name", "filename", "title"]
            .iter()
            .find_map(|key| attachment.get(*key).and_then(Value::as_str))
            .map(history::strip)
            .filter(|name| !name.is_empty())
            .unwrap_or(history::strip(&found.name))
            .to_string();
        if name.is_empty() {
            return Err(refuse(CANNOT_OPEN));
        }
        let bytes = match client.download(&found.download_url, FILE_LIMIT).await {
            Ok(bytes) => bytes,
            Err(Error::TooLarge) => return Err(refuse(FILE_TOO_LARGE)),
            Err(Error::NotFound) => return Err(refuse(CANNOT_OPEN)),
            Err(error) => {
                return Err(refuse(
                    &sign_in_text(&error).unwrap_or(FILE_NOT_SENT.into()),
                ))
            }
        };
        let root = self.config.dir.join("files");
        let key = format!("{route}/{entry}");
        let run = self.config.run.clone();
        tokio::task::spawn_blocking(move || {
            open_private_file(&root, &key, &name, &bytes, run.as_ref())
        })
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| refuse(CANNOT_OPEN))
    }

    // Updates.

    fn watched(&self, state: &State) -> Vec<String> {
        state
            .convs
            .iter()
            .filter(|(_, conv)| {
                conv.room.is_some()
                    && !matches!(
                        self.accounts.status(&conv.login),
                        Err(_) | Ok(Status::NeedsSignIn)
                    )
            })
            .map(|(route, _)| route.clone())
            .collect()
    }

    fn cursor(&self, seq: u64) -> String {
        format!("{}.{seq}", self.boot)
    }

    /// `GET /api/dot/updates?since=`: at once without `since` (every watched route changed,
    /// none typing); else waits up to 15 s for a change.
    pub async fn updates(&self, since: &str) -> Result<Value, DotError> {
        let from = since
            .strip_prefix(&format!("{}.", self.boot))
            .and_then(|seq| seq.parse::<u64>().ok());
        {
            let state = lock(&self.state);
            let watched = self.watched(&state);
            if watched.is_empty() {
                return Err(refuse(LINK_FIRST));
            }
            let Some(from) = from.filter(|from| *from <= state.seq) else {
                let typing: Map<String, Value> =
                    watched.iter().map(|r| (r.clone(), json!(false))).collect();
                return Ok(json!({"cursor": self.cursor(state.seq), "changed": watched,
                                 "typing": typing}));
            };
            let _ = from;
        }
        let from = from.unwrap_or_default();
        let mut seen = self.seq.subscribe();
        let _ = tokio::time::timeout(UPDATES_WAIT, seen.wait_for(|seq| *seq > from)).await;
        let state = lock(&self.state);
        let watched = self.watched(&state);
        let lost = state
            .log
            .front()
            .is_some_and(|(oldest, _)| *oldest > from + 1);
        let mut changed: Vec<String> = Vec::new();
        let mut typing = Map::new();
        if lost {
            changed = watched.clone();
        }
        for (seq, change) in &state.log {
            if *seq <= from {
                continue;
            }
            match change {
                Change::Changed(route) => {
                    if watched.contains(route) && !changed.contains(route) {
                        changed.push(route.clone());
                    }
                }
                Change::Typing(route, on) => {
                    if watched.contains(route) {
                        typing.insert(route.clone(), json!(on));
                    }
                }
            }
        }
        Ok(json!({"cursor": self.cursor(state.seq), "changed": changed, "typing": typing}))
    }

    // Older messages.

    fn archive_path(&self, route: &str) -> PathBuf {
        self.config.dir.join(if route == "dot" {
            "history-cache.json".to_string()
        } else {
            format!("{route}-history.json")
        })
    }

    fn key_of(&self, route: &str) -> Option<String> {
        lock(&self.state).convs.get(route).and_then(archive_key)
    }

    fn read_archive(&self, route: &str, key: &str) -> Value {
        if let Some(saved) = lock(&self.state)
            .convs
            .get(route)
            .and_then(|conv| conv.archive.clone())
            .filter(|saved| saved.get("key").and_then(Value::as_str) == Some(key))
        {
            return saved;
        }
        let saved: Option<Value> = std::fs::read(self.archive_path(route))
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .filter(|saved: &Value| {
                saved.get("key").and_then(Value::as_str) == Some(key)
                    && saved.get("version").and_then(Value::as_i64) == Some(ARCHIVE_VERSION)
                    && saved.get("messages").is_some_and(Value::is_array)
                    && saved
                        .get("before")
                        .is_some_and(|before| before.is_null() || before.is_string())
            });
        let saved = saved.unwrap_or_else(
            || json!({"key": key, "version": ARCHIVE_VERSION, "messages": [], "before": null}),
        );
        if let Some(conv) = lock(&self.state).convs.get_mut(route) {
            conv.archive = Some(saved.clone());
        }
        saved
    }

    fn known(&self, route: &str) -> Result<(), DotError> {
        if lock(&self.state).convs.contains_key(route) || route == "dot" {
            Ok(())
        } else {
            Err(refuse(NO_LONGER_LINKED))
        }
    }

    /// `GET /api/<route>/archive`: the older messages kept on disk.
    pub async fn cached_history(&self, route: &str) -> Result<Value, DotError> {
        self.known(route)?;
        let key = self.key_of(route).ok_or_else(|| refuse(CONNECT_OLDER))?;
        let _held = self.archive_lock.lock().await;
        let cache = self.read_archive(route, &key);
        if self.key_of(route).as_deref() != Some(key.as_str()) {
            return Err(refuse(DOT_CHANGED));
        }
        Ok(json!({"messages": cache["messages"], "before": cache["before"]}))
    }

    /// `GET /api/<route>/older?before=`: the next older page, kept in the archive.
    pub async fn older(&self, route: &str, before: &str) -> Result<Value, DotError> {
        self.known(route)?;
        let key = self.key_of(route).ok_or_else(|| refuse(CONNECT_OLDER))?;
        if before.len() > CURSOR_LIMIT {
            return Err(refuse(BAD_HISTORY_CURSOR));
        }
        let _held = self.archive_lock.lock().await;
        if self.key_of(route).as_deref() != Some(key.as_str()) {
            return Err(refuse(DOT_CHANGED));
        }
        let cache = self.read_archive(route, &key);
        match cache.get("before").and_then(Value::as_str) {
            Some(cursor) if cursor.is_empty() || before != cursor => {
                return Ok(json!({"messages": cache["messages"], "before": cursor}));
            }
            None if !before.is_empty() => return Err(refuse(BAD_HISTORY_CURSOR)),
            _ => {}
        }
        let (login, room) = self.ready(route, OLDER_FAILED).await?;
        let client = self.client(&login);
        let page = read_history(&client, &room, before)
            .await
            .map_err(|_| refuse(OLDER_FAILED))?;
        if self.key_of(route).as_deref() != Some(key.as_str()) {
            return Err(refuse(DOT_CHANGED));
        }
        let following = if page.1 == before {
            String::new()
        } else {
            page.1
        };
        let empty = Vec::new();
        let kept = cache["messages"].as_array().unwrap_or(&empty);
        let merged = merge_by_id(&page.0, kept);
        let updated = json!({"key": key, "version": ARCHIVE_VERSION, "messages": merged,
                             "before": following});
        accounts::write_private(&self.archive_path(route), updated.to_string().as_bytes())
            .map_err(|_| refuse(OLDER_FAILED))?;
        if let Some(conv) = lock(&self.state).convs.get_mut(route) {
            conv.archive = Some(updated);
        }
        Ok(json!({"messages": page.0, "before": following}))
    }

    // Accounts.

    /// `POST /api/dot/accounts/<route>/remove`: signs the core out of that account. Its
    /// number stays reserved.
    pub async fn remove(&self, route: &str) -> Result<Value, DotError> {
        let login = lock(&self.state)
            .convs
            .get(route)
            .map(|conv| conv.login.clone())
            .ok_or_else(|| refuse(accounts::NOT_HERE))?;
        let accounts = self.accounts.clone();
        let forget = login.clone();
        let _ = tokio::task::spawn_blocking(move || accounts.remove(&forget)).await;
        self.drop_link(&login);
        self.forget_looks(route);
        {
            let mut state = lock(&self.state);
            state.convs.remove(route);
            state.sockets.remove(&login);
            state.up.remove(&login);
        }
        self.labels_changed();
        (self.on_status)();
        Ok(json!({"removed": true}))
    }
}

/// The archive key Agent Hub used: sha256 of `<login>\0<Matrix room>`, the Matrix room the
/// bridge showed this ChatGPT room in when it is known, else the ChatGPT room id.
fn archive_key(conv: &Conv) -> Option<String> {
    let room = conv.room.as_ref()?;
    let matrix = conv
        .saved
        .get("matrix_room")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .unwrap_or(room);
    Some(sha256_hex(&format!("{}\0{matrix}", conv.login)))
}

/// `{id: message for message in (*page, *kept)}`: first position wins, last value wins.
fn merge_by_id(page: &[Value], kept: &[Value]) -> Vec<Value> {
    let mut order: Vec<Value> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for message in page.iter().chain(kept) {
        let id = message
            .get("id")
            .map(|id| id.as_str().map_or_else(|| id.to_string(), String::from))
            .unwrap_or_default();
        match at.get(&id) {
            Some(index) => order[*index] = message.clone(),
            None => {
                at.insert(id, order.len());
                order.push(message.clone());
            }
        }
    }
    order
}

/// `read_history`: one older page (32) before `before`, or from the linked message.
async fn read_history(
    client: &ChatGpt,
    room: &Room,
    before: &str,
) -> Result<(Vec<Value>, String), Error> {
    let state = &room.state;
    let baseline = state.get("baseline").and_then(Value::as_str).unwrap_or("");
    let initial = before.is_empty();
    let before = if initial { baseline } else { before };
    let newest = || client.messages(&room.messaging, Cursor::Newest, history::PAGE);
    let page = if initial && before.is_empty() {
        newest().await?
    } else {
        match client
            .messages(&room.messaging, Cursor::Before(before), history::PAGE)
            .await
        {
            Err(Error::Upstream { status: 404, .. }) if initial => newest().await?,
            other => other?,
        }
    };
    let cursor = history::older_cursor(&page, before);
    let mut items = page.items;
    if initial && !baseline.is_empty() {
        match client
            .messages(&room.messaging, Cursor::Around(baseline), history::PAGE)
            .await
        {
            Ok(around) => {
                let mut rows = around.items;
                rows.sort_by_key(history::created_key);
                if let Some(row) = rows
                    .into_iter()
                    .find(|row| row.get("id").and_then(Value::as_str) == Some(baseline))
                {
                    items.push(row);
                }
            }
            Err(Error::Upstream { status: 404, .. }) => {}
            Err(error) => return Err(error),
        }
    }
    let messages = history::project_history(state, &items).map_err(|_| Error::Unexpected)?;
    Ok((messages, cursor))
}

fn schema_properties(elicitation: &Map<String, Value>) -> Option<&Map<String, Value>> {
    elicitation
        .get("params")?
        .get("requestedSchema")?
        .get("properties")?
        .as_object()
}

/// The form content that answers a question with its `index`th choice.
fn question_content(elicitation: &Map<String, Value>, index: usize) -> Option<Value> {
    let found = history::choices(elicitation)?;
    let (_, value) = found.get(index)?;
    let properties = schema_properties(elicitation)?;
    let (field, _) = properties.iter().next()?;
    let mut content = Map::new();
    content.insert(field.clone(), value.clone());
    Some(Value::Object(content))
}

/// What accepting a confirmation sends: a tool approval's `{approved: true}`, a marked
/// yes/no field set to true, or nothing for a confirmation that asks for nothing.
fn approval_content(elicitation: &Map<String, Value>) -> Value {
    if history::tool_approval(elicitation).is_some() {
        return json!({"approved": true});
    }
    let field = elicitation
        .get("params")
        .and_then(|p| p.pointer("/_meta/openai~1confirmation/field"))
        .and_then(Value::as_str);
    match field {
        Some(field) if schema_properties(elicitation).is_some_and(|p| p.contains_key(field)) => {
            let mut content = Map::new();
            content.insert(field.into(), json!(true));
            Value::Object(content)
        }
        _ => json!({}),
    }
}

// Opening files (`agent-hub/local_files.py`).

/// Files a downloaded copy may open directly. Anything else is shown in Finder, so a
/// script or app a Dot sends never runs on a click.
pub(crate) const OPENABLE: [&str; 22] = [
    "md", "txt", "pdf", "csv", "json", "png", "jpg", "jpeg", "gif", "webp", "heic", "mp3", "m4a",
    "wav", "mp4", "mov", "docx", "xlsx", "pptx", "pages", "numbers", "key",
];

/// Python's `Path(name).suffix`: from the last dot, unless the name starts or ends there.
pub(crate) fn suffix(name: &str) -> &str {
    match name.rfind('.') {
        Some(at) if at > 0 && at + 1 < name.len() => &name[at..],
        _ => "",
    }
}

/// `_safe_filename`: no control characters, slashes or colons, no leading dots, at most 200
/// characters with the real extension kept.
pub fn safe_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() && (c as u32) < 0x80 || matches!(c, '/' | '\\' | ':') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.');
    if cleaned.is_empty() {
        return "file".into();
    }
    let ext = suffix(cleaned);
    let safe: String = if !ext.is_empty() && ext.chars().count() <= 32 {
        let stem = &cleaned[..cleaned.len() - ext.len()];
        let budget = 200usize.saturating_sub(ext.chars().count()).max(1);
        let stem: String = stem.chars().take(budget).collect();
        format!("{}{ext}", if stem.is_empty() { "file" } else { &stem })
    } else {
        cleaned.chars().take(200).collect()
    };
    let safe = safe.trim_start_matches('.');
    if safe.is_empty() {
        "file".into()
    } else {
        safe.into()
    }
}

fn private_dir(path: &Path) -> std::io::Result<()> {
    let mut dirs = std::fs::DirBuilder::new();
    dirs.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut dirs, 0o700);
    dirs.create(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// `open_private_file`: writes the file under `root/<sha256(key)[:24]>/`, marks it as
/// downloaded, and opens it, or reveals it when it is not a kind that opens safely.
pub fn open_private_file(
    root: &Path,
    key: &str,
    name: &str,
    data: &[u8],
    run: &dyn Run,
) -> std::io::Result<Value> {
    let safe = safe_filename(name);
    private_dir(root)?;
    let folder = root.join(&sha256_hex(key)[..24]);
    private_dir(&folder)?;
    let target = folder.join(&safe);
    accounts::write_private(&target, data)?;
    let ext = suffix(&safe).trim_start_matches('.').to_lowercase();
    let mut openable = OPENABLE.contains(&ext.as_str());
    let path = target.to_string_lossy().into_owned();
    let wait = Duration::from_secs(10);
    if cfg!(target_os = "macos") {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mark = format!("0081;{now:x};Clovy;");
        let marked = run.run(
            "/usr/bin/xattr",
            &["-w", "com.apple.quarantine", &mark, &path],
            None,
            wait,
        );
        if !matches!(marked, Ok(accounts::Ran { code: Some(0), .. })) {
            openable = false;
        }
        let args: Vec<&str> = if openable {
            vec![path.as_str()]
        } else {
            vec!["-R", path.as_str()]
        };
        let _ = run.run("/usr/bin/open", &args, None, wait);
    } else {
        let shown = if openable {
            path.clone()
        } else {
            folder.to_string_lossy().into_owned()
        };
        let _ = run.run("xdg-open", &[shown.as_str()], None, wait);
    }
    Ok(json!({"name": safe, "opened": openable}))
}

#[cfg(test)]
pub mod testing {
    //! A service over fakes: accounts in memory, ChatGPT on a local port, files in a temp
    //! folder, and helper programs recorded instead of run.
    use super::*;
    use crate::dot::accounts::{test_client, Account, Endpoints, Kind, Ran, Vault};
    use crate::dot::fake::{token, Fake, MemorySecrets, Reply, Seen};
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

    pub const NOW: i64 = 1_800_000_000;
    pub const LINKED: &str = "2026-12-01T10:00:00Z";

    /// Records helper programs and answers 0.
    #[derive(Default)]
    pub struct Recorder(pub Mutex<Vec<Vec<String>>>);

    impl Run for Recorder {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            _: Option<&str>,
            _: Duration,
        ) -> std::io::Result<Ran> {
            let mut line = vec![program.to_string()];
            line.extend(args.iter().map(|a| a.to_string()));
            lock(&self.0).push(line);
            Ok(Ran {
                code: Some(0),
                stdout: Vec::new(),
            })
        }
    }

    pub struct World {
        pub service: Arc<Service>,
        pub fake: Fake,
        pub dir: PathBuf,
        pub ran: Arc<Recorder>,
        pub published: Arc<AtomicUsize>,
        pub logins: Vec<String>,
        pub accounts: Arc<Accounts>,
        /// The accounts' clock, Unix seconds; starts at [`NOW`].
        pub clock: Arc<AtomicI64>,
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// The saved state of account `n`'s room (`room-<n>`).
    pub fn state(n: &str, human: &str) -> Value {
        json!({"profile": {"id": format!("aeon-{n}"), "messaging_room_id": format!("room-{n}")},
               "dot_member": format!("dot-{n}"), "human_member": human,
               "linked": LINKED, "baseline": format!("base-{n}"),
               "matrix_room": format!("!matrix-{n}:mossline.localhost")})
    }

    pub fn room_answer(n: &str, human: &str) -> Value {
        json!({"id": format!("room-{n}"), "type": "DM", "app_source": "chatgpt:messaging",
               "aeon_id": format!("aeon-{n}"),
               "members": [{"aeon_id": format!("aeon-{n}"), "account_user_id": format!("dot-{n}"), "name": " Dotty "},
                           {"aeon_id": "", "account_user_id": human}]})
    }

    /// A row of room `n` at `at`, from Dot (`dot`) or the person.
    pub fn row(id: &str, at: &str, from: &str, content: Value) -> Value {
        json!({"id": id, "created_at": at, "account_user_id": from, "content": content})
    }

    /// Answers the room checks of every account; everything else goes to `handler`.
    pub fn chatgpt(
        handler: impl Fn(&Seen) -> Option<Reply> + Send + Sync + 'static,
    ) -> impl Fn(&Seen) -> Reply + Send + Sync + 'static {
        move |seen| {
            if let Some(reply) = handler(seen) {
                return reply;
            }
            for (n, human) in [("A", "U"), ("B", "V")] {
                if seen.target == format!("/backend-api/messaging/rooms/room-{n}") {
                    return Reply::json(200, room_answer(n, human));
                }
            }
            Reply::json(404, json!({"detail": "not here"}))
        }
    }

    /// Accounts `A` (user `U`, primary) and, when `two`, `B` (user `V`).
    pub fn world(
        two: bool,
        handler: impl Fn(&Seen) -> Option<Reply> + Send + Sync + 'static,
    ) -> World {
        let fake = Fake::new(chatgpt(handler));
        let dir =
            std::env::temp_dir().join(format!("clovy-dot-service-{}", accounts::random_hex(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let clock = Arc::new(AtomicI64::new(NOW));
        let now = clock.clone();
        let accounts = Arc::new(Accounts::new(
            Vault::new(Arc::new(MemorySecrets::default())),
            test_client(),
            Endpoints {
                auth: fake.origin.clone(),
                chatgpt: fake.origin.clone(),
                codex_auth: dir.join("codex-auth.json"),
            },
            Arc::new(move || now.load(Ordering::SeqCst)),
        ));
        let mut logins = Vec::new();
        let people: &[(&str, &str)] = if two {
            &[("A", "U"), ("B", "V")]
        } else {
            &[("A", "U")]
        };
        for (n, human) in people {
            let access = token(n, human, NOW + 36_000, n);
            let mut account = Account::new(Kind::Device, &access, Some("refresh".into())).unwrap();
            account.rooms.insert(format!("room-{n}"), state(n, human));
            logins.push(account.login.clone());
            accounts.insert(account).unwrap();
        }
        let ran = Arc::new(Recorder::default());
        let published = Arc::new(AtomicUsize::new(0));
        let count = published.clone();
        let config = Config {
            dir: dir.clone(),
            backend: format!("{}/backend-api", fake.origin),
            run: ran.clone(),
            timing: crate::dot::live::tests::fast(),
            typing_hold: Duration::from_millis(300),
            dial: None,
            retry_delay: Duration::from_millis(10),
            asar: Some(dir.join("webview.asar")),
            poll_unit: Duration::from_millis(10),
        };
        let service = Service::new(
            accounts.clone(),
            test_client(),
            config,
            Box::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
            }),
        );
        service.load();
        World {
            service,
            fake,
            dir,
            ran,
            published,
            logins,
            accounts,
            clock,
        }
    }

    pub fn second_route(world: &World) -> String {
        route_of(&world.logins[1], Some(&world.logins[0]))
    }

    pub fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use crate::dot::fake::{MemorySecrets, Reply};
    use crate::dot::live::tests::{push, FakeSocket, FixedDial};
    use std::sync::atomic::Ordering;

    #[test]
    fn routes_follow_python_route_for() {
        let login = "a".repeat(64);
        assert_eq!(route_of(&login, Some(&login)), "dot");
        let expected = format!("dot-{}", &sha256_hex(&login)[..24]);
        assert_eq!(route_of(&login, Some("other")), expected);
        assert_eq!(route_of(&login, None), expected);
        assert!(is_route("dot") && is_route(&expected));
        for bad in [
            "dots",
            "dot-",
            "dot-ABCDEFABCDEFABCDEFABCDEF",
            &format!("{expected}0"),
        ] {
            assert!(!is_route(bad), "{bad}");
        }
    }

    #[test]
    fn statuses_number_the_accounts_and_say_what_the_window_reads() {
        let world = world(true, |_| None);
        let rt = runtime();
        let second = second_route(&world);
        let found = rt.block_on(world.service.statuses());
        let key = sha256_hex(&format!(
            "{}\0!matrix-A:mossline.localhost",
            world.logins[0]
        ));
        assert_eq!(
            found["dot"],
            json!({"label": "Connected", "detail": SYNCING, "ready": true, "dotNumber": 1,
                   "canRemove": true, "dotProfile": {"name": "Dotty"}, "dotComputer": true,
                   "dotLive": true, "attachmentLimit": 20971520, "older": true,
                   "archiveKey": key})
        );
        assert_eq!(found[&second]["dotNumber"], json!(2));
        assert_eq!(
            found[&second]["dotProfile"]["accountLabel"],
            json!("Account 2")
        );
        // The order is kept on disk, and the primary on disk decides `dot`.
        let order: Value =
            serde_json::from_slice(&std::fs::read(world.dir.join("account-order.json")).unwrap())
                .unwrap();
        assert_eq!(order, json!([second]));
        let primary: Value =
            serde_json::from_slice(&std::fs::read(world.dir.join("primary-account.json")).unwrap())
                .unwrap();
        assert_eq!(primary, json!({"id": world.logins[0]}));
        // Each Dot's character is read once, in the background.
        let profiles = || {
            world
                .fake
                .seen()
                .iter()
                .filter(|seen| seen.path().starts_with("/backend-api/tbo/aeon-"))
                .count()
        };
        let waited = Instant::now();
        while profiles() < 2 && waited.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(profiles(), 2);
        std::thread::sleep(Duration::from_millis(50));
        // Checked once: a second status asks ChatGPT nothing.
        let before = world.fake.seen().len();
        rt.block_on(world.service.statuses());
        assert_eq!(world.fake.seen().len(), before);
    }

    #[test]
    fn statuses_without_accounts_or_with_an_ended_sign_in() {
        let world = world(false, |_| None);
        let rt = runtime();
        // An unverifiable room.
        let broken = super::testing::world(false, |seen| {
            seen.target
                .ends_with("/rooms/room-A")
                .then(|| Reply::json(403, json!({})))
        });
        let found = rt.block_on(broken.service.statuses());
        assert_eq!(found["dot"]["label"], json!("Service unavailable"));
        assert_eq!(found["dot"]["detail"], json!(UNVERIFIED));
        assert_eq!(found["dot"]["canRemove"], json!(true));
        assert!(found["dot"].get("dotLive").is_none());
        // No accounts at all.
        let empty = Service::new(
            Arc::new(Accounts::new(
                accounts::Vault::new(Arc::new(MemorySecrets::default())),
                accounts::test_client(),
                accounts::Endpoints::live(PathBuf::new()),
                Arc::new(|| NOW),
            )),
            accounts::test_client(),
            Config::live(world.dir.join("empty")),
            Box::new(|| {}),
        );
        let found = rt.block_on(empty.statuses());
        assert_eq!(
            found["dot"],
            json!({"label": "Starting", "detail": STARTING, "ready": false, "dotNumber": 1})
        );
        empty.load();
        let found = rt.block_on(empty.statuses());
        assert_eq!(
            found["dot"],
            json!({"label": "Sign in", "detail": SIGN_IN, "ready": false, "dotNumber": 1})
        );
        assert_eq!(rt.block_on(empty.updates("")), Err(refuse(LINK_FIRST)));
        assert_eq!(
            rt.block_on(empty.messages("dot")),
            Err(refuse(CONNECT_EXISTING))
        );
        assert_eq!(
            rt.block_on(empty.messages(&format!("dot-{}", "a".repeat(24)))),
            Err(refuse(NO_LONGER_LINKED))
        );
    }

    #[test]
    fn live_messages_are_the_rows_after_linking_with_open_cards() {
        let picker = {
            let mut picker = row(
                "p",
                "2026-12-01T11:00:03Z",
                "dot-A",
                json!({"text": "Which?"}),
            );
            picker["message_metadata"] = json!({"option_picker": {"options": ["One", "Two"]}});
            picker
        };
        let pending = json!({"request_id": "r", "thread_id": "t", "status": "pending", "params": {
            "threadId": "t", "message": "Send it?", "requestedSchema": {"type": "object", "properties": {}},
            "_meta": {"codex_approval_kind": "mcp_tool_call", "persist": ["session", "always"]}}});
        let question = json!({"request_id": "r", "thread_id": "t", "status": "pending", "params": {
            "threadId": "t", "message": "Pick one", "requestedSchema": {"type": "object", "properties": {
                "pick": {"type": "string", "enum": ["a", "b"], "enumNames": ["Apples", "Bananas"]}}}}});
        let owner = json!({"request_id": "r", "thread_id": "t", "status": "pending", "params": {
            "threadId": "t", "message": "Sign in to the site", "mode": "url"}});
        let closed = json!({"request_id": "r", "thread_id": "t", "status": "resolved", "params": {
            "threadId": "t", "message": "Sent?", "requestedSchema": {"type": "object", "properties": {}}}});
        let rows = json!({"items": [
            row("old", "2026-12-01T09:00:00Z", "dot-A", json!({"text": "before linking"})),
            row("hi", "2026-12-01T11:00:00Z", "U", json!({"text": "Hello"})),
            row("yo", "2026-12-01T11:00:01.500Z", "dot-A", json!({"text": "Hi!", "attachments": [{"file_id": "f1", "name": "a.pdf"}, {"file_id": "f2", "name": "b.png"}]})),
            row("ap", "2026-12-01T11:00:02Z", "dot-A", json!({"text": "", "elicitation": pending})),
            picker,
            row("q", "2026-12-01T11:00:04Z", "dot-A", json!({"elicitation": question})),
            row("o", "2026-12-01T11:00:05Z", "dot-A", json!({"elicitation": owner})),
            row("c", "2026-12-01T11:00:06Z", "dot-A", json!({"elicitation": closed})),
            row("x", "2026-12-01T11:00:07Z", "stranger", json!({"text": "not ours"})),
        ]});
        let world = world(false, move |seen| {
            seen.path()
                .ends_with("/messages")
                .then(|| Reply::json(200, rows.clone()))
        });
        let rt = runtime();
        let messages = rt.block_on(world.service.messages("dot")).unwrap();
        let ids: Vec<&str> = messages.iter().map(|m| m["id"].as_str().unwrap()).collect();
        assert_eq!(
            ids,
            [
                "dot-history:hi",
                "dot-history:yo",
                "dot-history:ap",
                "dot-history:p",
                "dot-history:q",
                "dot-history:o",
                "dot-history:c"
            ]
        );
        assert_eq!(
            messages[0],
            json!({"id": "dot-history:hi", "text": "Hello", "self": true,
                                       "timestamp": "2026-12-01T11:00:00Z"})
        );
        assert_eq!(
            messages[1]["attachmentIds"],
            json!(["dot-history:yo", "dot-history:yo#1"])
        );
        assert_eq!(messages[1]["attachmentNames"], json!(["a.pdf", "b.png"]));
        assert_eq!(
            messages[2]["event"],
            json!({"type": "ask", "ask": "approval",
            "title": "Send it?", "always": true, "session": true})
        );
        assert_eq!(messages[2]["text"], json!("Send it?"));
        assert_eq!(
            messages[3]["event"],
            json!({"type": "ask", "ask": "question", "prompt": "Which?",
            "options": [{"label": "One", "value": "choice-1"}, {"label": "Two", "value": "choice-2"}],
            "multiSelect": false, "allowCustom": false, "skip": false})
        );
        assert_eq!(
            messages[4]["event"],
            json!({"type": "ask", "ask": "question", "prompt": "Pick one",
            "options": [{"label": "Apples", "value": "choice-1"}, {"label": "Bananas", "value": "choice-2"}],
            "multiSelect": false, "allowCustom": false, "skip": true})
        );
        assert_eq!(
            messages[5]["event"],
            json!({"type": "ask", "ask": "owner", "text": "Sign in to the site"})
        );
        assert_eq!(
            messages[6]["event"],
            json!({"type": "approval", "title": "Sent?", "status": "resolved"})
        );
        let reads = |w: &World| {
            w.fake
                .seen()
                .iter()
                .filter(|s| s.path().ends_with("/messages"))
                .count()
        };
        assert_eq!(reads(&world), 1);
        assert!(world
            .fake
            .seen()
            .iter()
            .any(|s| s.target == "/backend-api/messaging/rooms/room-A/messages?limit=32"));
        // Without a live socket every read asks ChatGPT again.
        rt.block_on(world.service.messages("dot")).unwrap();
        assert_eq!(reads(&world), 2);
        // A failed read says so.
        let failing = super::testing::world(false, |seen| {
            seen.path()
                .ends_with("/messages")
                .then(|| Reply::json(500, json!({})))
        });
        assert_eq!(
            rt.block_on(failing.service.messages("dot")),
            Err(refuse(REFRESH_FAILED))
        );
    }

    #[test]
    fn a_live_signal_wakes_the_update_poll_and_heartbeats_show_typing() {
        let rt = runtime();
        rt.block_on(async {
            let pushes = vec![push(
                "calpico-is-responding-heartbeat",
                json!({"room_id": "room-A", "source": {"account_user_id": "U"}}),
            )];
            let socket = FakeSocket::start(pushes, false).await;
            let world = world(true, |_| None);
            let config_dial: Arc<dyn Dial> =
                Arc::new(FixedDial(Mutex::new(Vec::new()), socket.url.clone()));
            // Rebuild the service around the fake socket.
            let rebuilt = Service::new(
                world.accounts.clone(),
                accounts::test_client(),
                Config {
                    dial: Some(config_dial),
                    ..Config {
                        dir: world.dir.clone(),
                        backend: format!("{}/backend-api", world.fake.origin),
                        run: world.ran.clone(),
                        timing: crate::dot::live::tests::fast(),
                        typing_hold: Duration::from_millis(300),
                        dial: None,
                        retry_delay: Duration::from_millis(10),
                        asar: None,
                        poll_unit: Duration::from_millis(10),
                    }
                },
                Box::new(|| {}),
            );
            rebuilt.load();
            rebuilt.statuses().await;
            let second = second_route(&world);
            let first = rebuilt.updates("").await.unwrap();
            assert_eq!(first["changed"], json!(["dot", second]));
            assert_eq!(
                first["typing"],
                json!({"dot": false, second.clone(): false})
            );
            rebuilt.start_live();
            let cursor = first["cursor"].as_str().unwrap().to_string();
            // The socket opening is a change for both accounts (each has its own socket).
            let mut cursor = cursor;
            let mut seen = Vec::new();
            while !(seen.contains(&json!("dot")) && seen.contains(&json!(second))) {
                let update = rebuilt.updates(&cursor).await.unwrap();
                // The person's own typing in ChatGPT is not Dot typing.
                assert!(update["typing"].get("dot").is_none(), "{update}");
                seen.extend(update["changed"].as_array().unwrap().iter().cloned());
                cursor = update["cursor"].as_str().unwrap().to_string();
            }
            // A message added in room-A wakes a waiting poll at once.
            let waiting = {
                let rebuilt = rebuilt.clone();
                let cursor = cursor.clone();
                tokio::spawn(async move { rebuilt.updates(&cursor).await })
            };
            tokio::time::sleep(Duration::from_millis(100)).await;
            let started = Instant::now();
            rebuilt.on_signal(
                &world.logins[0],
                Signal::Changed {
                    room: "room-A".into(),
                },
            );
            let woke = waiting.await.unwrap().unwrap();
            assert!(started.elapsed() < Duration::from_secs(2));
            assert_eq!(woke["changed"], json!(["dot"]));
            cursor = woke["cursor"].as_str().unwrap().to_string();
            // Another room's signal on that socket changes nothing.
            rebuilt.on_signal(
                &world.logins[0],
                Signal::Changed {
                    room: "room-B".into(),
                },
            );
            // Dot's heartbeat: typing now, and not typing ~0.3 s after the last one.
            rebuilt.on_signal(
                &world.logins[0],
                Signal::Typing {
                    room: "room-A".into(),
                    typing: true,
                    source: Some("dot-A".into()),
                },
            );
            let typing = rebuilt.updates(&cursor).await.unwrap();
            assert_eq!(typing["typing"], json!({"dot": true}));
            assert_eq!(typing["changed"], json!([]));
            let cursor = typing["cursor"].as_str().unwrap().to_string();
            let started = Instant::now();
            let stopped = rebuilt.updates(&cursor).await.unwrap();
            assert_eq!(stopped["typing"], json!({"dot": false}));
            assert!(started.elapsed() < Duration::from_secs(2));
            // A cursor from an earlier run starts over.
            let fresh = rebuilt.updates("old.5").await.unwrap();
            assert_eq!(fresh["typing"], json!({"dot": false, second: false}));
        });
    }

    #[test]
    fn older_pages_keep_pythons_archive_files_and_keys() {
        let older = json!({"items": [
            row("h1", "2026-11-30T10:00:00Z", "dot-A", json!({"text": "older one"})),
            row("late", "2026-12-01T11:00:00Z", "dot-A", json!({"text": "live, not older"})),
        ], "prev_cursor": "h0"});
        let around = json!({"items": [row("base-A", "2026-12-01T10:00:00Z", "U", json!({"text": "linked here"}))]});
        let world = world(false, move |seen| {
            if !seen.path().ends_with("/messages") {
                return None;
            }
            Some(if seen.target.contains("around=base-A") {
                Reply::json(200, around.clone())
            } else if seen.target.contains("before=base-A") {
                Reply::json(200, older.clone())
            } else {
                Reply::json(200, json!({"items": []}))
            })
        });
        let rt = runtime();
        let key = sha256_hex(&format!(
            "{}\0!matrix-A:mossline.localhost",
            world.logins[0]
        ));
        // An archive Agent Hub wrote is read as it is.
        let saved = json!({"key": key, "version": 2, "before": null,
                           "messages": [{"id": "dot-history:kept", "text": "kept", "self": false, "timestamp": "2026-11-01T00:00:00Z"}]});
        std::fs::write(world.dir.join("history-cache.json"), saved.to_string()).unwrap();
        assert_eq!(
            rt.block_on(world.service.cached_history("dot")).unwrap(),
            json!({"messages": saved["messages"], "before": null})
        );
        assert_eq!(
            rt.block_on(world.service.older("dot", "x")),
            Err(refuse(BAD_HISTORY_CURSOR))
        );
        let page = rt.block_on(world.service.older("dot", "")).unwrap();
        assert_eq!(page["before"], json!("h0"));
        let ids: Vec<&str> = page["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["dot-history:h1", "dot-history:base-A"]);
        let path = world.dir.join("history-cache.json");
        let written: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(written["key"], json!(key));
        assert_eq!(written["version"], json!(2));
        assert_eq!(written["before"], json!("h0"));
        assert_eq!(written["messages"].as_array().unwrap().len(), 3);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        // A cursor that is not the archive's gets the whole archive back, with no call.
        let calls = world.fake.seen().len();
        let all = rt.block_on(world.service.older("dot", "other")).unwrap();
        assert_eq!(all["before"], json!("h0"));
        assert_eq!(all["messages"].as_array().unwrap().len(), 3);
        assert_eq!(world.fake.seen().len(), calls);
        assert_eq!(
            rt.block_on(world.service.older("dot", &"x".repeat(513))),
            Err(refuse(BAD_HISTORY_CURSOR))
        );
        // Another account's archive file is its own.
        let two = super::testing::world(true, |_| None);
        let second = second_route(&two);
        assert_eq!(
            rt.block_on(two.service.cached_history(&second)).unwrap(),
            json!({"messages": [], "before": null})
        );
        assert_eq!(
            two.service.archive_path(&second),
            two.dir.join(format!("{second}-history.json"))
        );
        assert_eq!(
            rt.block_on(
                two.service
                    .cached_history(&format!("dot-{}", "c".repeat(24)))
            ),
            Err(refuse(NO_LONGER_LINKED))
        );
    }

    #[test]
    fn removing_an_account_keeps_its_number_and_tells_the_window() {
        let world = world(true, |_| None);
        let rt = runtime();
        let second = second_route(&world);
        assert_eq!(
            rt.block_on(world.service.remove(&second)),
            Ok(json!({"removed": true}))
        );
        assert_eq!(
            rt.block_on(world.service.remove(&second)),
            Err(refuse(accounts::NOT_HERE))
        );
        assert!(world.published.load(Ordering::SeqCst) >= 1);
        assert_eq!(
            world.accounts.logins().unwrap(),
            vec![world.logins[0].clone()]
        );
        let found = rt.block_on(world.service.statuses());
        assert!(found.get(&second).is_none());
        // The primary can go too; `dot` then asks for a sign-in.
        rt.block_on(world.service.remove("dot")).unwrap();
        let found = rt.block_on(world.service.statuses());
        assert_eq!(found["dot"]["label"], json!("Sign in"));
        // Back again later, it keeps number 2.
        let order: Value =
            serde_json::from_slice(&std::fs::read(world.dir.join("account-order.json")).unwrap())
                .unwrap();
        assert_eq!(order, json!([second]));
    }

    #[test]
    fn the_import_runs_once_and_keeps_what_the_vault_has() {
        struct Sqlite(String, String);
        impl Run for Sqlite {
            fn run(
                &self,
                program: &str,
                args: &[&str],
                _: Option<&str>,
                _: Duration,
            ) -> std::io::Result<accounts::Ran> {
                let out = if program.ends_with("sqlite3") {
                    if args[3].contains("from portal") {
                        self.1.clone()
                    } else {
                        self.0.clone()
                    }
                } else {
                    return Ok(accounts::Ran {
                        code: Some(44),
                        stdout: Vec::new(),
                    });
                };
                Ok(accounts::Ran {
                    code: Some(0),
                    stdout: out.into_bytes(),
                })
            }
        }
        let dir =
            std::env::temp_dir().join(format!("clovy-dot-import-{}", accounts::random_hex(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let access = crate::dot::fake::token("A", "U", NOW + 36_000, "a");
        let login = accounts::login_id(&access).unwrap();
        let metadata = json!({"credentials": {"access_token": access, "session_token": "session-a"},
                              "rooms": {"room-A": state("A", "U")}});
        let users = json!([{"id": login, "metadata": metadata.to_string()}]).to_string();
        let portals = json!([{"receiver": login, "id": "room-A", "mxid": "!m:mossline.localhost"}])
            .to_string();
        let run: Arc<dyn Run> = Arc::new(Sqlite(users, portals));
        let accounts = Accounts::new(
            accounts::Vault::new(Arc::new(MemorySecrets::default())),
            accounts::test_client(),
            accounts::Endpoints::live(PathBuf::new()),
            Arc::new(|| NOW),
        );
        // No bridge.db: nothing to import, and it may still happen later.
        assert_eq!(import_once(&accounts, run.clone(), &dir), Ok(0));
        assert!(!dir.join(IMPORTED).exists());
        std::fs::write(dir.join("bridge.db"), b"").unwrap();
        assert_eq!(import_once(&accounts, run.clone(), &dir), Ok(1));
        let account = accounts.account(&login).unwrap();
        assert_eq!(account.kind, accounts::Kind::Web);
        assert_eq!(
            account.rooms["room-A"]["matrix_room"],
            json!("!m:mossline.localhost")
        );
        assert!(dir.join(IMPORTED).exists());
        // Once: removing every account later does not bring them back.
        accounts.remove(&login);
        assert_eq!(import_once(&accounts, run, &dir), Ok(0));
        assert!(accounts.logins().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn accounts_keep_their_numbers_when_another_signs_in() {
        let dir = std::env::temp_dir().join(format!("clovy-dot-order-{}", accounts::random_hex(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let (b, c, d) = (
            "dot-bbbbbbbbbbbbbbbbbbbbbbbb",
            "dot-cccccccccccccccccccccccc",
            "dot-dddddddddddddddddddddddd",
        );
        let numbers = account_numbers(&dir, &["dot".into(), c.into(), b.into()]);
        assert_eq!((numbers["dot"], numbers[b], numbers[c]), (1, 2, 3));
        // b leaves, d arrives: c keeps 3, b's 2 stays reserved, d is 4.
        let numbers = account_numbers(&dir, &["dot".into(), c.into(), d.into()]);
        assert_eq!((numbers[c], numbers[d], numbers[b]), (3, 4, 2));
        let saved: Value =
            serde_json::from_slice(&std::fs::read(dir.join("account-order.json")).unwrap())
                .unwrap();
        assert_eq!(saved, json!([b, c, d]));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn attention_detail_is_shown_on_a_connected_account() {
        let world = world(false, |seen| {
            seen.path()
                .ends_with("/oauth/token")
                .then(|| Reply::json(503, json!({})))
        });
        let rt = runtime();
        // A sign-in about to expire whose renewal keeps failing.
        let access = crate::dot::fake::token("A", "U", NOW + 60, "soon");
        let mut account =
            accounts::Account::new(accounts::Kind::Device, &access, Some("refresh".into()))
                .unwrap();
        account.rooms.insert("room-A".into(), state("A", "U"));
        world.accounts.insert(account).unwrap();
        let _ = rt.block_on(world.accounts.credentials(&world.logins[0]));
        let found = rt.block_on(world.service.statuses());
        assert_eq!(found["dot"]["label"], json!("Connected"));
        assert_eq!(found["dot"]["detail"], json!(accounts::ATTENTION));
    }

    #[test]
    fn safe_filenames_match_python() {
        assert_eq!(safe_filename("../a/b:c.txt"), "_a_b_c.txt");
        assert_eq!(safe_filename("..."), "file");
        assert_eq!(safe_filename(" .hidden "), "hidden");
        assert_eq!(safe_filename(""), "file");
        let long = format!("{}.pdf", "x".repeat(300));
        assert_eq!(safe_filename(&long), format!("{}.pdf", "x".repeat(196)));
        assert_eq!(suffix("a.tar.gz"), ".gz");
        assert_eq!(suffix("a."), "");
    }
}
