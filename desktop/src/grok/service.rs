//! The Grok connector's state: which bots there are (G4), their transcripts and the
//! history cache (G5), the live feed (G6) and sending text (G7). The rest of the window's
//! Grok features live in the submodules: files and attachments (G8), cards (G9), the
//! profile, inspector and bot actions (G10, G11), voice and transcription (G12), the
//! computer viewer (G13) and sign-in (G14).
//!
//! A port of `Nuncio` in `agent-hub/grok_nuncio.py` and the feed in
//! `agent-hub/bridge_worker.mjs`, calling the Grok Bot backend directly instead of the
//! grokbot CLI. Texts the window shows are Agent Hub's, unchanged.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use super::accounts::{load_extras, AuthError, Extra, TokenSource};
use super::transcript::{self, Event};
use super::wire::{Kind, Wire, WireError};
use crate::dot::accounts::{random_bytes, write_private, Run};

mod actions;
mod computer;
mod files;
mod signin;
mod voice;

pub use computer::Asset;

pub const CACHE_VERSION: u64 = 4;
const PAGE: usize = 50;
const READ_TIMEOUT: Duration = Duration::from_secs(20);
const FEED_TIMEOUT: Duration = Duration::from_secs(15);
const STREAM_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const EXTRA_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const SEND_TIMEOUT: Duration = Duration::from_secs(20);
const OLDER_KEPT: usize = 2000;

pub const CHECKING: &str = "Checking the local Nuncio sign-in.";
pub const SIGN_IN: &str = "Sign in to Nuncio to reconnect Grok Bot.";
pub const UNREACHABLE: &str = "Nuncio could not reach your Grok Bot account.";
pub const NO_TRANSCRIPT: &str =
    "Nuncio did not return a transcript. Check the connection and try again.";
pub const UNIDENTIFIED: &str = "Nuncio could not identify the Grok Bot.";
pub const USING_SIGN_IN: &str = "Using your existing local Nuncio sign-in.";
pub const USING_ACCOUNT: &str = "Using your connected Grok account.";
pub const CHOOSE: &str = "Select an exact bot name or ID for Nuncio.";
pub const GONE: &str = "This bot is no longer available in Nuncio.";
pub const BEFORE: &str = "Choose a point in the conversation to load before.";
pub const SLOW: &str = "Grok did not answer in time. Try again.";
pub const UNREAD: &str = "Grok sent older messages Clovy could not read.";
pub const UNREACHED: &str = "Grok could not be reached.";
pub const NOT_SENT: &str = "Nuncio did not confirm the send. Check Grok Bot before retrying.";
pub const NOT_SENT_EXTRA: &str = "Grok did not confirm the send.";
pub const DEFAULT_ACCOUNT: &str = "default";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A failure the window shows, as Agent Hub's `GrokError` (HTTP 409).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrokError(pub String);

/// A failure with its own HTTP status, as Agent Hub's `InboxError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status(pub u16, pub String);

impl From<GrokError> for Status {
    fn from(GrokError(text): GrokError) -> Self {
        Self(409, text)
    }
}

pub(crate) fn status(code: u16, text: &str) -> Status {
    Status(code, text.into())
}

fn refused(text: &str) -> GrokError {
    GrokError(text.into())
}

/// How long things take; tests shorten them.
#[derive(Clone)]
pub struct Timing {
    pub reprobe: Duration,
    pub retry_min: Duration,
    pub retry_max: Duration,
    pub healthy: Duration,
    pub updates: Duration,
    /// How long a browser sign-in may wait before it times out.
    pub login_life: Duration,
    /// The sign-in poll's first and longest delay.
    pub poll_first: Duration,
    pub poll_most: Duration,
}

impl Timing {
    pub fn live() -> Self {
        Self {
            reprobe: Duration::from_secs(90),
            retry_min: Duration::from_secs(2),
            retry_max: Duration::from_secs(30),
            healthy: Duration::from_secs(60),
            updates: Duration::from_secs(20),
            login_life: Duration::from_secs(15 * 60),
            poll_first: Duration::from_secs(1),
            poll_most: Duration::from_secs(10),
        }
    }
}

/// Tests only: where requests to hosts Grok names (upload, gateway, viewer and voice
/// addresses) go instead, after the same checks. Never set in the app.
#[derive(Clone)]
pub struct Relay {
    /// An `http://127.0.0.1:<port>` origin for https requests.
    pub http: String,
    /// A `ws://127.0.0.1:<port>` origin for wss sockets.
    pub ws: String,
}

/// What a sent message carries besides its text.
#[derive(Clone, Default)]
pub struct Locale {
    pub time_zone: Option<String>,
    pub language: Option<String>,
}

pub struct Config {
    /// `AGENT_HUB_GROK_AGENT`, else "Grok Bot": the primary bot's name or id.
    pub selector: String,
    pub cache_path: PathBuf,
    pub accounts_path: PathBuf,
    pub timing: Timing,
    pub locale: Locale,
    /// `SUPPORT/grok/files`: the bots' files, downloaded to open them.
    pub files_dir: PathBuf,
    /// The home folder: grokbot's `~/.grokbot` and the Grok Bot app's files are in it.
    pub home: PathBuf,
    pub mac: bool,
    /// Runs `open`, `xattr` and `security`; tests record instead.
    pub run: Arc<dyn Run>,
    /// The sign-in poll's API origin and the sign-in page's origin.
    pub auth_base: String,
    pub website: String,
    pub relay: Option<Relay>,
}

/// Makes an extra account's token source, None for an id that cannot be one.
pub type MakeExtra = Box<dyn Fn(&str) -> Option<TokenSource> + Send + Sync>;

/// The token source of each Grok account.
pub struct Accounts {
    primary: Arc<TokenSource>,
    make_extra: MakeExtra,
    extras: Mutex<HashMap<String, Arc<TokenSource>>>,
}

impl Accounts {
    pub fn new(primary: TokenSource, make_extra: MakeExtra) -> Self {
        Self {
            primary: Arc::new(primary),
            make_extra,
            extras: Mutex::default(),
        }
    }

    fn source(&self, account: &str) -> Option<Arc<TokenSource>> {
        if account == DEFAULT_ACCOUNT {
            return Some(self.primary.clone());
        }
        let mut extras = lock(&self.extras);
        if let Some(source) = extras.get(account) {
            return Some(source.clone());
        }
        let source = Arc::new((self.make_extra)(account)?);
        extras.insert(account.into(), source.clone());
        Some(source)
    }

    /// Read every sign-in again on next use: one may have just changed.
    fn forget(&self) {
        self.primary.forget();
        for source in lock(&self.extras).values() {
            source.forget();
        }
    }

    fn keep(&self, accounts: &[Extra]) {
        lock(&self.extras).retain(|id, _| accounts.iter().any(|a| &a.id == id));
    }
}

/// Why a call failed, before it is put in the window's words.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Failure {
    SignIn,
    Timeout,
    Other,
    BadPayload,
}

impl From<AuthError> for Failure {
    fn from(error: AuthError) -> Self {
        match error {
            AuthError::SignedOut | AuthError::Ended => Self::SignIn,
            _ => Self::Other,
        }
    }
}

impl From<WireError> for Failure {
    fn from(error: WireError) -> Self {
        match error.kind {
            Kind::Auth => Self::SignIn,
            Kind::Timeout => Self::Timeout,
            _ => Self::Other,
        }
    }
}

/// One bot's stored conversation: its feed cursor and its rows by seq.
#[derive(Clone, PartialEq)]
struct Transcript {
    cursor: Value,
    rows: BTreeMap<i128, Value>,
}

impl Transcript {
    fn ordered(&self) -> Vec<Value> {
        self.rows.values().cloned().collect()
    }

    /// A cursor the feed can resume from: generation and afterUpdatedSeq as strings.
    fn resumable(&self) -> Option<Value> {
        let text = |key| self.cursor.get(key).and_then(Value::as_str).is_some();
        (text("generation") && text("afterUpdatedSeq")).then(|| self.cursor.clone())
    }
}

#[derive(Clone, PartialEq)]
struct ConnState {
    label: &'static str,
    detail: String,
    ready: bool,
}

#[derive(Default)]
struct State {
    agent: Option<String>,
    /// Bots in the order the accounts listed them: id and name.
    bots: Vec<(String, String)>,
    bot_accounts: HashMap<String, String>,
    extras: Vec<Extra>,
    /// Each account's readiness after the last check.
    account_ready: HashMap<String, bool>,
    checking: bool,
    checked_at: Option<Instant>,
    state: Option<ConnState>,
    revision: i64,
    reset_revision: i64,
    feed: HashMap<String, Map<String, Value>>,
    updated: HashMap<String, i64>,
    transcripts: HashMap<String, Transcript>,
    /// Rows of older pages, by bot and entry id (at most 2000 a bot), so cards and files
    /// on them can still be answered and opened.
    older: HashMap<String, Vec<(String, Value)>>,
    /// The file name of each attachment sent lately, by bot and message id (at most 100),
    /// so its echo shows the name.
    sends: VecDeque<(String, String, String)>,
    /// Each bot's profile as last read or saved, and when.
    profiles: HashMap<String, (Instant, Value)>,
    /// Bumped when the bots change: a feed task of an older generation stops.
    generation: u64,
    watchers: Vec<tokio::task::JoinHandle<()>>,
}

impl State {
    fn connection(&self) -> ConnState {
        self.state.clone().unwrap_or(ConnState {
            label: "Checking",
            detail: CHECKING.into(),
            ready: false,
        })
    }

    fn has_bot(&self, agent: &str) -> bool {
        self.bots.iter().any(|(id, _)| id == agent)
    }

    fn route(&self, agent: &str) -> String {
        if self.agent.as_deref() == Some(agent) {
            "grok".into()
        } else {
            format!("grok-{agent}")
        }
    }

    fn resolve(&self, route: &str) -> Result<String, GrokError> {
        let agent = if route == "grok" {
            self.agent.clone()
        } else {
            route.strip_prefix("grok-").map(String::from)
        };
        match agent.filter(|agent| self.has_bot(agent)) {
            Some(agent) => Ok(agent),
            None if route == "grok" => Err(GrokError(self.connection().detail)),
            None => Err(refused(GONE)),
        }
    }

    fn account_of(&self, agent: &str) -> String {
        self.bot_accounts
            .get(agent)
            .cloned()
            .unwrap_or_else(|| DEFAULT_ACCOUNT.into())
    }
}

/// A bot as the status reply lists it.
pub struct Bot {
    pub route: String,
    pub name: String,
}

pub struct Grok {
    wire: Wire,
    accounts: Accounts,
    config: Config,
    state: Mutex<State>,
    revision: tokio::sync::watch::Sender<i64>,
    /// Snapshots are numbered so a late write never replaces a newer one.
    cache_seq: AtomicU64,
    cache_written: Mutex<u64>,
    /// Tells the window to read `/api/status` again.
    on_status: Box<dyn Fn() + Send + Sync>,
    voice: Mutex<voice::Calls>,
    viewers: Mutex<Vec<computer::Viewer>>,
    logins: Mutex<signin::Logins>,
    gateways: tokio::sync::Mutex<HashMap<String, actions::Gateway>>,
}

impl Grok {
    pub fn new(
        wire: Wire,
        accounts: Accounts,
        config: Config,
        on_status: Box<dyn Fn() + Send + Sync>,
    ) -> Arc<Self> {
        let extras = load_extras(&config.accounts_path);
        Arc::new(Self {
            wire,
            accounts,
            config,
            state: Mutex::new(State {
                extras,
                ..State::default()
            }),
            revision: tokio::sync::watch::channel(0).0,
            cache_seq: AtomicU64::new(0),
            cache_written: Mutex::new(0),
            on_status,
            voice: Mutex::default(),
            viewers: Mutex::default(),
            logins: Mutex::default(),
            gateways: tokio::sync::Mutex::default(),
        })
    }

    // The roster and the connection (G4).

    /// The connection state, checking again when it is due. Signed out, only `check`
    /// (someone asked) checks again: Agent Hub kept a signed-out check from reading the
    /// app's Keychain key, which can show a macOS prompt, and so does the core.
    pub fn connection(self: &Arc<Self>, force: bool) -> (&'static str, String, bool) {
        let mut state = lock(&self.state);
        let signed_out = state.checked_at.is_some() && state.connection().label == "Sign in";
        let due = state
            .checked_at
            .is_none_or(|at| at.elapsed() > self.config.timing.reprobe);
        if !state.checking && !signed_out && (force || due) {
            state.checking = true;
            tokio::spawn(self.clone().probe());
        }
        let conn = state.connection();
        (conn.label, conn.detail, conn.ready)
    }

    /// Check the sign-in now, signed out or not: someone asked, or it just changed.
    pub fn check(self: &Arc<Self>) {
        self.accounts.forget();
        let mut state = lock(&self.state);
        if !state.checking {
            state.checking = true;
            tokio::spawn(self.clone().probe());
        }
    }

    async fn call(
        &self,
        account: &str,
        method: &str,
        body: &Value,
        headers: &[(&str, String)],
        timeout: Duration,
    ) -> Result<Value, Failure> {
        let source = self.accounts.source(account).ok_or(Failure::SignIn)?;
        let token = source.token().await?;
        let answer = self.wire.call(&token, method, body, headers, timeout).await;
        if answer.as_ref().is_err_and(|e| e.kind == Kind::Auth) {
            source.forget();
        }
        Ok(answer?)
    }

    async fn list_agents(
        &self,
        account: &str,
        timeout: Duration,
    ) -> Result<Vec<transcript::Agent>, Failure> {
        let raw = self
            .call(account, "ListGrokBotAgents", &json!({}), &[], timeout)
            .await?;
        transcript::parse_agents(&raw).ok_or(Failure::BadPayload)
    }

    /// `probe`: list every account's bots, pick the primary one, and restart the feed
    /// when the bots changed.
    pub async fn probe(self: Arc<Self>) {
        let extras = load_extras(&self.config.accounts_path);
        self.accounts.keep(&extras);
        let mut bots: Vec<(String, String)> = Vec::new();
        let mut bot_accounts = HashMap::new();
        let mut ready = HashMap::new();
        let primary = self.list_agents(DEFAULT_ACCOUNT, READ_TIMEOUT).await;
        let primary_error = match primary {
            Ok(agents) => {
                for agent in agents.into_iter().filter(|a| a.is_bot) {
                    if !bot_accounts.contains_key(&agent.agent_id) {
                        bot_accounts.insert(agent.agent_id.clone(), DEFAULT_ACCOUNT.to_string());
                        bots.push((agent.agent_id, agent.name));
                    }
                }
                ready.insert(DEFAULT_ACCOUNT.to_string(), true);
                None
            }
            Err(error) => {
                ready.insert(DEFAULT_ACCOUNT.to_string(), false);
                Some(error)
            }
        };
        for extra in &extras {
            match self.list_agents(&extra.id, EXTRA_PROBE_TIMEOUT).await {
                Ok(agents) => {
                    for agent in agents.into_iter().filter(|a| a.is_bot) {
                        if !bot_accounts.contains_key(&agent.agent_id) {
                            bot_accounts.insert(agent.agent_id.clone(), extra.id.clone());
                            let name = if agent.name.is_empty() {
                                "Grok Bot".into()
                            } else {
                                agent.name
                            };
                            bots.push((agent.agent_id, name));
                        }
                    }
                    ready.insert(extra.id.clone(), true);
                }
                Err(_) => {
                    ready.insert(extra.id.clone(), false);
                }
            }
        }
        let selector = &self.config.selector;
        let (agent, conn) = if !bots.is_empty() {
            let matches: Vec<&String> = bots
                .iter()
                .filter(|(id, name)| id == selector || name == selector)
                .map(|(id, _)| id)
                .collect();
            if matches.len() == 1 {
                (
                    Some(matches[0].clone()),
                    ("Connected", USING_SIGN_IN.to_string(), true),
                )
            } else if primary_error.is_some() {
                (
                    Some(bots[0].0.clone()),
                    ("Connected", USING_ACCOUNT.to_string(), true),
                )
            } else {
                (None, ("Choose Grok Bot", CHOOSE.to_string(), false))
            }
        } else if let Some(error) = &primary_error {
            let detail = match error {
                Failure::SignIn => SIGN_IN,
                Failure::Timeout => NO_TRANSCRIPT,
                Failure::Other => UNREACHABLE,
                Failure::BadPayload => UNIDENTIFIED,
            };
            let label = if detail.starts_with("Sign in") {
                "Sign in"
            } else {
                "Connection unavailable"
            };
            (None, (label, detail.to_string(), false))
        } else {
            (None, ("Choose Grok Bot", CHOOSE.to_string(), false))
        };
        let conn = ConnState {
            label: conn.0,
            detail: conn.1,
            ready: conn.2,
        };
        let shown_before;
        let shown_after;
        {
            let mut state = lock(&self.state);
            shown_before = (state.connection(), state.agent.clone(), state.bots.clone());
            let ids = |bots: &[(String, String)]| {
                bots.iter()
                    .map(|(id, _)| id.clone())
                    .collect::<HashSet<_>>()
            };
            let changed = agent != state.agent
                || ids(&bots) != ids(&state.bots)
                || bot_accounts != state.bot_accounts;
            state.agent = agent;
            state.bots = bots;
            state.bot_accounts = bot_accounts;
            state.account_ready = ready;
            state.extras = extras;
            if changed {
                self.reset_feed(&mut state);
                let keep: HashSet<String> = state.bots.iter().map(|(id, _)| id.clone()).collect();
                state.transcripts.retain(|bot, _| keep.contains(bot));
                if !keep.is_empty() {
                    self.restore(&mut state, &keep);
                    let agents: Vec<String> = state.transcripts.keys().cloned().collect();
                    for bot in agents {
                        let entries = Value::Array(state.transcripts[&bot].ordered());
                        self.publish(&mut state, &bot, [("entries", entries)]);
                    }
                    self.start_feed(&mut state);
                }
            }
            state.state = Some(conn);
            state.checked_at = Some(Instant::now());
            state.checking = false;
            shown_after = (state.connection(), state.agent.clone(), state.bots.clone());
        }
        if shown_before != shown_after {
            (self.on_status)();
        }
    }

    pub fn roster(&self) -> Vec<Bot> {
        let state = lock(&self.state);
        state
            .bots
            .iter()
            .map(|(id, name)| Bot {
                route: state.route(id),
                name: if name.is_empty() {
                    "Grok Bot".into()
                } else {
                    name.clone()
                },
            })
            .collect()
    }

    /// `accounts_summary`.
    /// How many Grok connections a bug report counts as ready: each bot, or the sign-in
    /// alone while it has none.
    pub fn ready_count(&self) -> usize {
        let state = lock(&self.state);
        match state.bots.len() {
            0 => usize::from(state.connection().ready),
            bots => bots,
        }
    }

    /// Tells the window to read `/api/status` again.
    pub fn status_changed(&self) {
        (self.on_status)();
    }

    pub fn accounts_summary(&self) -> Vec<Value> {
        let state = lock(&self.state);
        let count = |account: &str| {
            state
                .bot_accounts
                .values()
                .filter(|a| *a == account)
                .count()
        };
        let mut rows = Vec::new();
        let primary = count(DEFAULT_ACCOUNT);
        if state.account_ready.get(DEFAULT_ACCOUNT) == Some(&true) || primary > 0 {
            rows.push(
                json!({"id": DEFAULT_ACCOUNT, "label": "Primary Grok account", "ready": true,
                             "botsCount": primary, "canRemove": false}),
            );
        }
        for extra in &state.extras {
            rows.push(json!({"id": extra.id, "label": extra.label,
                             "ready": state.account_ready.get(&extra.id) == Some(&true),
                             "botsCount": count(&extra.id), "canRemove": true}));
        }
        rows
    }

    // The live feed (G6).

    fn reset_feed(&self, state: &mut State) {
        state.generation += 1;
        for watcher in state.watchers.drain(..) {
            watcher.abort();
        }
        state.feed.clear();
        state.updated.clear();
        state.revision += 1;
        state.reset_revision = state.revision;
        self.revision.send_replace(state.revision);
    }

    fn publish<const N: usize>(&self, state: &mut State, agent: &str, update: [(&str, Value); N]) {
        let current = state.feed.entry(agent.to_string()).or_default();
        if update
            .iter()
            .any(|(name, value)| current.get(*name) != Some(value))
        {
            for (name, value) in update {
                current.insert(name.into(), value);
            }
            state.revision += 1;
            state.updated.insert(agent.to_string(), state.revision);
            self.revision.send_replace(state.revision);
        }
    }

    fn start_feed(self: &Arc<Self>, state: &mut State) {
        let mut by_account: Vec<(String, Vec<String>)> = Vec::new();
        for (agent, _) in &state.bots {
            let account = state.account_of(agent);
            match by_account.iter_mut().find(|(a, _)| *a == account) {
                Some((_, agents)) => agents.push(agent.clone()),
                None => by_account.push((account, vec![agent.clone()])),
            }
        }
        let generation = state.generation;
        for (account, agents) in by_account {
            let task = tokio::spawn(self.clone().watch_account(account, agents, generation));
            state.watchers.push(task);
        }
    }

    fn current(&self, generation: u64) -> bool {
        lock(&self.state).generation == generation
    }

    /// One account's feed, restarted with backoff whenever it closes, until the bots change.
    async fn watch_account(self: Arc<Self>, account: String, agents: Vec<String>, generation: u64) {
        let timing = self.config.timing.clone();
        let mut delay = Duration::ZERO;
        loop {
            let started = Instant::now();
            self.run_feed(&account, &agents, generation).await;
            {
                let mut state = lock(&self.state);
                if state.generation != generation {
                    return;
                }
                for agent in &agents {
                    self.publish(
                        &mut state,
                        agent,
                        [("streaming", json!(false)), ("activity", Value::Null)],
                    );
                }
            }
            delay = if started.elapsed() >= timing.healthy || delay.is_zero() {
                timing.retry_min
            } else {
                (delay * 2).min(timing.retry_max)
            };
            tokio::time::sleep(delay).await;
            if !self.current(generation) {
                return;
            }
        }
    }

    /// A feed update for one bot, as the worker's `emitStream('grok', ...)`.
    fn feed_update<const N: usize>(
        &self,
        generation: u64,
        agent: &str,
        update: [(&str, Value); N],
    ) {
        let mut state = lock(&self.state);
        if state.generation == generation && state.has_bot(agent) {
            self.publish(&mut state, agent, update);
        }
    }

    fn feed_transcript(
        &self,
        generation: u64,
        agent: &str,
        cursor: &Value,
        entries: &[Value],
        replace: bool,
    ) {
        let snapshot = {
            let mut state = lock(&self.state);
            if state.generation != generation || !state.has_bot(agent) {
                return;
            }
            self.save_transcript(&mut state, agent, cursor, entries, replace)
        };
        if let Some(snapshot) = snapshot {
            self.write_cache(snapshot);
        }
    }

    async fn load_conversation(&self, token: &str, generation: u64, agent: &str) -> Option<Value> {
        let body = json!({"agentId": agent, "sessionId": "", "limit": PAGE});
        let raw = self
            .wire
            .call(
                token,
                "ListGrokBotTranscriptEntries",
                &body,
                &[],
                FEED_TIMEOUT,
            )
            .await
            .ok()?;
        let entries = transcript::parse_entries(raw.get("entries")).ok()?;
        let page_generation = match raw.get("generation") {
            None | Some(Value::Null) => "0".to_string(),
            Some(Value::String(text)) => text.clone(),
            Some(other) => other.to_string(),
        };
        let cursor = transcript::cursor(agent, &page_generation, &entries, "0");
        self.feed_transcript(generation, agent, &cursor, &entries, false);
        Some(cursor)
    }

    /// `readTranscriptSince`: every row updated after `after`, paging back.
    async fn read_since(
        &self,
        token: &str,
        agent: &str,
        after: &str,
    ) -> Result<(String, Vec<Value>), Failure> {
        let mut rows: BTreeMap<i128, Value> = BTreeMap::new();
        let mut before: Option<String> = None;
        let generation = loop {
            let mut body = json!({"agentId": agent, "sessionId": "", "limit": PAGE});
            if let Some(before) = &before {
                body["beforeSeq"] = json!(before);
            }
            let raw = self
                .wire
                .call(
                    token,
                    "ListGrokBotTranscriptEntries",
                    &body,
                    &[],
                    FEED_TIMEOUT,
                )
                .await?;
            if !raw.is_object() {
                return Err(Failure::BadPayload);
            }
            let generation =
                transcript::parse_int64(raw.get("generation")).map_err(|_| Failure::BadPayload)?;
            let entries =
                transcript::parse_entries(raw.get("entries")).map_err(|_| Failure::BadPayload)?;
            for entry in &entries {
                if transcript::compare_seq(transcript::updated_seq_of(entry), after).is_gt() {
                    let seq = transcript::py_int(&json!(transcript::seq_of(entry))).unwrap_or(0);
                    rows.insert(seq, entry.clone());
                }
            }
            let oldest = entries.first().map(|e| transcript::seq_of(e).to_string());
            let reached = oldest
                .as_deref()
                .is_none_or(|oldest| transcript::compare_seq(oldest, after).is_le());
            let stalled = matches!((&before, &oldest), (Some(b), Some(o)) if transcript::compare_seq(o, b).is_ge());
            if entries.len() < PAGE || reached || stalled {
                break generation;
            }
            before = oldest;
        };
        Ok((generation, rows.into_values().collect()))
    }

    async fn run_feed(self: &Arc<Self>, account: &str, agents: &[String], generation: u64) {
        let Some(source) = self.accounts.source(account) else {
            return;
        };
        let Ok(token) = source.token().await else {
            return;
        };
        let saved: HashMap<String, Value> = {
            let state = lock(&self.state);
            agents
                .iter()
                .filter_map(|agent| {
                    let mut cursor = state.transcripts.get(agent)?.resumable()?;
                    cursor["agentId"] = json!(agent);
                    Some((agent.clone(), cursor))
                })
                .collect()
        };
        let mut loads = Vec::new();
        for agent in agents.iter().filter(|a| !saved.contains_key(*a)) {
            let (me, token, agent) = (self.clone(), token.clone(), agent.clone());
            loads.push((
                agent.clone(),
                tokio::spawn(async move { me.load_conversation(&token, generation, &agent).await }),
            ));
        }
        let profiles = {
            let (me, token, ids) = (self.clone(), token.clone(), agents.to_vec());
            tokio::spawn(async move {
                let Ok(raw) = me
                    .wire
                    .call(&token, "ListGrokBotAgents", &json!({}), &[], FEED_TIMEOUT)
                    .await
                else {
                    return;
                };
                for row in raw
                    .get("agents")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let Some(row) = row.as_object() else { continue };
                    let Some(agent) = row.get("agentId").and_then(Value::as_str) else {
                        continue;
                    };
                    if ids.iter().any(|id| id == agent) {
                        if let Some(profile) = transcript::row_avatar(row) {
                            me.feed_update(generation, agent, [("profile", profile)]);
                        }
                    }
                }
            })
        };
        let statuses = {
            let (me, token, ids) = (self.clone(), token.clone(), agents.to_vec());
            tokio::spawn(async move {
                let body = json!({ "agentIds": ids });
                let Ok(raw) = me
                    .wire
                    .call(&token, "ListGrokBotAgentStatuses", &body, &[], FEED_TIMEOUT)
                    .await
                else {
                    return;
                };
                for (agent, activity) in transcript::statuses(&raw) {
                    if ids.contains(&agent) {
                        me.feed_update(generation, &agent, [("activity", json!(activity))]);
                    }
                }
            })
        };
        let mut loaded = HashMap::new();
        for (agent, load) in loads {
            if let Ok(Some(cursor)) = load.await {
                loaded.insert(agent, cursor);
            }
        }
        let _ = profiles.await;
        let _ = statuses.await;
        if !self.current(generation) {
            return;
        }
        let mut open: Vec<(String, Value)> = agents
            .iter()
            .filter_map(|agent| {
                let cursor = saved.get(agent).or_else(|| loaded.get(agent))?;
                Some((agent.clone(), cursor.clone()))
            })
            .collect();
        if open.is_empty() {
            return;
        }
        let body = json!({"cursors": open.iter().map(|(_, c)| c.clone()).collect::<Vec<_>>(),
                          "includeUnlistedAgents": true});
        let Ok(mut stream) = self
            .wire
            .stream(&token, "WatchGrokBotTranscripts", &body, STREAM_TIMEOUT)
            .await
        else {
            return;
        };
        while let Ok(Some(frame)) = stream.next().await {
            if !self.current(generation) {
                return;
            }
            let Ok(events) = transcript::frame_events(&frame) else {
                return;
            };
            for event in events {
                match event {
                    Event::Connected => {
                        for (agent, _) in &open {
                            self.feed_update(generation, agent, [("streaming", json!(true))]);
                        }
                    }
                    Event::Other => {}
                    Event::AgentState { agent, activity } => {
                        if open.iter().any(|(a, _)| *a == agent) {
                            self.feed_update(generation, &agent, [("activity", json!(activity))]);
                        }
                    }
                    Event::Cleared {
                        agent,
                        generation: new,
                    } => {
                        if let Some(slot) = open.iter_mut().find(|(a, _)| *a == agent) {
                            let cleared = transcript::cursor(&agent, &new, &[], "0");
                            slot.1 = cleared.clone();
                            self.feed_transcript(generation, &agent, &cleared, &[], true);
                            return;
                        }
                    }
                    Event::CursorTooOld { agent } => {
                        let Some(slot) = open.iter_mut().find(|(a, _)| *a == agent) else {
                            continue;
                        };
                        let cursor = slot.1.clone();
                        let after = cursor["afterUpdatedSeq"]
                            .as_str()
                            .unwrap_or("0")
                            .to_string();
                        let Ok((page_generation, entries)) =
                            self.read_since(&token, &agent, &after).await
                        else {
                            return;
                        };
                        if Some(page_generation.as_str()) != cursor["generation"].as_str()
                            || entries.is_empty()
                        {
                            self.load_conversation(&token, generation, &agent).await;
                        } else {
                            let next =
                                transcript::cursor(&agent, &page_generation, &entries, &after);
                            self.feed_transcript(generation, &agent, &next, &entries, false);
                        }
                        return;
                    }
                    Event::Rows { agent, entries } => {
                        let Some(slot) = open.iter_mut().find(|(a, _)| *a == agent) else {
                            continue;
                        };
                        let after = slot.1["afterUpdatedSeq"]
                            .as_str()
                            .unwrap_or("0")
                            .to_string();
                        let fresh: Vec<Value> = entries
                            .into_iter()
                            .filter(|e| {
                                transcript::compare_seq(transcript::updated_seq_of(e), &after)
                                    .is_gt()
                            })
                            .collect();
                        if fresh.is_empty() {
                            continue;
                        }
                        let gen = slot.1["generation"].as_str().unwrap_or("0").to_string();
                        let next = transcript::cursor(&agent, &gen, &fresh, &after);
                        slot.1 = next.clone();
                        self.feed_transcript(generation, &agent, &next, &fresh, false);
                    }
                }
            }
        }
    }

    // Transcripts and the history cache (G5).

    /// `save_transcript`, under the state lock. Returns the cache snapshot to write.
    fn save_transcript(
        &self,
        state: &mut State,
        agent: &str,
        cursor: &Value,
        entries: &[Value],
        replace: bool,
    ) -> Option<(u64, Vec<u8>)> {
        let mut cursor = cursor.as_object()?.clone();
        cursor.get("generation")?;
        cursor.insert("agentId".into(), json!(agent));
        let cursor = Value::Object(cursor);
        let previous = state.transcripts.get(agent).cloned();
        let mut rows = match &previous {
            Some(previous)
                if !replace && previous.cursor.get("generation") == cursor.get("generation") =>
            {
                previous.rows.clone()
            }
            _ => BTreeMap::new(),
        };
        for entry in entries {
            let Some(object) = entry.as_object() else {
                continue;
            };
            if !object.contains_key("kind") {
                continue;
            }
            let Some(seq) = object.get("seq").and_then(transcript::py_int) else {
                continue;
            };
            let sent = object
                .get("clientNonce")
                .and_then(Value::as_str)
                .and_then(|nonce| {
                    let at = state
                        .sends
                        .iter()
                        .position(|(bot, id, _)| bot == agent && id == nonce)?;
                    state.sends.remove(at).map(|(_, _, name)| name)
                });
            let name = sent.or_else(|| {
                rows.get(&seq)
                    .and_then(|row| row.get("attachmentName"))
                    .and_then(Value::as_str)
                    .map(String::from)
            });
            match transcript::cached_entry(entry, name.as_deref()) {
                Some(row) => {
                    rows.insert(seq, row);
                }
                None => {
                    rows.remove(&seq);
                }
            }
        }
        let saved = Transcript { cursor, rows };
        let mut snapshot = None;
        if previous.as_ref() != Some(&saved) {
            state.transcripts.insert(agent.to_string(), saved.clone());
            snapshot = Some(self.snapshot(state));
        }
        self.publish(state, agent, [("entries", Value::Array(saved.ordered()))]);
        snapshot
    }

    fn snapshot(&self, state: &State) -> (u64, Vec<u8>) {
        let transcripts: Map<String, Value> = state
            .transcripts
            .iter()
            .map(|(bot, saved)| {
                (
                    bot.clone(),
                    json!({"cursor": saved.cursor, "entries": saved.ordered()}),
                )
            })
            .collect();
        let body = json!({"version": CACHE_VERSION, "transcripts": transcripts});
        let seq = self.cache_seq.fetch_add(1, Ordering::SeqCst) + 1;
        (seq, body.to_string().into_bytes())
    }

    fn write_cache(&self, (seq, bytes): (u64, Vec<u8>)) {
        let mut written = lock(&self.cache_written);
        if seq <= *written {
            return;
        }
        // A failed write keeps the conversation in memory; the feed rebuilds the cache.
        if write_private(&self.config.cache_path, &bytes).is_ok() {
            *written = seq;
        }
    }

    /// `restore_transcripts`: the saved conversations of bots not loaded yet.
    fn restore(&self, state: &mut State, bots: &HashSet<String>) {
        let Some(saved) = std::fs::read(&self.config.cache_path)
            .ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        else {
            return;
        };
        if saved.get("version").and_then(Value::as_f64) != Some(CACHE_VERSION as f64) {
            return;
        }
        let Some(transcripts) = saved.get("transcripts").and_then(Value::as_object) else {
            return;
        };
        for (agent, kept) in transcripts {
            if !bots.contains(agent) || state.transcripts.contains_key(agent) {
                continue;
            }
            let Some(cursor) = kept.get("cursor").and_then(Value::as_object) else {
                continue;
            };
            let valid = ["generation", "afterUpdatedSeq"].iter().all(|key| {
                cursor
                    .get(*key)
                    .and_then(Value::as_str)
                    .is_some_and(transcript::digits)
            });
            if !valid {
                continue;
            }
            let mut cursor = cursor.clone();
            cursor.insert("agentId".into(), json!(agent));
            let Some(entries) = kept.get("entries").and_then(Value::as_array) else {
                return;
            };
            let mut rows = BTreeMap::new();
            for row in entries.iter().filter(|row| row.get("seq").is_some()) {
                // Python's int() failing here stops the restore, as it did there.
                let Some(seq) = row.get("seq").and_then(transcript::py_int) else {
                    return;
                };
                rows.insert(seq, row.clone());
            }
            state.transcripts.insert(
                agent.clone(),
                Transcript {
                    cursor: Value::Object(cursor),
                    rows,
                },
            );
        }
    }

    /// `updates(after)`: waits until the feed moved past `after`, then what changed.
    pub async fn updates(&self, after: i64) -> Value {
        let mut changes = self.revision.subscribe();
        let deadline = tokio::time::Instant::now() + self.config.timing.updates;
        loop {
            {
                let state = lock(&self.state);
                if state.revision != after {
                    let reset = after > state.revision || after < state.reset_revision;
                    let bots: Map<String, Value> = state
                        .feed
                        .iter()
                        .filter(|(agent, _)| {
                            reset || state.updated.get(*agent).copied().unwrap_or(0) > after
                        })
                        .map(|(agent, value)| {
                            let mut bot = value.clone();
                            if let Some(Value::Array(entries)) = bot.remove("entries") {
                                let route = |id: &str| state.route(id);
                                bot.insert(
                                    "messages".into(),
                                    Value::Array(transcript::grok_messages(&entries, Some(&route))),
                                );
                            }
                            (state.route(agent), Value::Object(bot))
                        })
                        .collect();
                    return json!({"revision": state.revision, "reset": reset, "bots": bots});
                }
            }
            if tokio::time::timeout_at(deadline, changes.changed())
                .await
                .is_err()
            {
                return json!({"revision": lock(&self.state).revision});
            }
        }
    }

    // Reading (G5) and sending (G7).

    /// `known_row`: a row of the live conversation, else of an older page read since.
    fn known_row(&self, agent: &str, entry: &str) -> Option<Value> {
        let state = lock(&self.state);
        let live = state.transcripts.get(agent).and_then(|saved| {
            saved
                .rows
                .values()
                .find(|row| row.get("entryId").and_then(Value::as_str) == Some(entry))
        });
        live.cloned().or_else(|| {
            state
                .older
                .get(agent)?
                .iter()
                .find(|(id, _)| id == entry)
                .map(|(_, row)| row.clone())
        })
    }

    fn target(&self, route: &str) -> Result<(String, String), GrokError> {
        let state = lock(&self.state);
        let agent = state.resolve(route)?;
        let account = state.account_of(&agent);
        Ok((agent, account))
    }

    /// `/api/messages/<route>`: the live conversation, else the newest page from Grok.
    pub async fn messages(&self, route: &str) -> Result<Value, GrokError> {
        let (agent, account) = self.target(route)?;
        let live = {
            let state = lock(&self.state);
            state
                .feed
                .get(&agent)
                .and_then(|bot| bot.get("entries"))
                .and_then(Value::as_array)
                .cloned()
        };
        let entries = match live {
            Some(entries) => entries,
            None => {
                let body = json!({"agentId": agent, "sessionId": "", "limit": PAGE});
                let raw = self
                    .call(
                        &account,
                        "ListGrokBotTranscriptEntries",
                        &body,
                        &[],
                        READ_TIMEOUT,
                    )
                    .await
                    .map_err(|failure| match failure {
                        Failure::SignIn => refused(SIGN_IN),
                        Failure::Timeout => refused(NO_TRANSCRIPT),
                        _ => refused(UNREACHABLE),
                    })?;
                transcript::parse_entries(raw.get("entries")).map_err(|_| refused(UNREACHABLE))?
            }
        };
        let state = lock(&self.state);
        let route = |id: &str| state.route(id);
        Ok(Value::Array(transcript::grok_messages(
            &entries,
            Some(&route),
        )))
    }

    /// `/api/<route>/history?before=`: one older page, oldest first.
    pub async fn history(&self, route: &str, before: &str) -> Result<Value, GrokError> {
        if !transcript::digits(before) {
            return Err(refused(BEFORE));
        }
        let (agent, account) = self.target(route)?;
        let body = json!({"agentId": agent, "sessionId": "", "limit": PAGE, "beforeSeq": before});
        let raw = self
            .call(
                &account,
                "ListGrokBotTranscriptEntries",
                &body,
                &[],
                READ_TIMEOUT,
            )
            .await
            .map_err(|failure| match failure {
                Failure::Timeout => refused(SLOW),
                _ => refused(UNREACHED),
            })?;
        let count = raw
            .get("entries")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let entries = transcript::parse_entries(raw.get("entries")).map_err(|_| refused(UNREAD))?;
        let rows: Vec<Value> = entries
            .iter()
            .filter_map(|entry| transcript::cached_entry(entry, None))
            .collect();
        let mut state = lock(&self.state);
        let kept = state.older.entry(agent.clone()).or_default();
        for row in &rows {
            let Some(id) = row.get("entryId").and_then(Value::as_str) else {
                continue;
            };
            match kept.iter_mut().find(|(seen, _)| seen == id) {
                Some(slot) => slot.1 = row.clone(),
                None => kept.push((id.to_string(), row.clone())),
            }
        }
        let over = kept.len().saturating_sub(OLDER_KEPT);
        kept.drain(..over);
        let state = &*state;
        let route = |id: &str| state.route(id);
        Ok(
            json!({"messages": transcript::grok_messages(&rows, Some(&route)), "more": count >= PAGE}),
        )
    }

    /// Sends `text` at once (ruling D2): the server's QUEUED comes back as `queued`.
    pub async fn send(&self, route: &str, text: &str) -> Result<Value, GrokError> {
        let (agent, account) = self.target(route)?;
        let not_sent = if account == DEFAULT_ACCOUNT {
            NOT_SENT
        } else {
            NOT_SENT_EXTRA
        };
        let message_id = uuid_v4();
        let mut body = json!({"agentId": agent, "sessionId": "", "messageId": message_id, "text": text,
                              "sentAtMs": super::accounts::now_ms().to_string()});
        if let Some(language) = &self.config.locale.language {
            body["language"] = json!(language);
        }
        let headers: Vec<(&str, String)> = self
            .config
            .locale
            .time_zone
            .iter()
            .map(|zone| ("x-cursor-timezone", zone.clone()))
            .collect();
        let raw = self
            .call(
                &account,
                "SendGrokBotUserMessage",
                &body,
                &headers,
                SEND_TIMEOUT,
            )
            .await
            .map_err(|failure| match failure {
                Failure::SignIn => refused(SIGN_IN),
                _ => refused(not_sent),
            })?;
        let delivery = raw.get("delivery").and_then(Value::as_str).unwrap_or("");
        if raw.get("dispatched") != Some(&Value::Bool(true)) || delivery.ends_with("REFUSED") {
            return Err(refused(not_sent));
        }
        Ok(json!({"queued": delivery.ends_with("QUEUED"), "sentMessageId": message_id}))
    }
}

/// A random version 4 UUID, as `uuid4()` writes it.
pub fn uuid_v4() -> String {
    let mut bytes = random_bytes(16);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// The app's language code for a locale tag (`appLanguage` in grokbot-core).
pub fn app_language(tag: &str) -> Option<String> {
    const LANGUAGES: [(&str, &[&str]); 34] = [
        ("pl", &["pl"]),
        ("es", &["es"]),
        ("hi", &["hi"]),
        ("pt", &["pt"]),
        ("ja", &["ja"]),
        ("fr", &["fr"]),
        ("ko", &["ko"]),
        ("de", &["de"]),
        ("ru", &["ru"]),
        ("tr", &["tr"]),
        ("ar", &["ar"]),
        ("it", &["it"]),
        ("sv", &["sv"]),
        ("uk", &["uk"]),
        ("nl", &["nl"]),
        ("el", &["el"]),
        ("af", &["af"]),
        ("he", &["he", "iw"]),
        ("vi", &["vi"]),
        ("id", &["id", "in"]),
        ("ur", &["ur"]),
        ("th", &["th"]),
        ("bn", &["bn"]),
        ("cs", &["cs"]),
        ("hu", &["hu"]),
        ("nb", &["nb", "no", "nn"]),
        ("da", &["da"]),
        ("fi", &["fi"]),
        ("mr", &["mr"]),
        ("te", &["te"]),
        ("sw", &["sw"]),
        ("ha", &["ha"]),
        ("ta", &["ta"]),
        ("en", &["en"]),
    ];
    let lower = tag.trim().to_lowercase().replace('_', "-");
    let starts = |tags: &[&str]| {
        tags.iter()
            .any(|t| lower == *t || lower.starts_with(&format!("{t}-")))
    };
    if ["zh", "zh-cn", "zh-sg", "yue-cn"].contains(&lower.as_str())
        || starts(&["zh-hans", "yue-hans"])
    {
        return Some("zh-CN".into());
    }
    if ["zh-tw", "zh-hk", "zh-mo", "yue", "yue-hk", "yue-mo"].contains(&lower.as_str())
        || starts(&["zh-hant", "yue-hant"])
    {
        return Some("zh-TW".into());
    }
    LANGUAGES
        .iter()
        .find(|(_, tags)| starts(tags))
        .map(|(code, _)| (*code).to_string())
}

/// The time zone and language grokbot sends from this Mac: `GROKBOT_TIMEZONE` (an IANA
/// name, or `off`), else the system zone; the language from the system locale. Nothing off
/// macOS, where the server would replace the owner's zone with a machine's.
pub fn system_locale() -> Locale {
    if !cfg!(target_os = "macos") {
        return Locale::default();
    }
    let zoneinfo = std::path::Path::new("/usr/share/zoneinfo");
    let named = |name: &str| {
        let name = name.trim();
        (!name.is_empty()
            && !name.starts_with(['+', '-'])
            && !name.contains("..")
            && zoneinfo.join(name).is_file())
        .then(|| name.to_string())
    };
    let time_zone = match std::env::var("GROKBOT_TIMEZONE")
        .ok()
        .filter(|v| !v.trim().is_empty())
    {
        Some(setting) if setting.trim().eq_ignore_ascii_case("off") => None,
        Some(setting) => named(&setting),
        None => std::fs::read_link("/etc/localtime")
            .ok()
            .and_then(|target| {
                let text = target.to_string_lossy().into_owned();
                text.split_once("zoneinfo/")
                    .and_then(|(_, name)| named(name))
            }),
    };
    let language = std::process::Command::new("/usr/bin/defaults")
        .args(["read", "-g", "AppleLocale"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| {
            let tag = String::from_utf8_lossy(&out.stdout);
            let tag = tag.trim().split('@').next().unwrap_or("").to_string();
            app_language(&tag)
        });
    Locale {
        time_zone,
        language,
    }
}

#[cfg(test)]
pub mod testing {
    //! A Grok service over fakes: accounts in memory, the backend on a local port, files
    //! in a temp folder.
    use super::*;
    use crate::dot::fake::{Fake, Reply, Seen};
    use crate::grok::accounts::fake::{jwt, pair, Memory};
    use crate::grok::accounts::{now_ms, Refresher, CLIENT_ID};
    use base64::Engine;
    use std::sync::atomic::AtomicUsize;

    pub const MAIN: &str = "11111111-1111-1111-1111-111111111111";
    pub const OTHER: &str = "22222222-2222-2222-2222-222222222222";
    pub const WORK: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
    pub const EXTRA: &str = "acct-0123456789ab";

    pub struct World {
        pub grok: Arc<Grok>,
        pub fake: Fake,
        pub dir: PathBuf,
        pub statuses: Arc<AtomicUsize>,
        pub primary: Arc<Memory>,
        pub programs: Arc<Programs>,
    }

    impl Drop for World {
        fn drop(&mut self) {
            let mut state = lock(&self.grok.state);
            for watcher in state.watchers.drain(..) {
                watcher.abort();
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// The access token of `account`: the backend tells accounts apart by it.
    pub fn access(account: &str) -> String {
        jwt(now_ms() / 1000 + 3600, account)
    }

    /// Which account a request was made as.
    pub fn account_of(seen: &Seen) -> String {
        let bearer = seen
            .header("authorization")
            .unwrap_or("")
            .trim_start_matches("Bearer ");
        let payload = bearer.split('.').nth(1).unwrap_or("");
        let claims: Value = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload)
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or(Value::Null);
        claims["sub"].as_str().unwrap_or("").to_string()
    }

    /// The RPC a request called.
    pub fn method(seen: &Seen) -> &str {
        seen.path().rsplit('/').next().unwrap_or("")
    }

    pub fn fast() -> Timing {
        Timing {
            reprobe: Duration::from_secs(90),
            retry_min: Duration::from_millis(30),
            retry_max: Duration::from_millis(120),
            healthy: Duration::from_secs(60),
            updates: Duration::from_millis(300),
            login_life: Duration::from_secs(15 * 60),
            poll_first: Duration::from_millis(5),
            poll_most: Duration::from_millis(20),
        }
    }

    /// Records the programs it is asked to run, answering with `codes` by program name
    /// (0 when none is given).
    #[derive(Default)]
    pub struct Programs {
        pub ran: Mutex<Vec<Vec<String>>>,
        pub codes: Mutex<HashMap<String, i32>>,
    }

    impl Programs {
        pub fn lines(&self) -> Vec<Vec<String>> {
            lock(&self.ran).clone()
        }
    }

    impl Run for Programs {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            _: Option<&str>,
            _: Duration,
        ) -> std::io::Result<crate::dot::accounts::Ran> {
            let mut line = vec![program.to_string()];
            line.extend(args.iter().map(|a| a.to_string()));
            lock(&self.ran).push(line);
            let code = lock(&self.codes).get(program).copied().unwrap_or(0);
            Ok(crate::dot::accounts::Ran {
                code: Some(code),
                stdout: Vec::new(),
            })
        }
    }

    pub fn world(
        extras: &[&str],
        signed_in: bool,
        backend: impl Fn(&Seen) -> Reply + Send + Sync + 'static,
    ) -> World {
        world_with(extras, signed_in, backend, |_| {})
    }

    /// A world whose config `tweak` changes before the service starts. Requests to hosts
    /// Grok names go to the fake backend.
    pub fn world_with(
        extras: &[&str],
        signed_in: bool,
        backend: impl Fn(&Seen) -> Reply + Send + Sync + 'static,
        tweak: impl FnOnce(&mut Config),
    ) -> World {
        let dir =
            std::env::temp_dir().join(format!("grok-core-{}", crate::dot::accounts::random_hex(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let listed: Vec<Value> = extras
            .iter()
            .map(|id| json!({"id": id, "label": "Work"}))
            .collect();
        std::fs::write(dir.join("accounts.json"), Value::Array(listed).to_string()).unwrap();
        let fake = Fake::new(backend);
        let refresher = Refresher::new(crate::grok::wire::test_client(), &fake.origin, CLIENT_ID);
        let primary = Memory::holding(signed_in.then(|| pair(&access("default"), "r")));
        let source = TokenSource::new(
            primary.clone(),
            Some(Arc::new(crate::grok::accounts::fake::App(Err(
                AuthError::SignedOut,
            )))),
            refresher.clone(),
        );
        let extra = Box::new(move |account: &str| {
            let store = Memory::holding(Some(pair(&access(account), "r")));
            Some(TokenSource::new(store, None, refresher.clone()))
        });
        let statuses = Arc::new(AtomicUsize::new(0));
        let counted = statuses.clone();
        let programs = Arc::new(Programs::default());
        let mut config = Config {
            selector: "Grok Bot".into(),
            cache_path: dir.join("history-cache.json"),
            accounts_path: dir.join("accounts.json"),
            timing: fast(),
            locale: Locale {
                time_zone: Some("Europe/Berlin".into()),
                language: Some("de".into()),
            },
            files_dir: dir.join("files"),
            home: dir.join("home"),
            mac: true,
            run: programs.clone(),
            auth_base: fake.origin.clone(),
            website: "https://cursor.example".into(),
            relay: Some(Relay {
                http: fake.origin.clone(),
                ws: fake.origin.replace("http://", "ws://"),
            }),
        };
        tweak(&mut config);
        let grok = Grok::new(
            Wire::new(crate::grok::wire::test_client(), &fake.origin),
            Accounts::new(source, extra),
            config,
            Box::new(move || {
                counted.fetch_add(1, Ordering::SeqCst);
            }),
        );
        World {
            grok,
            fake,
            dir,
            statuses,
            primary,
            programs,
        }
    }

    /// A wire row whose body is `body`, base64 JSON as the backend sends it.
    pub fn row(seq: u64, id: &str, body: Value) -> Value {
        let encoded = base64::engine::general_purpose::STANDARD.encode(body.to_string());
        json!({"seq": seq.to_string(), "entryId": id, "body": encoded})
    }

    pub fn said(seq: u64, id: &str, role: &str, text: &str) -> Value {
        row(
            seq,
            id,
            json!({"kind": "message", "role": role, "content": text,
                            "timestampMs": 1796355782760_i64}),
        )
    }

    pub fn agents(rows: &[(&str, &str)]) -> Reply {
        let agents: Vec<Value> = rows
            .iter()
            .map(|(id, name)| json!({"kind": "GROK_BOT_AGENT_KIND_AGENT", "agentId": id, "name": name}))
            .collect();
        Reply::json(200, json!({ "agents": agents }))
    }

    /// Connect envelopes then the end trailer.
    pub fn frames(messages: &[Value], end: bool) -> Reply {
        let mut bytes = Vec::new();
        for message in messages {
            bytes.extend(crate::grok::wire::envelope(message));
        }
        if end {
            let trailer = b"{}";
            bytes.push(2);
            bytes.extend((trailer.len() as u32).to_be_bytes());
            bytes.extend(trailer);
        }
        Reply::bytes(200, "application/connect+json", &bytes)
    }

    pub fn runtime() -> tokio::runtime::Runtime {
        crate::dot::service::testing::runtime()
    }

    /// Runs `probe` to its end.
    pub fn probe(rt: &tokio::runtime::Runtime, grok: &Arc<Grok>) {
        rt.block_on(grok.clone().probe());
    }

    /// Polls until `done` holds, for up to five seconds.
    pub fn eventually(rt: &tokio::runtime::Runtime, mut done: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < until, "timed out");
            let _ = rt;
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Blocks a fake backend thread for good: a stream that stays open.
    pub fn hold() -> Reply {
        std::thread::sleep(Duration::from_secs(600));
        Reply::json(500, json!({}))
    }

    pub fn feed_of(grok: &Grok, agent: &str) -> Map<String, Value> {
        lock(&grok.state)
            .feed
            .get(agent)
            .cloned()
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use crate::dot::fake::Reply;
    use std::sync::atomic::AtomicUsize;

    fn status(grok: &Arc<Grok>) -> (String, String, bool) {
        let state = lock(&grok.state).connection();
        (state.label.into(), state.detail, state.ready)
    }

    #[test]
    fn the_selected_bot_is_primary_and_the_others_get_their_own_routes() {
        let world = world(&[], true, |seen| match method(seen) {
            "ListGrokBotAgents" => agents(&[(OTHER, "Researcher"), (MAIN, "Grok Bot")]),
            "WatchGrokBotTranscripts" => hold(),
            _ => Reply::json(200, json!({})),
        });
        let rt = runtime();
        assert_eq!(
            status(&world.grok),
            ("Checking".into(), CHECKING.into(), false)
        );
        probe(&rt, &world.grok);
        assert_eq!(
            status(&world.grok),
            ("Connected".into(), USING_SIGN_IN.into(), true)
        );
        let roster: Vec<(String, String)> = world
            .grok
            .roster()
            .into_iter()
            .map(|b| (b.route, b.name))
            .collect();
        assert_eq!(
            roster,
            [
                (format!("grok-{OTHER}"), "Researcher".into()),
                ("grok".into(), "Grok Bot".into())
            ]
        );
        assert_eq!(world.statuses.load(Ordering::SeqCst), 1);
        let headers = &world.fake.seen()[0];
        assert_eq!(headers.header("origin"), Some("https://cursor.com"));
        assert_eq!(headers.header("user-agent"), Some("grokbot-core"));
        // Nothing changed: no new status event.
        probe(&rt, &world.grok);
        assert_eq!(world.statuses.load(Ordering::SeqCst), 1);
        assert_eq!(
            lock(&world.grok.state).resolve("grok-missing"),
            Err(refused(GONE))
        );
    }

    #[test]
    fn a_name_matching_no_bot_or_two_asks_to_choose() {
        let world = world(&[], true, |seen| match method(seen) {
            "ListGrokBotAgents" => agents(&[(OTHER, "Grok Bot"), (MAIN, "Grok Bot")]),
            "WatchGrokBotTranscripts" => hold(),
            _ => Reply::json(200, json!({})),
        });
        let rt = runtime();
        probe(&rt, &world.grok);
        assert_eq!(
            status(&world.grok),
            ("Choose Grok Bot".into(), CHOOSE.into(), false)
        );
        assert_eq!(
            lock(&world.grok.state).resolve("grok"),
            Err(refused(CHOOSE))
        );
    }

    #[test]
    fn signed_out_says_sign_in_and_is_only_checked_again_when_asked() {
        let world = world(&[], false, |_| Reply::json(200, json!({})));
        let rt = runtime();
        probe(&rt, &world.grok);
        assert_eq!(
            status(&world.grok),
            ("Sign in".into(), SIGN_IN.into(), false)
        );
        rt.block_on(async {
            world.grok.connection(true);
        });
        assert!(
            !lock(&world.grok.state).checking,
            "no automatic check while signed out"
        );
        rt.block_on(async {
            world.grok.check();
        });
        assert!(lock(&world.grok.state).checking);
        eventually(&rt, || !lock(&world.grok.state).checking);
        assert!(world.fake.seen().is_empty());
    }

    #[test]
    fn backend_failures_read_as_agent_hub_wrote_them() {
        for (reply, label, detail) in [
            (Reply::json(401, json!({})), "Sign in", SIGN_IN),
            (
                Reply::json(500, json!({})),
                "Connection unavailable",
                UNREACHABLE,
            ),
            (
                Reply::json(200, json!({"agents": 3})),
                "Connection unavailable",
                UNIDENTIFIED,
            ),
        ] {
            let world = world(&[], true, move |_| reply.clone());
            let rt = runtime();
            probe(&rt, &world.grok);
            assert_eq!(status(&world.grok), (label.into(), detail.into(), false));
        }
        let world = world(&[], true, |_| Reply::json(200, json!({"agents": []})));
        probe(&runtime(), &world.grok);
        assert_eq!(
            status(&world.grok),
            ("Choose Grok Bot".into(), CHOOSE.into(), false)
        );
    }

    #[test]
    fn extra_accounts_add_their_bots_and_the_summary_counts_them() {
        let world = world(&[EXTRA, "acct-ffffffffffff"], true, |seen| {
            match (account_of(seen).as_str(), method(seen)) {
                ("default", "ListGrokBotAgents") => agents(&[(MAIN, "Grok Bot")]),
                (EXTRA, "ListGrokBotAgents") => Reply::json(
                    200,
                    json!({"agents": [
                {"kind": "GROK_BOT_AGENT_KIND_AGENT", "agentId": WORK, "name": "Helper"},
                {"kind": "GROK_BOT_AGENT_KIND_AGENT", "agentId": MAIN, "name": "Dup"},
                {"kind": "GROK_BOT_AGENT_KIND_ROOM", "agentId": OTHER, "name": "Room"}]}),
                ),
                (_, "ListGrokBotAgents") => Reply::json(500, json!({})),
                (_, "WatchGrokBotTranscripts") => hold(),
                _ => Reply::json(200, json!({})),
            }
        });
        probe(&runtime(), &world.grok);
        let roster: Vec<(String, String)> = world
            .grok
            .roster()
            .into_iter()
            .map(|b| (b.route, b.name))
            .collect();
        assert_eq!(
            roster,
            [
                ("grok".into(), "Grok Bot".into()),
                (format!("grok-{WORK}"), "Helper".into())
            ]
        );
        assert_eq!(
            world.grok.accounts_summary(),
            [
                json!({"id": "default", "label": "Primary Grok account", "ready": true, "botsCount": 1, "canRemove": false}),
                json!({"id": EXTRA, "label": "Work", "ready": true, "botsCount": 1, "canRemove": true}),
                json!({"id": "acct-ffffffffffff", "label": "Work", "ready": false, "botsCount": 0, "canRemove": true}),
            ]
        );
        assert_eq!(lock(&world.grok.state).account_of(WORK), EXTRA);
    }

    #[test]
    fn with_only_an_extra_account_its_first_bot_is_primary() {
        let world = world(&[EXTRA], false, |seen| {
            match (account_of(seen).as_str(), method(seen)) {
                (EXTRA, "ListGrokBotAgents") => agents(&[(WORK, "Work bot")]),
                (_, "WatchGrokBotTranscripts") => hold(),
                _ => Reply::json(200, json!({})),
            }
        });
        probe(&runtime(), &world.grok);
        assert_eq!(
            status(&world.grok),
            ("Connected".into(), USING_ACCOUNT.into(), true)
        );
        assert_eq!(world.grok.roster()[0].route, "grok");
        assert_eq!(world.grok.accounts_summary().len(), 1);
    }

    fn feed_backend(
        watches: Arc<AtomicUsize>,
    ) -> impl Fn(&crate::dot::fake::Seen) -> Reply + Send + Sync {
        move |seen| match method(seen) {
            "ListGrokBotAgents" => Reply::json(
                200,
                json!({"agents": [
                {"kind": "GROK_BOT_AGENT_KIND_AGENT", "agentId": MAIN, "name": "Grok Bot",
                 "avatarShape": "hex", "avatarColor": "violet"}]}),
            ),
            "ListGrokBotAgentStatuses" => Reply::json(
                200,
                json!({"statuses": [
                {"agentId": MAIN, "live": {"isComposingMessage": true}}]}),
            ),
            "ListGrokBotTranscriptEntries" => Reply::json(
                200,
                json!({"generation": "3", "entries": [
                said(1, "hello", "user", "Hello"),
                row(2, "secret", json!({"kind": "tool-output", "text": "PRIVATE"}))]}),
            ),
            "WatchGrokBotTranscripts" => {
                if watches.fetch_add(1, Ordering::SeqCst) == 0 {
                    frames(
                        &[
                            json!({"connected": {"streamId": "s"}}),
                            json!({"rows": {"agentId": MAIN, "entries": [said(1, "hello", "user", "Hello"),
                                                                       said(4, "reply", "assistant", "Hi there")]}}),
                            json!({"agentState": {"live": {"agentId": MAIN, "awaiting": "approval"}}}),
                        ],
                        true,
                    )
                } else {
                    hold()
                }
            }
            _ => Reply::json(404, json!({})),
        }
    }

    #[test]
    fn the_feed_loads_streams_and_saves_the_conversation_privately() {
        let watches = Arc::new(AtomicUsize::new(0));
        let world = world(&[], true, feed_backend(watches.clone()));
        let rt = runtime();
        probe(&rt, &world.grok);
        eventually(&rt, || watches.load(Ordering::SeqCst) >= 2);
        let feed = feed_of(&world.grok, MAIN);
        assert_eq!(feed["profile"], json!({"shape": "hex", "color": "#9159fe"}));
        // The reconnect read the statuses again after the stream's "waiting".
        assert_eq!(feed["activity"], json!("working"));
        let ids: Vec<&str> = feed["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["entryId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["hello", "reply"]);

        let update = rt.block_on(world.grok.updates(-1));
        assert_eq!(update["reset"], json!(true));
        let messages = &update["bots"]["grok"]["messages"];
        assert_eq!(messages[1]["text"], json!("Hi there"));
        assert_eq!(messages[0]["self"], json!(true));
        assert!(update["bots"]["grok"].get("entries").is_none());
        // Caught up: the reply waits, then names only the revision.
        let revision = update["revision"].as_i64().unwrap();
        assert_eq!(
            rt.block_on(world.grok.updates(revision)),
            json!({"revision": revision})
        );

        let cache = world.dir.join("history-cache.json");
        let saved: Value = serde_json::from_slice(&std::fs::read(&cache).unwrap()).unwrap();
        assert_eq!(saved["version"], json!(4));
        assert_eq!(
            saved["transcripts"][MAIN]["cursor"],
            json!({"agentId": MAIN, "generation": "3", "afterUpdatedSeq": "4", "sessionId": ""})
        );
        assert!(!saved.to_string().contains("PRIVATE"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&cache).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        // The second watch resumes after what it has.
        let watch: Vec<_> = world
            .fake
            .seen()
            .into_iter()
            .filter(|s| method(s) == "WatchGrokBotTranscripts")
            .collect();
        let body: Value = serde_json::from_str(&watch[1].body).unwrap_or(Value::Null);
        assert_eq!(
            watch[1].header("content-type"),
            Some("application/connect+json")
        );
        assert!(
            watch[1].body.contains("\"afterUpdatedSeq\":\"4\""),
            "{body}"
        );
    }

    #[test]
    fn a_restart_restores_the_saved_conversation_and_resumes_from_it() {
        let watches = Arc::new(AtomicUsize::new(0));
        let world = world(&[], true, feed_backend(watches.clone()));
        let cursor =
            json!({"agentId": MAIN, "generation": "3", "afterUpdatedSeq": "9", "sessionId": ""});
        let cache = json!({"version": 4, "transcripts": {
            MAIN: {"cursor": cursor, "entries": [{"seq": "9", "entryId": "kept", "kind": "assistant-message",
                                                  "content": "Kept", "attachmentName": "a.txt"}]},
            OTHER: {"cursor": cursor, "entries": []}}});
        std::fs::write(world.dir.join("history-cache.json"), cache.to_string()).unwrap();
        let rt = runtime();
        probe(&rt, &world.grok);
        let update = rt.block_on(world.grok.updates(0));
        assert_eq!(update["bots"]["grok"]["messages"][0]["text"], json!("Kept"));
        eventually(&rt, || watches.load(Ordering::SeqCst) >= 1);
        let seen = world.fake.seen();
        assert!(
            !seen
                .iter()
                .any(|s| method(s) == "ListGrokBotTranscriptEntries"),
            "a saved cursor is not reloaded"
        );
        let watch = seen
            .iter()
            .find(|s| method(s) == "WatchGrokBotTranscripts")
            .unwrap();
        assert!(watch.body.contains("\"afterUpdatedSeq\":\"9\""));
        assert!(!lock(&world.grok.state).transcripts.contains_key(OTHER));
    }

    #[test]
    fn a_cleared_conversation_starts_over_in_its_new_generation() {
        let watches = Arc::new(AtomicUsize::new(0));
        let counter = watches.clone();
        let world = world(&[], true, move |seen| match method(seen) {
            "ListGrokBotAgents" => agents(&[(MAIN, "Grok Bot")]),
            "ListGrokBotTranscriptEntries" => Reply::json(
                200,
                json!({"generation": "1", "entries": [said(1, "a", "user", "Old")]}),
            ),
            "WatchGrokBotTranscripts" => match counter.fetch_add(1, Ordering::SeqCst) {
                0 => frames(
                    &[json!({"cleared": {"agentId": MAIN, "newGeneration": "2"}})],
                    true,
                ),
                _ => hold(),
            },
            _ => Reply::json(200, json!({})),
        });
        let rt = runtime();
        probe(&rt, &world.grok);
        eventually(&rt, || watches.load(Ordering::SeqCst) >= 2);
        let saved = lock(&world.grok.state).transcripts[MAIN].clone();
        assert!(saved.rows.is_empty());
        assert_eq!(saved.cursor["generation"], json!("2"));
        let watch: Vec<_> = world
            .fake
            .seen()
            .into_iter()
            .filter(|s| method(s) == "WatchGrokBotTranscripts")
            .collect();
        assert!(watch[1].body.contains("\"generation\":\"2\""));
    }

    #[test]
    fn a_cursor_too_old_reads_what_was_missed() {
        let watches = Arc::new(AtomicUsize::new(0));
        let counter = watches.clone();
        let reads = Arc::new(AtomicUsize::new(0));
        let read_count = reads.clone();
        let world = world(&[], true, move |seen| match method(seen) {
            "ListGrokBotAgents" => agents(&[(MAIN, "Grok Bot")]),
            "ListGrokBotTranscriptEntries" => {
                if read_count.fetch_add(1, Ordering::SeqCst) == 0 {
                    Reply::json(
                        200,
                        json!({"generation": "1", "entries": [said(1, "a", "user", "One")]}),
                    )
                } else {
                    Reply::json(
                        200,
                        json!({"generation": "1", "entries": [said(1, "a", "user", "One"), said(5, "b", "assistant", "Five")]}),
                    )
                }
            }
            "WatchGrokBotTranscripts" => match counter.fetch_add(1, Ordering::SeqCst) {
                0 => frames(&[json!({"cursorTooOld": {"agentId": MAIN}})], true),
                _ => hold(),
            },
            _ => Reply::json(200, json!({})),
        });
        let rt = runtime();
        probe(&rt, &world.grok);
        eventually(&rt, || watches.load(Ordering::SeqCst) >= 2);
        let saved = lock(&world.grok.state).transcripts[MAIN].clone();
        assert_eq!(saved.rows.len(), 2);
        assert_eq!(saved.cursor["afterUpdatedSeq"], json!("5"));
    }

    #[test]
    fn one_accounts_failing_feed_backs_off_alone() {
        let primary_watches = Arc::new(AtomicUsize::new(0));
        let extra_watches = Arc::new(AtomicUsize::new(0));
        let (p, e) = (primary_watches.clone(), extra_watches.clone());
        let world = world(&[EXTRA], true, move |seen| {
            match (account_of(seen).as_str(), method(seen)) {
                ("default", "ListGrokBotAgents") => agents(&[(MAIN, "Grok Bot")]),
                (EXTRA, "ListGrokBotAgents") => agents(&[(WORK, "Work")]),
                (_, "ListGrokBotTranscriptEntries") => {
                    Reply::json(200, json!({"generation": "1", "entries": []}))
                }
                ("default", "WatchGrokBotTranscripts") => {
                    p.fetch_add(1, Ordering::SeqCst);
                    hold()
                }
                (EXTRA, "WatchGrokBotTranscripts") => {
                    e.fetch_add(1, Ordering::SeqCst);
                    Reply::json(503, json!({}))
                }
                _ => Reply::json(200, json!({})),
            }
        });
        let rt = runtime();
        probe(&rt, &world.grok);
        eventually(&rt, || extra_watches.load(Ordering::SeqCst) >= 4);
        assert_eq!(primary_watches.load(Ordering::SeqCst), 1);
        assert_eq!(feed_of(&world.grok, WORK)["streaming"], json!(false));
        // Restarts back off: 30, 60, 120, 120 ms, so four take at least 330 ms.
        let started = Instant::now();
        let before = extra_watches.load(Ordering::SeqCst);
        eventually(&rt, || extra_watches.load(Ordering::SeqCst) >= before + 2);
        assert!(started.elapsed() >= Duration::from_millis(200));
    }

    #[test]
    fn a_changed_roster_resets_the_feed_and_stops_old_watchers() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let world = world(&[], true, move |seen| match method(seen) {
            "ListGrokBotAgents" if counter.fetch_add(1, Ordering::SeqCst) < 2 => {
                agents(&[(MAIN, "Grok Bot")])
            }
            "ListGrokBotAgents" => agents(&[(MAIN, "Grok Bot"), (OTHER, "Second")]),
            "WatchGrokBotTranscripts" => hold(),
            _ => Reply::json(200, json!({"generation": "1", "entries": []})),
        });
        let rt = runtime();
        probe(&rt, &world.grok);
        let first = lock(&world.grok.state).generation;
        eventually(&rt, || lock(&world.grok.state).feed.contains_key(MAIN));
        std::thread::sleep(Duration::from_millis(50));
        let before = lock(&world.grok.state).revision;
        probe(&rt, &world.grok);
        let state = lock(&world.grok.state);
        assert!(state.generation > first);
        assert!(
            state.reset_revision > before,
            "a reset tells every window to start over"
        );
        assert_eq!(state.watchers.len(), 1);
    }

    #[test]
    fn messages_read_live_rows_else_the_newest_page_with_the_bots_account() {
        let world = world(&[EXTRA], true, |seen| {
            match (account_of(seen).as_str(), method(seen)) {
                ("default", "ListGrokBotAgents") => agents(&[(MAIN, "Grok Bot")]),
                (EXTRA, "ListGrokBotAgents") => agents(&[(WORK, "Work")]),
                (EXTRA, "ListGrokBotTranscriptEntries") => Reply::json(
                    200,
                    json!({"generation": "1", "entries": [said(3, "w", "assistant", "From work")]}),
                ),
                (_, "ListGrokBotTranscriptEntries") => Reply::json(401, json!({})),
                _ => hold(),
            }
        });
        let rt = runtime();
        probe(&rt, &world.grok);
        {
            let mut state = lock(&world.grok.state);
            for watcher in state.watchers.drain(..) {
                watcher.abort();
            }
            state.feed.clear();
        }
        let work = rt
            .block_on(world.grok.messages(&format!("grok-{WORK}")))
            .unwrap();
        assert_eq!(work[0]["text"], json!("From work"));
        let read = world
            .fake
            .seen()
            .into_iter()
            .rfind(|s| method(s) == "ListGrokBotTranscriptEntries" && account_of(s) == EXTRA)
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&read.body).unwrap(),
            json!({"agentId": WORK, "sessionId": "", "limit": 50})
        );
        assert_eq!(
            rt.block_on(world.grok.messages("grok")),
            Err(refused(SIGN_IN))
        );
        {
            let mut state = lock(&world.grok.state);
            let mut bot = Map::new();
            bot.insert("entries".into(), json!([{"seq": "1", "entryId": "x", "kind": "assistant-message", "content": "Live"}]));
            state.feed.insert(MAIN.into(), bot);
        }
        assert_eq!(
            rt.block_on(world.grok.messages("grok")).unwrap()[0]["text"],
            json!("Live")
        );
    }

    #[test]
    fn history_pages_before_a_seq() {
        let world = world(&[], true, |seen| match method(seen) {
            "ListGrokBotAgents" => agents(&[(MAIN, "Grok Bot")]),
            "ListGrokBotTranscriptEntries" if seen.body.contains("\"beforeSeq\":\"100\"") => {
                let rows: Vec<Value> = (1..=50)
                    .map(|seq| said(seq, &format!("e{seq}"), "assistant", "Old"))
                    .collect();
                Reply::json(200, json!({"generation": "1", "entries": rows}))
            }
            "ListGrokBotTranscriptEntries" if seen.body.contains("beforeSeq") => {
                Reply::json(200, json!({"generation": "1", "entries": [{"seq": "-4"}]}))
            }
            "WatchGrokBotTranscripts" => hold(),
            _ => Reply::json(200, json!({"generation": "1", "entries": []})),
        });
        let rt = runtime();
        probe(&rt, &world.grok);
        let page = rt.block_on(world.grok.history("grok", "100")).unwrap();
        assert_eq!(page["messages"].as_array().unwrap().len(), 50);
        assert_eq!(page["more"], json!(true));
        assert_eq!(
            rt.block_on(world.grok.history("grok", "7")),
            Err(refused(UNREAD))
        );
        assert_eq!(
            rt.block_on(world.grok.history("grok", "1e3")),
            Err(refused(BEFORE))
        );
        assert_eq!(
            rt.block_on(world.grok.history("grok-nobody", "7")),
            Err(refused(GONE))
        );
    }

    #[test]
    fn a_send_goes_out_at_once_and_says_when_the_server_queued_it() {
        let world = world(&[EXTRA], true, |seen| {
            match (account_of(seen).as_str(), method(seen)) {
                ("default", "ListGrokBotAgents") => agents(&[(MAIN, "Grok Bot")]),
                (EXTRA, "ListGrokBotAgents") => agents(&[(WORK, "Work")]),
                ("default", "SendGrokBotUserMessage") if seen.body.contains("refuse me") => {
                    Reply::json(
                        200,
                        json!({"dispatched": true, "delivery": "GROK_BOT_DELIVERY_REFUSED"}),
                    )
                }
                ("default", "SendGrokBotUserMessage") => Reply::json(
                    200,
                    json!({"dispatched": true, "delivery": "GROK_BOT_DELIVERY_QUEUED"}),
                ),
                (EXTRA, "SendGrokBotUserMessage") => Reply::json(200, json!({"dispatched": false})),
                (_, "WatchGrokBotTranscripts") => hold(),
                _ => Reply::json(200, json!({"generation": "1", "entries": []})),
            }
        });
        let rt = runtime();
        probe(&rt, &world.grok);
        let receipt = rt.block_on(world.grok.send("grok", "Hello there")).unwrap();
        assert_eq!(receipt["queued"], json!(true));
        let sent = world
            .fake
            .seen()
            .into_iter()
            .find(|s| method(s) == "SendGrokBotUserMessage")
            .unwrap();
        let body: Value = serde_json::from_str(&sent.body).unwrap();
        assert_eq!(body["messageId"], receipt["sentMessageId"]);
        assert_eq!(body["agentId"], json!(MAIN));
        assert_eq!(body["text"], json!("Hello there"));
        assert_eq!(body["sessionId"], json!(""));
        assert_eq!(body["language"], json!("de"));
        assert!(transcript::digits(body["sentAtMs"].as_str().unwrap()));
        assert_eq!(sent.header("x-cursor-timezone"), Some("Europe/Berlin"));
        let id = receipt["sentMessageId"].as_str().unwrap();
        assert_eq!((id.len(), &id[14..15]), (36, "4"));
        assert_eq!(
            rt.block_on(world.grok.send("grok", "refuse me")),
            Err(refused(NOT_SENT))
        );
        assert_eq!(
            rt.block_on(world.grok.send(&format!("grok-{WORK}"), "Hi")),
            Err(refused(NOT_SENT_EXTRA))
        );
        lock(&world.primary.pair).take();
        world.grok.accounts.primary.forget();
        assert_eq!(
            rt.block_on(world.grok.send("grok", "Hi")),
            Err(refused(SIGN_IN))
        );
    }

    #[test]
    fn locale_codes_follow_the_apps_rules() {
        assert_eq!(app_language("en_US").as_deref(), Some("en"));
        assert_eq!(app_language("zh-Hant-TW").as_deref(), Some("zh-TW"));
        assert_eq!(app_language("zh_CN").as_deref(), Some("zh-CN"));
        assert_eq!(app_language("iw_IL").as_deref(), Some("he"));
        assert_eq!(app_language("xx"), None);
    }
}
