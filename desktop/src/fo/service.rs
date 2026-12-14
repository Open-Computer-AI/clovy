//! Fo through your Fo account: every Wajo call Agent Hub's `WajoFo` made, with its caches,
//! accounts and texts. Each Fo chat is one Clovy agent, `fo-<session>`. Sign-ins stay where
//! Agent Hub kept them ([`super::accounts`]); no token reaches the window.
//!
//! The client acts as Fo's own native app (PKCE and the `native-*` sign-in endpoints, a
//! bearer token). If Wajo ever asks for app attestation or app-identity headers, that
//! feature stops; Clovy never imitates one.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use reqwest::Method;
use serde_json::{json, Map, Value};
use tokio::sync::OnceCell;

use super::accounts::{self, callback_code, load_extras, save_extras, Sessions, StoreFor, PRIMARY};
use super::wire::{
    self, apply, chat_id, chat_row, form_encode, history_messages, iso_ms, session_id, stops_first,
    Chat, FoError, Lines, Message, Session, Step,
};
use crate::dot::accounts::random_hex;
use crate::grok::transcript::{py_truthy, strip};

/// How long the recent chats and the whole chat list are kept, in seconds.
const RECENTS_FOR: f64 = 20.0;
const HISTORY_FOR: f64 = 60.0;
/// Fo's apps show this many recent chats before "View all"; recents read on until they
/// have them, since call parts can fill whole pages.
const RECENT_CHATS: usize = 3;
const RECENT_PAGES: usize = 5;
const HISTORY_PAGES: usize = 20;
const MAX_VIEWED: usize = 20;
/// A session this close to its end is renewed first.
const RENEW_WITHIN: f64 = 60.0;
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const PROFILE_TIMEOUT: Duration = Duration::from_secs(10);
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(25);
const SIGN_OUT_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest a run may go quiet.
const RUN_READ: Duration = Duration::from_secs(600);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Where Fo lives: its folder and Wajo's three hosts (a fake in tests).
pub struct Config {
    pub data: PathBuf,
    pub login: String,
    pub agent: String,
    pub user: String,
}

impl Config {
    pub fn live(data: PathBuf) -> Self {
        Self {
            data,
            login: wire::LOGIN.into(),
            agent: wire::AGENT.into(),
            user: wire::USER.into(),
        }
    }
}

/// Unix seconds now.
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64())
    })
}

/// The HTTP client every Fo call uses: no redirects, no overall timeout (each call sets
/// its own; a run reads for as long as Fo writes).
pub fn http_client() -> reqwest::Client {
    crate::grok::wire::http_client()
}

/// A message being answered.
struct Run {
    id: String,
    reply: String,
    since: String,
    /// How many history rows there were when it was sent.
    before: usize,
    sent: Message,
}

#[derive(Default)]
struct State {
    session: Option<Session>,
    /// A renewed session Keychain has not taken yet (ruling D6).
    unsaved: Option<Session>,
    verifier: Option<String>,
    agent: Option<String>,
    name: Option<String>,
    recents: Option<Vec<Chat>>,
    recents_at: f64,
    everything: Option<Vec<Chat>>,
    everything_at: f64,
    viewed: Vec<Chat>,
    fresh: Vec<Chat>,
    /// By chat id.
    runs: HashMap<String, Run>,
    /// By session.
    history: HashMap<String, Vec<Message>>,
}

impl State {
    fn listed(&self) -> impl Iterator<Item = &Chat> {
        self.fresh
            .iter()
            .chain(self.recents.iter().flatten())
            .chain(&self.viewed)
    }

    fn all_known_mut(&mut self) -> impl Iterator<Item = &mut Chat> {
        self.fresh
            .iter_mut()
            .chain(self.recents.iter_mut().flatten())
            .chain(self.viewed.iter_mut())
            .chain(self.everything.iter_mut().flatten())
    }
}

/// One signed-in (or once signed-in) Fo account.
pub struct Account {
    pub id: String,
    store: Arc<dyn Sessions>,
    state: Mutex<State>,
    refreshing: tokio::sync::Mutex<()>,
}

impl Account {
    fn new(id: &str, store: Arc<dyn Sessions>) -> Arc<Self> {
        Arc::new(Self {
            id: id.into(),
            store,
            state: Mutex::new(State::default()),
            refreshing: tokio::sync::Mutex::new(()),
        })
    }

    fn signed_in(&self) -> bool {
        lock(&self.state).session.is_some()
    }

    fn owns(&self, bare: &str) -> bool {
        let id = chat_id(bare);
        let state = lock(&self.state);
        state.history.contains_key(bare)
            || state.runs.contains_key(&id)
            || state
                .listed()
                .chain(state.everything.iter().flatten())
                .any(|chat| chat.id == id)
    }
}

#[derive(Default)]
struct Extras {
    list: Vec<Arc<Account>>,
    /// Saved accounts whose session could not be read: kept in `accounts.json`.
    unreadable: Vec<String>,
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(work).await.ok()
}

/// A reply body of at most `limit` bytes; `Err(true)` when it is longer.
async fn read_limited(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>, bool> {
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                body.extend_from_slice(&chunk);
                if body.len() > limit {
                    return Err(true);
                }
            }
            Ok(None) => return Ok(body),
            Err(_) => return Err(false),
        }
    }
}

fn text_of(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or("")
}

/// Fo, across the main account and any extra ones.
pub struct Fo {
    config: Config,
    http: reqwest::Client,
    clock: Clock,
    stores: StoreFor,
    primary: Arc<Account>,
    extras: Mutex<Extras>,
    loaded: OnceCell<()>,
    on_change: Box<dyn Fn() + Send + Sync>,
}

impl Fo {
    pub fn new(
        config: Config,
        http: reqwest::Client,
        clock: Clock,
        stores: StoreFor,
        on_change: Box<dyn Fn() + Send + Sync>,
    ) -> Arc<Self> {
        let primary = Account::new(PRIMARY, stores(PRIMARY));
        Arc::new(Self {
            config,
            http,
            clock,
            stores,
            primary,
            extras: Mutex::new(Extras::default()),
            loaded: OnceCell::new(),
            on_change,
        })
    }

    fn changed(&self) {
        (self.on_change)();
    }

    fn now(&self) -> f64 {
        (self.clock)()
    }

    /// Reads the saved sessions, once.
    pub async fn ready(&self) {
        self.loaded
            .get_or_init(|| async {
                let primary = self.primary.store.clone();
                let stores = self.stores.clone();
                let dir = self.config.data.clone();
                let found = blocking(move || {
                    let main = primary.load();
                    let mut extras = Vec::new();
                    let mut unreadable = Vec::new();
                    for slot in load_extras(&dir) {
                        let store = stores(&slot);
                        match store.load() {
                            Some(session) => extras.push((slot, store, session)),
                            None => unreadable.push(slot),
                        }
                    }
                    (main, extras, unreadable)
                })
                .await;
                let Some((main, found, unreadable)) = found else {
                    return;
                };
                lock(&self.primary.state).session = main;
                let mut extras = lock(&self.extras);
                for (slot, store, session) in found {
                    let account = Account::new(&slot, store);
                    lock(&account.state).session = Some(session);
                    extras.list.push(account);
                }
                extras.unreadable = unreadable;
            })
            .await;
    }

    fn extras(&self) -> Vec<Arc<Account>> {
        lock(&self.extras).list.clone()
    }

    fn all(&self) -> Vec<Arc<Account>> {
        let mut all = vec![self.primary.clone()];
        all.extend(self.extras());
        all
    }

    /// `_owner`: the account whose memory knows the chat, else the first signed-in one,
    /// else the main account (which then asks to sign in).
    fn owner(&self, bare: &str) -> Arc<Account> {
        let all = self.all();
        if let Some(found) = all.iter().find(|account| account.owns(bare)) {
            return found.clone();
        }
        all.iter()
            .find(|account| account.signed_in())
            .unwrap_or(&self.primary)
            .clone()
    }

    // The route.

    pub fn route(&self) -> &'static str {
        accounts::route(&self.config.data)
    }

    pub fn choose(&self, route: Option<&Value>) -> Result<(), FoError> {
        let route = route
            .and_then(Value::as_str)
            .filter(|route| matches!(*route, "imessage" | "account"))
            .ok_or_else(|| FoError::new(400, wire::BAD_ROUTE))?;
        accounts::save_route(&self.config.data, route)
            .map_err(|_| FoError::new(502, wire::CONNECTOR))?;
        self.changed();
        Ok(())
    }

    // Sign-in.

    pub async fn begin_login(&self) -> String {
        self.ready().await;
        let (verifier, url) = accounts::begin_login();
        lock(&self.primary.state).verifier = Some(verifier);
        url
    }

    /// Redeems Fo's callback and keeps the session: in the main slot for the main user (or
    /// when nobody is signed in there and no extra is that user), in the extra that is that
    /// user, else in a new extra. Then Fo goes through the account.
    pub async fn finish_login(&self, callback: Option<&Value>) -> Result<(), FoError> {
        self.ready().await;
        let code = callback_code(callback)?;
        let verifier = lock(&self.primary.state).verifier.take();
        let verifier = verifier.ok_or_else(|| FoError::conflict(wire::START_AGAIN))?;
        let session = self
            .exchange(
                "/auth/native-redeem",
                json!({"code": code, "codeVerifier": verifier}),
            )
            .await?;
        let user = session.user_id.clone();
        let main_user = lock(&self.primary.state)
            .session
            .as_ref()
            .map(|s| s.user_id.clone());
        let matching = self.extras().into_iter().find(|account| {
            lock(&account.state)
                .session
                .as_ref()
                .is_some_and(|s| s.user_id == user)
        });
        if main_user.as_deref() == Some(user.as_str())
            || (main_user.is_none() && matching.is_none())
        {
            self.keep(&self.primary, session).await?;
        } else if let Some(extra) = matching {
            self.keep(&extra, session).await?;
        } else {
            let slot = format!("acct-{}", random_hex(6));
            let account = Account::new(&slot, (self.stores)(&slot));
            self.keep(&account, session).await?;
            lock(&self.extras).list.push(account);
            self.save_extras()?;
        }
        self.choose(Some(&json!("account")))
    }

    /// `_apply_session`: saved first; a refused save fails the sign-in.
    async fn keep(&self, account: &Arc<Account>, session: Session) -> Result<(), FoError> {
        let store = account.store.clone();
        let saving = session.clone();
        blocking(move || store.save(&saving))
            .await
            .unwrap_or_else(|| Err(FoError::conflict(wire::KEYCHAIN_SAVE)))?;
        let mut state = lock(&account.state);
        state.session = Some(session);
        state.unsaved = None;
        state.name = None;
        state.recents = None;
        state.everything = None;
        state.fresh.clear();
        Ok(())
    }

    fn save_extras(&self) -> Result<(), FoError> {
        let slots: Vec<String> = {
            let extras = lock(&self.extras);
            let mut slots: Vec<String> = extras.list.iter().map(|a| a.id.clone()).collect();
            for slot in &extras.unreadable {
                if !slots.contains(slot) {
                    slots.push(slot.clone());
                }
            }
            slots
        };
        save_extras(&self.config.data, &slots).map_err(|_| FoError::new(502, wire::CONNECTOR))
    }

    /// `exchange`: one sign-in call to Wajo's login host, its reply checked as a session.
    async fn exchange(&self, path: &str, body: Value) -> Result<Session, FoError> {
        let unreachable = || FoError::new(502, wire::UNREACHABLE);
        let sent = self
            .http
            .post(format!("{}{path}", self.config.login))
            .timeout(EXCHANGE_TIMEOUT)
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|_| unreachable())?;
        let code = sent.status().as_u16();
        if code >= 400 {
            return Err(FoError::new(
                code,
                format!("Fo could not finish sign-in (HTTP {code})."),
            ));
        }
        if code >= 300 {
            return Err(unreachable());
        }
        let raw = read_limited(sent, wire::MAX_RESPONSE)
            .await
            .map_err(|large| {
                if large {
                    FoError::new(502, wire::LARGE_EXCHANGE)
                } else {
                    unreachable()
                }
            })?;
        let value: Value = serde_json::from_slice(&raw).map_err(|_| unreachable())?;
        Session::validated(&value, self.now())
            .ok_or_else(|| FoError::new(502, wire::UNUSABLE_SESSION))
    }

    /// The account's token while it has a minute left.
    fn current(account: &Account, now: f64) -> Result<Option<String>, FoError> {
        let state = lock(&account.state);
        let session = state
            .session
            .as_ref()
            .ok_or_else(|| FoError::conflict(wire::SIGN_IN_FIRST))?;
        let left = session.expires().unwrap_or(0.0) - now;
        Ok((left >= RENEW_WITHIN).then(|| session.wajo_token.clone()))
    }

    /// `token`: the account's token, renewed first when it is about to run out (one renewal
    /// at a time per account). A renewed session is kept in memory before it is saved, so a
    /// rotated refresh token survives a Keychain that refuses it; the save is tried again on
    /// each later use until it sticks (ruling D6).
    async fn token(&self, account: &Arc<Account>) -> Result<String, FoError> {
        self.save_pending(account).await;
        if let Some(token) = Self::current(account, self.now())? {
            return Ok(token);
        }
        let _one = account.refreshing.lock().await;
        if let Some(token) = Self::current(account, self.now())? {
            return Ok(token);
        }
        let refresh = lock(&account.state)
            .session
            .as_ref()
            .map(|s| s.refresh_token.clone())
            .ok_or_else(|| FoError::conflict(wire::SIGN_IN_FIRST))?;
        match self
            .exchange("/auth/native-refresh", json!({ "refreshToken": refresh }))
            .await
        {
            Err(refused) if matches!(refused.status, 400 | 401) => {
                self.forget(account).await;
                Err(FoError::conflict(wire::EXPIRED))
            }
            Err(_) => Err(FoError::new(502, wire::NO_REFRESH)),
            Ok(fresh) => {
                {
                    let mut state = lock(&account.state);
                    state.session = Some(fresh.clone());
                    state.unsaved = Some(fresh.clone());
                }
                self.save_pending(account).await;
                Ok(fresh.wajo_token)
            }
        }
    }

    /// Saves a renewed session Keychain refused earlier; keeps it in memory if it refuses
    /// again.
    async fn save_pending(&self, account: &Arc<Account>) {
        let pending = {
            let mut state = lock(&account.state);
            match (&state.unsaved, &state.session) {
                (Some(pending), Some(session)) if pending == session => pending.clone(),
                _ => {
                    state.unsaved = None;
                    return;
                }
            }
        };
        let store = account.store.clone();
        let saving = pending.clone();
        if let Some(Ok(())) = blocking(move || store.save(&saving)).await {
            let mut state = lock(&account.state);
            if state.unsaved.as_ref() == Some(&pending) {
                state.unsaved = None;
            }
        }
    }

    /// `forget`: this account signs out here, its memory cleared.
    async fn forget(&self, account: &Arc<Account>) {
        let store = account.store.clone();
        blocking(move || store.clear()).await;
        {
            let mut state = lock(&account.state);
            state.session = None;
            state.unsaved = None;
            state.name = None;
            state.recents = None;
            state.everything = None;
            state.fresh.clear();
            state.viewed.clear();
            state.history.clear();
        }
        self.changed();
    }

    /// `sign_out`: tells Wajo (best effort), then forgets.
    async fn sign_out(&self, account: &Arc<Account>) {
        let refresh = lock(&account.state)
            .session
            .as_ref()
            .map(|s| s.refresh_token.clone());
        if let Some(refresh) = refresh {
            let _ = self
                .http
                .post(format!("{}/auth/native-signout", self.config.login))
                .timeout(SIGN_OUT_TIMEOUT)
                .header("content-type", "application/json")
                .body(json!({ "refreshToken": refresh }).to_string())
                .send()
                .await;
        }
        self.forget(account).await;
    }

    /// The main account signs out. An extra account is not moved up.
    pub async fn sign_out_main(&self) {
        self.ready().await;
        self.sign_out(&self.primary.clone()).await;
    }

    pub async fn remove_account(&self, id: &str) -> Result<Value, FoError> {
        self.ready().await;
        if id == PRIMARY {
            self.sign_out(&self.primary.clone()).await;
            return Ok(json!({"removed": true, "id": PRIMARY}));
        }
        let account = {
            let mut extras = lock(&self.extras);
            let at = extras
                .list
                .iter()
                .position(|account| account.id == id)
                .ok_or_else(|| FoError::new(404, wire::NOT_LINKED))?;
            extras.list.remove(at)
        };
        self.save_extras()?;
        self.sign_out(&account).await;
        self.changed();
        Ok(json!({"removed": true, "id": id}))
    }

    // Wajo calls.

    async fn call(
        &self,
        account: &Arc<Account>,
        method: Method,
        base: &str,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<Value, FoError> {
        let token = self.token(account).await?;
        let unreachable = || FoError::new(502, wire::UNREACHABLE);
        let mut request = self
            .http
            .request(method, format!("{base}{path}"))
            .timeout(timeout)
            .header("accept", "application/json")
            .header("authorization", format!("Bearer {token}"));
        if let Some(body) = body {
            request = request
                .header("content-type", "application/json")
                .body(body.to_string());
        }
        let sent = request.send().await.map_err(|_| unreachable())?;
        let code = sent.status().as_u16();
        if code == 401 {
            self.forget(account).await;
            return Err(FoError::conflict(wire::EXPIRED));
        }
        if code == 403 {
            return Err(FoError::new(403, wire::DECLINED));
        }
        if code >= 400 {
            return Err(FoError::new(
                502,
                format!("Fo could not complete that (HTTP {code})."),
            ));
        }
        if code >= 300 {
            return Err(unreachable());
        }
        let raw = read_limited(sent, wire::MAX_RESPONSE)
            .await
            .map_err(|large| {
                if large {
                    FoError::new(502, wire::LARGE_REPLY)
                } else {
                    unreachable()
                }
            })?;
        if raw.is_empty() {
            return Ok(json!({}));
        }
        serde_json::from_slice(&raw).map_err(|_| FoError::new(502, wire::UNREADABLE))
    }

    async fn get(&self, account: &Arc<Account>, path: &str) -> Result<Value, FoError> {
        let agent = self.config.agent.clone();
        self.call(account, Method::GET, &agent, path, None, CALL_TIMEOUT)
            .await
    }

    async fn post(
        &self,
        account: &Arc<Account>,
        path: &str,
        body: Value,
    ) -> Result<Value, FoError> {
        let agent = self.config.agent.clone();
        self.call(
            account,
            Method::POST,
            &agent,
            path,
            Some(&body),
            CALL_TIMEOUT,
        )
        .await
    }

    /// `chats`: pinned chats first, then recent ones, then new chats Fo has not listed yet
    /// and chats opened from the history page.
    async fn chats(&self, account: &Arc<Account>, force: bool) -> Result<Vec<Chat>, FoError> {
        let now = self.now();
        let stale = {
            let state = lock(&account.state);
            force || state.recents.is_none() || now - state.recents_at >= RECENTS_FOR
        };
        if stale {
            // Only recents say which chats are pinned. Fo's full list is newest first and,
            // unlike recents, keeps call parts from crowding out chats.
            let pinned = self
                .get(account, "/v1/sessions:recent?page_size=30&self_only=true")
                .await?;
            let mut rows: Vec<Chat> = pinned
                .get("pinnedSessions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|row| chat_row(row, true))
                .collect();
            let mut seen: HashSet<String> = rows.iter().map(|chat| chat.id.clone()).collect();
            let mut token = String::new();
            for _ in 0..RECENT_PAGES {
                let mut path = "/v1/sessions?page_size=50".to_string();
                if !token.is_empty() {
                    path.push_str(&format!("&page_token={}", form_encode(&token)));
                }
                let page = self.get(account, &path).await?;
                for row in page
                    .get("sessions")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(chat) = chat_row(row, false) {
                        if seen.insert(chat.id.clone()) {
                            rows.push(chat);
                        }
                    }
                }
                token = text_of(page.get("nextPageToken")).to_string();
                if token.is_empty() || rows.iter().filter(|c| !c.pinned).count() >= RECENT_CHATS {
                    break;
                }
            }
            let mut state = lock(&account.state);
            state.recents = Some(rows);
            state.recents_at = self.now();
            state.fresh.retain(|chat| !seen.contains(&chat.id));
            state.viewed.retain(|chat| !seen.contains(&chat.id));
        }
        let state = lock(&account.state);
        Ok(state.listed().cloned().collect())
    }

    /// `_own_all_chats`: every top-level chat of one account, newest first.
    async fn own_all_chats(
        &self,
        account: &Arc<Account>,
        force: bool,
    ) -> Result<Vec<Chat>, FoError> {
        let now = self.now();
        let stale = {
            let state = lock(&account.state);
            force || state.everything.is_none() || now - state.everything_at >= HISTORY_FOR
        };
        if stale {
            let (mut seen, mut rows, mut token) = (HashSet::new(), Vec::new(), String::new());
            for _ in 0..HISTORY_PAGES {
                // Fo answers at most about 200 sessions a page.
                let mut path = "/v1/sessions?page_size=200".to_string();
                if !token.is_empty() {
                    path.push_str(&format!("&page_token={}", form_encode(&token)));
                }
                let page = self.get(account, &path).await?;
                for row in page
                    .get("sessions")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(chat) = chat_row(row, false) {
                        if seen.insert(chat.id.clone()) {
                            rows.push(chat);
                        }
                    }
                }
                token = text_of(page.get("nextPageToken")).to_string();
                if token.is_empty() {
                    break;
                }
            }
            // Fo's list does not say which chats are pinned; recents do.
            let pinned: HashSet<String> = self
                .chats(account, force)
                .await?
                .into_iter()
                .filter(|chat| chat.pinned)
                .map(|chat| chat.id)
                .collect();
            for chat in &mut rows {
                chat.pinned = chat.pinned || pinned.contains(&chat.id);
            }
            rows.sort_by(|a, b| b.at.cmp(&a.at));
            let mut state = lock(&account.state);
            state.everything = Some(rows);
            state.everything_at = self.now();
        }
        let state = lock(&account.state);
        let everything = state.everything.clone().unwrap_or_default();
        let listed: HashSet<&str> = everything.iter().map(|chat| chat.id.as_str()).collect();
        let mut out: Vec<Chat> = state
            .fresh
            .iter()
            .filter(|chat| !listed.contains(chat.id.as_str()))
            .cloned()
            .collect();
        out.extend(everything.iter().cloned());
        Ok(out)
    }

    /// `/api/fo/history`: every chat across the signed-in accounts, newest first. With extra
    /// accounts each row names its account and a failing account is left out.
    pub async fn all_chats(&self, force: bool) -> Result<Vec<Value>, FoError> {
        self.ready().await;
        if self.extras().is_empty() {
            let rows = self.own_all_chats(&self.primary.clone(), force).await?;
            return Ok(rows.iter().map(Chat::to_json).collect());
        }
        let mut merged: Vec<(String, Value)> = Vec::new();
        let mut seen = HashSet::new();
        for account in self.all() {
            if !account.signed_in() {
                continue;
            }
            let label = self.profile(&account).await;
            let Ok(rows) = self.own_all_chats(&account, force).await else {
                continue;
            };
            for chat in rows {
                if seen.insert(chat.id.clone()) {
                    merged.push((chat.at.clone(), chat.tagged(&account.id, &label)));
                }
            }
        }
        merged.sort_by(|a, b| b.0.cmp(&a.0));
        Ok(merged.into_iter().map(|(_, row)| row).collect())
    }

    pub async fn pin(&self, bare: &str, pinned: bool) -> Result<(), FoError> {
        self.ready().await;
        let account = self.owner(bare);
        let action = if pinned { "pin" } else { "unpin" };
        self.post(
            &account,
            &format!("/v1/sessions/{bare}:{action}"),
            json!({}),
        )
        .await?;
        let id = chat_id(bare);
        {
            let mut state = lock(&account.state);
            for chat in state.all_known_mut() {
                if chat.id == id {
                    chat.pinned = pinned;
                }
            }
            // Recents move pinned chats to the top; read them again on the next check.
            state.recents_at = 0.0;
        }
        self.changed();
        Ok(())
    }

    /// The account's name, as Fo's profile gives it; empty when Fo does not say.
    async fn profile(&self, account: &Arc<Account>) -> String {
        if let Some(name) = lock(&account.state).name.clone() {
            return name;
        }
        let user = self.config.user.clone();
        let found = self
            .call(
                account,
                Method::GET,
                &user,
                "/v1/users/me/profile",
                None,
                PROFILE_TIMEOUT,
            )
            .await;
        let Ok(found) = found else {
            return String::new();
        };
        let profile = found
            .get("profile")
            .filter(|profile| py_truthy(Some(profile)))
            .unwrap_or(&found);
        let part = |key: &str| {
            profile
                .get(key)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
        };
        let full: Vec<&str> = [part("firstName"), part("lastName")]
            .into_iter()
            .flatten()
            .collect();
        let full = full.join(" ");
        let name = strip(part("displayName").unwrap_or(&full)).to_string();
        lock(&account.state).name = Some(name.clone());
        name
    }

    /// `state`: what `/api/status` says about Fo, and a status for each chat.
    pub async fn state(&self) -> (Value, Map<String, Value>) {
        self.ready().await;
        let mut any = false;
        let mut chats = Vec::new();
        let mut seen = HashSet::new();
        let mut statuses = Map::new();
        let mut rows = Vec::new();
        let mut main_name = String::new();
        let mut first_error: Option<String> = None;
        for (index, account) in self.all().iter().enumerate() {
            if !account.signed_in() {
                continue;
            }
            any = true;
            let (listed, name, error) = match self.chats(account, false).await {
                Ok(listed) => (listed, self.profile(account).await, None),
                Err(error) => (Vec::new(), String::new(), Some(error.text)),
            };
            if first_error.is_none() {
                first_error.clone_from(&error);
            }
            if !account.signed_in() {
                continue;
            }
            if main_name.is_empty() && !name.is_empty() {
                main_name.clone_from(&name);
            }
            let mut row = json!({
                "id": account.id,
                "account": if name.is_empty() { format!("Account {}", index + 1) } else { name.clone() },
                "signedIn": true,
                "chatCount": listed.len(),
                "canRemove": true,
            });
            if let Some(error) = error {
                row["error"] = json!(error);
            }
            rows.push(row);
            let running: HashSet<String> = lock(&account.state).runs.keys().cloned().collect();
            let detail = format!(
                "Using {}.",
                if name.is_empty() {
                    "your Fo account"
                } else {
                    &name
                }
            );
            for chat in listed {
                if !seen.insert(chat.id.clone()) {
                    continue;
                }
                chats.push(chat.tagged(&account.id, &name));
                statuses.insert(
                    chat.id.clone(),
                    json!({"label": "Connected", "detail": detail, "ready": true,
                           "responding": running.contains(&chat.id)}),
                );
            }
        }
        let mut state = json!({
            "route": self.route(),
            "signedIn": any && !rows.is_empty(),
            "account": main_name,
            "accounts": rows,
            "chats": chats,
        });
        if let Some(error) = first_error {
            state["error"] = json!(error);
        }
        (state, statuses)
    }

    /// How many Fo chats are ready, from memory only (for a bug report).
    pub fn ready_count(&self) -> usize {
        let mut seen = HashSet::new();
        for account in self.all() {
            let state = lock(&account.state);
            if state.session.is_some() {
                seen.extend(state.listed().map(|chat| chat.id.clone()));
            }
        }
        seen.len()
    }

    /// `new_chat`: a chat id from Fo, shown as "New chat" until Fo lists it.
    pub async fn new_chat(&self, account_id: Option<&str>) -> Result<Value, FoError> {
        self.ready().await;
        let target = match account_id {
            Some(id) if id != PRIMARY => self
                .extras()
                .into_iter()
                .find(|account| account.id == id)
                .ok_or_else(|| FoError::new(404, wire::NOT_LINKED))?,
            _ if !self.primary.signed_in() => self
                .extras()
                .into_iter()
                .next()
                .unwrap_or_else(|| self.primary.clone()),
            _ => self.primary.clone(),
        };
        let known = lock(&target.state).agent.clone();
        let agent = match known {
            Some(agent) => agent,
            None => {
                let found = self.get(&target, "/v1/agentHandles/fo").await?;
                let agent = text_of(found.get("id")).to_string();
                if !session_id(&agent) {
                    return Err(FoError::new(502, wire::NO_AGENT));
                }
                lock(&target.state).agent = Some(agent.clone());
                agent
            }
        };
        let made = self
            .post(
                &target,
                &format!("/v1/agents/{agent}/sessions:generateId"),
                json!({ "agentId": agent }),
            )
            .await?;
        let session = text_of(made.get("sessionId")).to_string();
        if !session_id(&session) {
            return Err(FoError::new(502, wire::NO_NEW_CHAT));
        }
        let chat = Chat {
            id: chat_id(&session),
            name: "New chat".into(),
            pinned: false,
            kind: "chat",
            at: iso_ms((self.now() * 1000.0) as i64),
            account_id: Some(target.id.clone()),
        };
        {
            let mut state = lock(&target.state);
            state.fresh.insert(0, chat.clone());
            // A chat made here has nothing on Fo's side until its first message.
            state.history.insert(session, Vec::new());
        }
        self.changed();
        Ok(chat.to_json())
    }

    // One chat.

    /// `history`: the chat's messages, read from Fo on every call except while Fo is
    /// replying (then the reply so far is added) or for a chat made here.
    pub async fn history(&self, bare: &str) -> Result<Vec<Value>, FoError> {
        self.ready().await;
        let account = self.owner(bare);
        let id = chat_id(bare);
        let fetch = {
            let mut state = lock(&account.state);
            if !state.listed().any(|chat| chat.id == id) {
                // Opened from the chat history page: keep it in status until recents list it.
                let found = state
                    .everything
                    .iter()
                    .flatten()
                    .find(|chat| chat.id == id)
                    .cloned();
                if let Some(found) = found {
                    state.viewed.push(found);
                    let extra = state.viewed.len().saturating_sub(MAX_VIEWED);
                    state.viewed.drain(..extra);
                }
            }
            let running = state.runs.contains_key(&id);
            let new = state.fresh.iter().any(|chat| chat.id == id);
            !state.history.contains_key(bare) || (!running && !new)
        };
        if fetch {
            let events = self
                .get(&account, &format!("/v1/sessions/{bare}/events"))
                .await?;
            let rows = history_messages(events.get("events"));
            lock(&account.state).history.insert(bare.into(), rows);
        }
        let state = lock(&account.state);
        let cached = state.history.get(bare).cloned().unwrap_or_default();
        let mut rows: Vec<Value> = cached.iter().map(Message::to_json).collect();
        if let Some(run) = state.runs.get(&id) {
            let since = cached.get(run.before..).unwrap_or(&[]);
            let sent = strip(&run.sent.text);
            if !since.iter().any(|row| row.mine && strip(&row.text) == sent) {
                rows.push(run.sent.to_json());
            }
            if !strip(&run.reply).is_empty() {
                let live = Message {
                    text: run.reply.clone(),
                    id: json!(run.id),
                    mine: false,
                    timestamp: json!(run.since),
                };
                rows.push(live.to_json());
            }
        }
        Ok(rows)
    }

    /// `send`: one run per chat. Once Fo takes the message the reply is read in the
    /// background, and the chat's history is read again when it ends.
    pub async fn send(self: &Arc<Self>, bare: &str, text: &str) -> Result<(), FoError> {
        self.ready().await;
        let account = self.owner(bare);
        let id = chat_id(bare);
        let now = iso_ms((self.now() * 1000.0) as i64);
        let run_id = format!("fo-live-{}", random_hex(6));
        {
            let mut state = lock(&account.state);
            if state.runs.contains_key(&id) {
                return Err(FoError::conflict(wire::BUSY));
            }
            let before = state.history.get(bare).map_or(0, Vec::len);
            let sent = Message {
                text: text.into(),
                id: json!(format!("fo-sent-{}", random_hex(6))),
                mine: true,
                timestamp: json!(now),
            };
            let run = Run {
                id: run_id.clone(),
                reply: String::new(),
                since: now.clone(),
                before,
                sent,
            };
            state.runs.insert(id.clone(), run);
        }
        let drop_run = || {
            let mut state = lock(&account.state);
            if state.runs.get(&id).is_some_and(|run| run.id == run_id) {
                state.runs.remove(&id);
            }
        };
        let token = match self.token(&account).await {
            Ok(token) => token,
            Err(error) => {
                drop_run();
                return Err(error);
            }
        };
        let request = self
            .http
            .post(format!("{}/v1/sessions/{bare}:run", self.config.agent))
            .header("accept", "application/x-ndjson, application/json")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {token}"))
            .body(json!({ "chatMessage": text }).to_string())
            .send();
        let response = match tokio::time::timeout(RUN_READ, request).await {
            Ok(Ok(response)) => response,
            _ => {
                drop_run();
                return Err(FoError::new(502, wire::SEND_UNREACHABLE));
            }
        };
        let code = response.status().as_u16();
        if !(200..300).contains(&code) {
            drop_run();
            return Err(match code {
                401 => {
                    self.forget(&account).await;
                    FoError::conflict(wire::EXPIRED)
                }
                403 => FoError::new(403, wire::CHAT_DECLINED),
                429 => FoError::new(429, wire::TOO_MANY),
                _ => FoError::new(502, wire::NOT_ACCEPTED),
            });
        }
        self.changed();
        tokio::spawn(
            self.clone()
                .follow(account, bare.to_string(), response, run_id),
        );
        Ok(())
    }

    /// `follow`: reads Fo's reply as it streams, then reloads the chat's real history.
    async fn follow(
        self: Arc<Self>,
        account: Arc<Account>,
        bare: String,
        mut response: reqwest::Response,
        run_id: String,
    ) {
        let id = chat_id(&bare);
        let mut lines = Lines::default();
        'read: loop {
            let (batch, last) = match tokio::time::timeout(RUN_READ, response.chunk()).await {
                Ok(Ok(Some(chunk))) => match lines.push(&chunk) {
                    Some(batch) => (batch, false),
                    None => break,
                },
                Ok(Ok(None)) => (lines.finish().into_iter().collect(), true),
                _ => break,
            };
            for line in batch {
                let Some(frame) = wire::frame_of(&line) else {
                    continue;
                };
                if stops_first(&frame) {
                    break 'read;
                }
                let step = {
                    let mut state = lock(&account.state);
                    match state.runs.get_mut(&id) {
                        Some(run) if run.id == run_id => apply(&frame, &mut run.reply),
                        _ => break 'read,
                    }
                };
                if step == Step::Stop {
                    break 'read;
                }
            }
            if last {
                break;
            }
        }
        drop(response);
        let fresh = self
            .get(&account, &format!("/v1/sessions/{bare}/events"))
            .await
            .ok()
            .map(|events| history_messages(events.get("events")));
        {
            let mut state = lock(&account.state);
            match fresh {
                Some(rows) => {
                    state.history.insert(bare.clone(), rows);
                }
                None => {
                    state.history.remove(&bare);
                }
            }
            if state.runs.get(&id).is_some_and(|run| run.id == run_id) {
                state.runs.remove(&id);
            }
            state.recents_at = 0.0;
        }
        self.changed();
    }

    /// `/api/fo/inspector`.
    pub async fn inspector(&self) -> Value {
        let (state, _) = self.state().await;
        let chats = state["chats"].as_array().cloned().unwrap_or_default();
        let pinned: Vec<Value> = chats
            .iter()
            .filter(|chat| py_truthy(chat.get("pinned")))
            .cloned()
            .collect();
        json!({"route": state["route"], "accounts": state["accounts"],
               "pinnedChats": pinned, "totalChats": chats.len()})
    }
}

#[cfg(test)]
pub mod testing {
    //! A Fo service over fakes: sessions in memory, Wajo on a local port, files in a temp
    //! folder, and a clock that stands still until a test moves it.
    use super::*;
    use crate::fo::accounts::fake::Memory;
    use crate::fo::fake::{Answer, Wajo};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    pub const NOW: u64 = 1_800_000_000;

    pub fn session(n: u32) -> Session {
        Session {
            wajo_token: format!("access-{n}"),
            refresh_token: format!("refresh-{n}"),
            user_id: format!("user-{n}"),
            expires_at: "2099-01-01T00:00:00Z".into(),
        }
    }

    pub struct World {
        pub fo: Arc<Fo>,
        pub wajo: Wajo,
        pub dir: PathBuf,
        pub primary: Arc<Memory>,
        pub stores: Arc<Mutex<HashMap<String, Arc<Memory>>>>,
        pub clock: Arc<AtomicU64>,
        pub changes: Arc<AtomicUsize>,
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl World {
        pub fn store(&self, slot: &str) -> Arc<Memory> {
            lock(&self.stores).get(slot).cloned().unwrap()
        }
    }

    pub fn world(
        primary: Option<Session>,
        handler: impl Fn(&crate::dot::fake::Seen) -> Answer + Send + Sync + 'static,
    ) -> World {
        world_with(primary, &[], handler)
    }

    /// `extras` are listed in `accounts.json`, each with what its store holds.
    pub fn world_with(
        primary: Option<Session>,
        extras: &[(&str, Option<Session>)],
        handler: impl Fn(&crate::dot::fake::Seen) -> Answer + Send + Sync + 'static,
    ) -> World {
        let dir = std::env::temp_dir().join(format!("fo-core-{}", random_hex(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let rows: Vec<Value> = extras.iter().map(|(id, _)| json!({ "id": id })).collect();
        std::fs::write(dir.join("accounts.json"), Value::Array(rows).to_string()).unwrap();
        let wajo = Wajo::new(handler);
        let primary = Memory::holding(primary);
        let stores: Arc<Mutex<HashMap<String, Arc<Memory>>>> = Arc::default();
        lock(&stores).insert(PRIMARY.into(), primary.clone());
        for (id, held) in extras {
            lock(&stores).insert((*id).into(), Memory::holding(held.clone()));
        }
        let made = stores.clone();
        let factory: StoreFor = Arc::new(move |slot: &str| -> Arc<dyn Sessions> {
            lock(&made)
                .entry(slot.into())
                .or_insert_with(|| Memory::holding(None))
                .clone()
        });
        let clock = Arc::new(AtomicU64::new(NOW));
        let ticks = clock.clone();
        let changes = Arc::new(AtomicUsize::new(0));
        let counted = changes.clone();
        let config = Config {
            data: dir.clone(),
            login: wajo.origin.clone(),
            agent: wajo.origin.clone(),
            user: wajo.origin.clone(),
        };
        let fo = Fo::new(
            config,
            crate::grok::wire::test_client(),
            Arc::new(move || ticks.load(Ordering::SeqCst) as f64),
            factory,
            Box::new(move || {
                counted.fetch_add(1, Ordering::SeqCst);
            }),
        );
        World {
            fo,
            wajo,
            dir,
            primary,
            stores,
            clock,
            changes,
        }
    }

    pub fn runtime() -> tokio::runtime::Runtime {
        crate::dot::service::testing::runtime()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use crate::dot::fake::Seen;
    use crate::fo::fake::{query, Answer};
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;

    fn ok(value: Value) -> Answer {
        Answer::Json(200, value)
    }

    fn path_of(seen: &Seen) -> String {
        seen.path().to_string()
    }

    fn listings(world: &World, size: &str) -> Vec<Seen> {
        world
            .wajo
            .seen()
            .into_iter()
            .filter(|s| s.path() == "/v1/sessions" && query(s, "page_size") == size)
            .collect()
    }

    fn ids(chats: &[Chat]) -> Vec<String> {
        chats.iter().map(|chat| chat.id.clone()).collect()
    }

    // Sign-in.

    #[test]
    fn a_callback_is_redeemed_with_the_verifier_behind_its_challenge() {
        use base64::Engine;
        use sha2::Digest;
        let world = world(None, |seen| match path_of(seen).as_str() {
            "/auth/native-redeem" => ok(serde_json::from_str(&session(1).to_json_text()).unwrap()),
            _ => Answer::Json(404, json!({})),
        });
        let rt = runtime();
        let url = rt.block_on(world.fo.begin_login());
        assert!(url.starts_with("https://login.wajo.ai/?return_to=wajo%3A%2F%2Fauth&"));
        rt.block_on(
            world
                .fo
                .finish_login(Some(&json!("wajo://auth?code=abc123"))),
        )
        .unwrap();
        let redeem = &world.wajo.seen()[0];
        let body: Value = serde_json::from_str(&redeem.body).unwrap();
        let verifier = body["codeVerifier"].as_str().unwrap();
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(sha2::Sha256::digest(verifier.as_bytes()));
        assert!(url.contains(&format!("code_challenge={challenge}&")));
        assert_eq!(body["code"], json!("abc123"));
        assert_eq!(redeem.header("content-type"), Some("application/json"));
        assert_eq!(world.primary.get(), Some(session(1)));
        assert_eq!(world.fo.route(), "account");
        assert!(world.fo.primary.signed_in());
        // The verifier is used once.
        let again = rt.block_on(
            world
                .fo
                .finish_login(Some(&json!("wajo://auth?code=abc123"))),
        );
        assert_eq!(again.unwrap_err(), FoError::conflict(wire::START_AGAIN));
    }

    #[test]
    fn a_bad_callback_makes_no_call_and_a_failed_redeem_keeps_its_status() {
        let world = world(None, |seen| match path_of(seen).as_str() {
            "/auth/native-redeem" => Answer::Json(401, json!({})),
            _ => Answer::Json(404, json!({})),
        });
        let rt = runtime();
        let refused = rt.block_on(world.fo.finish_login(Some(&json!("wajo://auth?code=abc"))));
        assert_eq!(refused.unwrap_err(), FoError::conflict(wire::START_AGAIN));
        rt.block_on(world.fo.begin_login());
        let bad = rt.block_on(world.fo.finish_login(Some(&json!("wajo://evil?code=1"))));
        assert_eq!(bad.unwrap_err().status, 400);
        assert!(world.wajo.seen().is_empty());
        let failed = rt
            .block_on(world.fo.finish_login(Some(&json!("wajo://auth?code=abc"))))
            .unwrap_err();
        assert_eq!(
            failed,
            FoError::new(401, "Fo could not finish sign-in (HTTP 401).")
        );
        assert_eq!(world.fo.route(), "imessage");
    }

    #[test]
    fn an_unusable_session_is_refused() {
        let world = world(None, |_| {
            ok(json!({"wajo_token": "a", "refresh_token": "r",
                                              "user_id": "u", "session_expires_at": "2020-01-01T00:00:00Z"}))
        });
        let rt = runtime();
        rt.block_on(world.fo.begin_login());
        let refused = rt
            .block_on(world.fo.finish_login(Some(&json!("wajo://auth?code=abc"))))
            .unwrap_err();
        assert_eq!(refused, FoError::new(502, wire::UNUSABLE_SESSION));
        assert_eq!(world.primary.get(), None);
    }

    #[test]
    fn an_expiring_session_is_refreshed_before_use() {
        let mut soon = session(1);
        soon.expires_at = "2027-01-15T08:00:10Z".into();
        let mut renewed = session(1);
        renewed.wajo_token = "access-2".into();
        let reply: Value = serde_json::from_str(&renewed.to_json_text()).unwrap();
        let world = world(Some(soon), move |seen| match path_of(seen).as_str() {
            "/auth/native-refresh" => ok(reply.clone()),
            "/v1/agentHandles/fo" => ok(json!({"id": "agent-1"})),
            _ => Answer::Json(404, json!({})),
        });
        let rt = runtime();
        rt.block_on(world.fo.ready());
        let account = world.fo.primary.clone();
        rt.block_on(world.fo.get(&account, "/v1/agentHandles/fo"))
            .unwrap();
        let seen = world.wajo.seen();
        assert_eq!(seen[0].body, r#"{"refreshToken":"refresh-1"}"#);
        assert_eq!(seen[1].header("authorization"), Some("Bearer access-2"));
        assert_eq!(world.primary.get().unwrap().wajo_token, "access-2");
    }

    #[test]
    fn a_renewal_keychain_will_not_take_is_kept_and_saved_later() {
        let mut soon = session(1);
        soon.expires_at = "2027-01-15T08:00:10Z".into();
        let mut renewed = session(1);
        renewed.wajo_token = "access-2".into();
        renewed.refresh_token = "refresh-2".into();
        let reply: Value = serde_json::from_str(&renewed.to_json_text()).unwrap();
        let world = world(Some(soon), move |seen| match path_of(seen).as_str() {
            "/auth/native-refresh" => ok(reply.clone()),
            _ => ok(json!({"id": "agent-1"})),
        });
        world.primary.refuse.store(1, Ordering::SeqCst);
        let rt = runtime();
        rt.block_on(world.fo.ready());
        let account = world.fo.primary.clone();
        rt.block_on(world.fo.get(&account, "/v1/agentHandles/fo"))
            .unwrap();
        // The call still goes out with the renewed token, and the rotated refresh token is kept.
        assert_eq!(
            world.wajo.seen()[1].header("authorization"),
            Some("Bearer access-2")
        );
        assert_eq!(
            lock(&account.state).session.as_ref().unwrap().refresh_token,
            "refresh-2"
        );
        assert_eq!(world.primary.get().unwrap().wajo_token, "access-1");
        rt.block_on(world.fo.get(&account, "/v1/agentHandles/fo"))
            .unwrap();
        // The next call saves it without asking Wajo to renew again.
        let renewals = world
            .wajo
            .seen()
            .iter()
            .filter(|s| s.path() == "/auth/native-refresh")
            .count();
        assert_eq!(renewals, 1);
        assert_eq!(world.primary.get().unwrap().refresh_token, "refresh-2");
    }

    #[test]
    fn a_refused_renewal_signs_out_and_a_network_failure_does_not() {
        let mut soon = session(1);
        soon.expires_at = "2027-01-15T08:00:10Z".into();
        let world = world(Some(soon.clone()), |_| Answer::Json(500, json!({})));
        let rt = runtime();
        rt.block_on(world.fo.ready());
        let account = world.fo.primary.clone();
        let failed = rt.block_on(world.fo.get(&account, "/x")).unwrap_err();
        assert_eq!(failed, FoError::new(502, wire::NO_REFRESH));
        assert!(world.primary.get().is_some());
        let world2 = super::testing::world(Some(soon), |_| Answer::Json(400, json!({})));
        rt.block_on(world2.fo.ready());
        let account = world2.fo.primary.clone();
        let failed = rt.block_on(world2.fo.get(&account, "/x")).unwrap_err();
        assert_eq!(failed, FoError::conflict(wire::EXPIRED));
        assert!(world2.primary.get().is_none());
        assert!(!world2.fo.primary.signed_in());
    }

    #[test]
    fn upstream_failures_read_as_agent_hub_said_them() {
        let world = world(Some(session(1)), |seen| match path_of(seen).as_str() {
            "/forbidden" => Answer::Json(403, json!({})),
            "/broken" => Answer::Json(500, json!({})),
            "/moved" => Answer::Json(302, json!({})),
            "/garbled" => Answer::Raw(200, b"not json".to_vec()),
            "/empty" => Answer::Raw(200, Vec::new()),
            _ => Answer::Json(401, json!({})),
        });
        let rt = runtime();
        rt.block_on(world.fo.ready());
        let account = world.fo.primary.clone();
        let get = |path: &str| rt.block_on(world.fo.get(&account, path));
        assert_eq!(
            get("/forbidden").unwrap_err(),
            FoError::new(403, wire::DECLINED)
        );
        assert_eq!(
            get("/broken").unwrap_err(),
            FoError::new(502, "Fo could not complete that (HTTP 500).")
        );
        assert_eq!(
            get("/moved").unwrap_err(),
            FoError::new(502, wire::UNREACHABLE)
        );
        assert_eq!(
            get("/garbled").unwrap_err(),
            FoError::new(502, wire::UNREADABLE)
        );
        assert_eq!(get("/empty").unwrap(), json!({}));
        assert!(world.primary.get().is_some());
        // A refused token signs out here.
        assert_eq!(
            get("/v1/sessions:recent").unwrap_err(),
            FoError::conflict(wire::EXPIRED)
        );
        assert!(world.primary.get().is_none());
        assert_eq!(
            get("/again").unwrap_err(),
            FoError::conflict(wire::SIGN_IN_FIRST)
        );
        let dead = super::testing::world(Some(session(1)), |_| ok(json!({})));
        let dead_fo = Fo::new(
            Config {
                data: dead.dir.clone(),
                login: crate::dot::fake::dead_origin(),
                agent: crate::dot::fake::dead_origin(),
                user: crate::dot::fake::dead_origin(),
            },
            crate::grok::wire::test_client(),
            Arc::new(|| NOW as f64),
            Arc::new({
                let held = dead.primary.clone();
                move |_: &str| -> Arc<dyn Sessions> { held.clone() }
            }),
            Box::new(|| {}),
        );
        rt.block_on(dead_fo.ready());
        let account = dead_fo.primary.clone();
        assert_eq!(
            rt.block_on(dead_fo.get(&account, "/x")).unwrap_err(),
            FoError::new(502, wire::UNREACHABLE)
        );
    }

    // Chats.

    #[test]
    fn pinned_chats_come_first_and_system_or_child_sessions_are_left_out() {
        let world = world(Some(session(1)), |seen| match path_of(seen).as_str() {
            "/v1/sessions:recent" => ok(json!({
                "pinnedSessions": [{"sessionId": "pin-1", "sessionName": "Trip to Lisbon"}],
                "sessions": [{"sessionId": "only-in-recents", "sessionName": "Ignored here"}],
            })),
            "/v1/sessions" => ok(json!({"sessions": [
                {"sessionId": "pin-1", "sessionName": "Trip to Lisbon"},
                {"sessionId": "r-1", "sessionName": "  "},
                {"sessionId": "sys", "system": true},
                {"sessionId": "kid", "parentSessionId": "r-1"},
                {"sessionId": "bad id"},
            ]})),
            _ => Answer::Json(404, json!({})),
        });
        let rt = runtime();
        rt.block_on(world.fo.ready());
        let account = world.fo.primary.clone();
        let chats = rt.block_on(world.fo.chats(&account, false)).unwrap();
        let rows: Vec<Value> = chats.iter().map(Chat::to_json).collect();
        assert_eq!(
            rows,
            vec![
                json!({"id": "fo-pin-1", "name": "Trip to Lisbon", "pinned": true, "kind": "chat", "at": ""}),
                json!({"id": "fo-r-1", "name": "Untitled chat", "pinned": false, "kind": "chat", "at": ""}),
            ]
        );
        let seen = world.wajo.seen();
        assert_eq!(
            seen[0].target,
            "/v1/sessions:recent?page_size=30&self_only=true"
        );
        assert_eq!(seen[0].header("authorization"), Some("Bearer access-1"));
        assert_eq!(seen[0].header("accept"), Some("application/json"));
        assert_eq!(seen[1].target, "/v1/sessions?page_size=50");
        rt.block_on(world.fo.chats(&account, false)).unwrap();
        assert_eq!(world.wajo.seen().len(), 2);
        // After 20 seconds they are read again.
        world.clock.fetch_add(20, Ordering::SeqCst);
        rt.block_on(world.fo.chats(&account, false)).unwrap();
        assert_eq!(world.wajo.seen().len(), 4);
    }

    #[test]
    fn a_new_chat_shows_until_fo_lists_it() {
        let listed = Arc::new(Mutex::new(json!({"sessions": []})));
        let list = listed.clone();
        let world = world(Some(session(1)), move |seen| {
            match (seen.method.as_str(), path_of(seen).as_str()) {
                ("GET", "/v1/agentHandles/fo") => ok(json!({"id": "agent-1"})),
                ("POST", "/v1/agents/agent-1/sessions:generateId") => {
                    ok(json!({"sessionId": "new-1"}))
                }
                ("GET", "/v1/sessions:recent") => ok(json!({"sessions": []})),
                ("GET", "/v1/sessions") => ok(lock(&list).clone()),
                _ => Answer::Json(404, json!({})),
            }
        });
        let rt = runtime();
        let made = rt.block_on(world.fo.new_chat(None)).unwrap();
        assert_eq!(made["id"], json!("fo-new-1"));
        assert_eq!(made["name"], json!("New chat"));
        assert_eq!(made["accountId"], json!("primary"));
        assert!(made["at"].as_str().unwrap().ends_with('Z'));
        let generate = world.wajo.seen()[1].clone();
        assert_eq!(generate.body, r#"{"agentId":"agent-1"}"#);
        assert_eq!(
            rt.block_on(world.fo.history("new-1")).unwrap(),
            Vec::<Value>::new()
        );
        assert!(world
            .wajo
            .seen()
            .iter()
            .all(|s| !s.path().ends_with("/events")));
        let account = world.fo.primary.clone();
        assert_eq!(
            ids(&rt.block_on(world.fo.chats(&account, true)).unwrap()),
            ["fo-new-1"]
        );
        *lock(&listed) = json!({"sessions": [{"sessionId": "new-1", "sessionName": "Groceries"}]});
        let chats = rt.block_on(world.fo.chats(&account, true)).unwrap();
        assert_eq!(
            chats.iter().map(Chat::to_json).collect::<Vec<_>>(),
            vec![
                json!({"id": "fo-new-1", "name": "Groceries", "pinned": false, "kind": "chat", "at": ""})
            ]
        );
        // The agent is asked for once.
        rt.block_on(world.fo.new_chat(Some("primary"))).unwrap();
        let handles = world
            .wajo
            .seen()
            .iter()
            .filter(|s| s.path() == "/v1/agentHandles/fo")
            .count();
        assert_eq!(handles, 1);
        assert_eq!(
            rt.block_on(world.fo.new_chat(Some("acct-000000000000")))
                .unwrap_err(),
            FoError::new(404, wire::NOT_LINKED)
        );
    }

    #[test]
    fn a_new_chat_needs_fo_to_name_its_agent_and_session() {
        let world = world(Some(session(1)), |seen| match path_of(seen).as_str() {
            "/v1/agentHandles/fo" => ok(json!({"id": "bad id"})),
            _ => ok(json!({})),
        });
        let rt = runtime();
        assert_eq!(
            rt.block_on(world.fo.new_chat(None)).unwrap_err(),
            FoError::new(502, wire::NO_AGENT)
        );
        let world = super::testing::world(Some(session(1)), |seen| match path_of(seen).as_str() {
            "/v1/agentHandles/fo" => ok(json!({"id": "agent-1"})),
            _ => ok(json!({})),
        });
        assert_eq!(
            rt.block_on(world.fo.new_chat(None)).unwrap_err(),
            FoError::new(502, wire::NO_NEW_CHAT)
        );
    }

    #[test]
    fn recent_chats_read_on_until_three_when_call_parts_fill_a_page() {
        let world = world(Some(session(1)), |seen| match path_of(seen).as_str() {
            "/v1/sessions:recent" => {
                ok(json!({"pinnedSessions": [{"sessionId": "p", "sessionName": "Pinned"}]}))
            }
            "/v1/sessions" => {
                let token = query(seen, "page_token");
                let parts: Vec<Value> = (0..3)
                    .map(|n| {
                        json!({"sessionId": format!("part-{token}-{n}"), "parentSessionId": "call",
                                    "channel": "SESSION_CHANNEL_VOICE"})
                    })
                    .collect();
                let mut rows = Vec::new();
                let next = match token.as_str() {
                    "" => {
                        rows.push(json!({"sessionId": "p", "sessionName": "Pinned"}));
                        rows.push(json!({"sessionId": "one", "sessionName": "One"}));
                        rows.extend(parts);
                        "t2"
                    }
                    "t2" => {
                        rows.extend(parts);
                        rows.push(json!({"sessionId": "two", "sessionName": "Two"}));
                        "t3"
                    }
                    _ => {
                        rows.push(json!({"sessionId": "three", "sessionName": "Three"}));
                        rows.push(json!({"sessionId": "four", "sessionName": "Four"}));
                        "t4"
                    }
                };
                ok(json!({"sessions": rows, "nextPageToken": next}))
            }
            _ => Answer::Json(404, json!({})),
        });
        let rt = runtime();
        rt.block_on(world.fo.ready());
        let account = world.fo.primary.clone();
        let chats = rt.block_on(world.fo.chats(&account, false)).unwrap();
        assert_eq!(
            ids(&chats),
            ["fo-p", "fo-one", "fo-two", "fo-three", "fo-four"]
        );
        assert_eq!(listings(&world, "50").len(), 3);
        assert_eq!(query(&listings(&world, "50")[1], "page_token"), "t2");
    }

    #[test]
    fn recent_chats_stop_after_five_pages() {
        let world = world(Some(session(1)), |seen| match path_of(seen).as_str() {
            "/v1/sessions:recent" => ok(json!({"sessions": []})),
            _ => ok(
                json!({"sessions": [{"sessionId": "x", "parentSessionId": "call"}], "nextPageToken": "more"}),
            ),
        });
        let rt = runtime();
        rt.block_on(world.fo.ready());
        let account = world.fo.primary.clone();
        assert!(rt
            .block_on(world.fo.chats(&account, false))
            .unwrap()
            .is_empty());
        assert_eq!(listings(&world, "50").len(), 5);
    }

    #[test]
    fn history_reads_every_page_newest_first_without_call_parts() {
        let world = world(Some(session(1)), |seen| match path_of(seen).as_str() {
            "/v1/sessions" if query(seen, "page_size") == "200" => {
                match query(seen, "page_token").as_str() {
                    "" => ok(json!({"sessions": [
                    {"sessionId": "old", "sessionName": "Old mail", "channel": "SESSION_CHANNEL_EMAIL", "lastActivityAt": "2026-10-30T09:00:00Z"},
                    {"sessionId": "part", "parentSessionId": "call", "channel": "SESSION_CHANNEL_VOICE", "lastActivityAt": "2026-12-06T09:00:00Z"},
                ], "nextPageToken": "n"})),
                    _ => ok(json!({"sessions": [
                        {"sessionId": "new", "sessionName": "New text", "channel": "SESSION_CHANNEL_SMS", "lastActivityAt": "2026-12-05T09:00:00Z"},
                        {"sessionId": "sys", "system": true},
                    ]})),
                }
            }
            "/v1/sessions" => ok(json!({"sessions": []})),
            "/v1/sessions:recent" => ok(
                json!({"pinnedSessions": [{"sessionId": "old", "sessionName": "Old mail"}], "sessions": []}),
            ),
            _ => Answer::Json(404, json!({})),
        });
        let rt = runtime();
        assert_eq!(
            rt.block_on(world.fo.all_chats(false)).unwrap(),
            vec![
                json!({"id": "fo-new", "name": "New text", "pinned": false, "kind": "sms", "at": "2026-12-05T09:00:00Z"}),
                json!({"id": "fo-old", "name": "Old mail", "pinned": true, "kind": "email", "at": "2026-10-30T09:00:00Z"}),
            ]
        );
        let listed = listings(&world, "200");
        assert_eq!(listed[0].target, "/v1/sessions?page_size=200");
        assert_eq!(query(&listed[1], "page_token"), "n");
        rt.block_on(world.fo.all_chats(false)).unwrap();
        assert_eq!(listings(&world, "200").len(), 2);
        rt.block_on(world.fo.all_chats(true)).unwrap();
        assert_eq!(listings(&world, "200").len(), 4);
    }

    #[test]
    fn history_stops_after_twenty_pages() {
        let world = world(Some(session(1)), |seen| match path_of(seen).as_str() {
            "/v1/sessions:recent" => ok(json!({"sessions": []})),
            _ => ok(json!({"sessions": [], "nextPageToken": "more"})),
        });
        let rt = runtime();
        rt.block_on(world.fo.all_chats(false)).unwrap();
        assert_eq!(listings(&world, "200").len(), 20);
    }

    #[test]
    fn a_chat_opened_from_history_stays_in_status_until_recents_list_it() {
        let first = Arc::new(Mutex::new(json!({"sessions": [
            {"sessionId": "a", "sessionName": "a"}, {"sessionId": "b", "sessionName": "b"},
            {"sessionId": "c", "sessionName": "c"}], "nextPageToken": "n"})));
        let page = first.clone();
        let world = world(Some(session(1)), move |seen| match path_of(seen).as_str() {
            "/v1/sessions" => match query(seen, "page_token").as_str() {
                "" => ok(lock(&page).clone()),
                _ => ok(
                    json!({"sessions": [{"sessionId": "old", "sessionName": "Old mail", "channel": "SESSION_CHANNEL_EMAIL"}]}),
                ),
            },
            "/v1/sessions:recent" => ok(json!({"sessions": []})),
            "/v1/sessions/old/events" => ok(json!({"events": []})),
            "/v1/users/me/profile" => ok(json!({"displayName": "Sam"})),
            _ => Answer::Json(404, json!({})),
        });
        let rt = runtime();
        rt.block_on(world.fo.ready());
        let account = world.fo.primary.clone();
        let chats = rt.block_on(world.fo.chats(&account, false)).unwrap();
        assert!(!ids(&chats).contains(&"fo-old".to_string()));
        rt.block_on(world.fo.all_chats(false)).unwrap();
        rt.block_on(world.fo.history("old")).unwrap();
        let (state, statuses) = rt.block_on(world.fo.state());
        let listed: Vec<&str> = state["chats"]
            .as_array()
            .unwrap()
            .iter()
            .map(|chat| chat["id"].as_str().unwrap())
            .collect();
        assert_eq!(listed, ["fo-a", "fo-b", "fo-c", "fo-old"]);
        assert_eq!(statuses["fo-old"]["ready"], json!(true));
        assert_eq!(statuses["fo-old"]["detail"], json!("Using Sam."));
        *lock(&first) = json!({"sessions": [{"sessionId": "old", "sessionName": "Old mail"},
            {"sessionId": "a", "sessionName": "a"}, {"sessionId": "b", "sessionName": "b"},
            {"sessionId": "c", "sessionName": "c"}]});
        let chats = rt.block_on(world.fo.chats(&account, true)).unwrap();
        assert_eq!(ids(&chats), ["fo-old", "fo-a", "fo-b", "fo-c"]);
    }

    #[test]
    fn pinning_goes_through_fo_and_shows_at_once() {
        let world = world(Some(session(1)), |seen| {
            match (seen.method.as_str(), path_of(seen).as_str()) {
                ("GET", "/v1/sessions") => {
                    ok(json!({"sessions": [{"sessionId": "a", "sessionName": "A"}]}))
                }
                ("GET", "/v1/sessions:recent") => {
                    ok(json!({"sessions": [{"sessionId": "a", "sessionName": "A"}]}))
                }
                ("POST", "/v1/sessions/a:pin") | ("POST", "/v1/sessions/a:unpin") => ok(json!({})),
                _ => Answer::Json(404, json!({})),
            }
        });
        let rt = runtime();
        rt.block_on(world.fo.ready());
        let account = world.fo.primary.clone();
        rt.block_on(world.fo.chats(&account, false)).unwrap();
        rt.block_on(world.fo.all_chats(false)).unwrap();
        let before = world.changes.load(Ordering::SeqCst);
        rt.block_on(world.fo.pin("a", true)).unwrap();
        let last = world.wajo.seen().last().unwrap().clone();
        assert_eq!((last.method.as_str(), last.body.as_str()), ("POST", "{}"));
        assert!(lock(&account.state).recents.as_ref().unwrap()[0].pinned);
        assert_eq!(lock(&account.state).recents_at, 0.0);
        assert_eq!(
            rt.block_on(world.fo.all_chats(false)).unwrap()[0]["pinned"],
            json!(true)
        );
        assert_eq!(world.changes.load(Ordering::SeqCst), before + 1);
        rt.block_on(world.fo.pin("a", false)).unwrap();
        assert_eq!(
            world.wajo.seen().last().unwrap().path(),
            "/v1/sessions/a:unpin"
        );
        assert_eq!(
            rt.block_on(world.fo.all_chats(false)).unwrap()[0]["pinned"],
            json!(false)
        );
    }

    #[test]
    fn a_refused_pin_changes_nothing() {
        let world = world(Some(session(1)), |seen| {
            match (seen.method.as_str(), path_of(seen).as_str()) {
                ("GET", "/v1/sessions:recent") => ok(json!({"sessions": []})),
                ("GET", "/v1/sessions") => {
                    ok(json!({"sessions": [{"sessionId": "a", "sessionName": "A"}]}))
                }
                _ => Answer::Json(500, json!({})),
            }
        });
        let rt = runtime();
        rt.block_on(world.fo.ready());
        let account = world.fo.primary.clone();
        rt.block_on(world.fo.chats(&account, false)).unwrap();
        assert!(rt.block_on(world.fo.pin("a", true)).is_err());
        assert!(!lock(&account.state).recents.as_ref().unwrap()[0].pinned);
    }

    #[test]
    fn status_lists_each_accounts_chats_and_its_failures() {
        let world = world(Some(session(1)), |seen| match path_of(seen).as_str() {
            "/v1/sessions:recent" => {
                ok(json!({"pinnedSessions": [{"sessionId": "s1", "sessionName": "Trip"}]}))
            }
            "/v1/sessions" => ok(json!({"sessions": []})),
            "/v1/users/me/profile" => {
                ok(json!({"profile": {"firstName": "Sam", "lastName": "Lee"}}))
            }
            _ => Answer::Json(404, json!({})),
        });
        let rt = runtime();
        let (state, statuses) = rt.block_on(world.fo.state());
        assert_eq!(state["route"], json!("imessage"));
        assert_eq!(state["signedIn"], json!(true));
        assert_eq!(state["account"], json!("Sam Lee"));
        assert_eq!(
            state["accounts"],
            json!([{"id": "primary", "account": "Sam Lee", "signedIn": true, "chatCount": 1, "canRemove": true}])
        );
        assert_eq!(
            state["chats"],
            json!([{"id": "fo-s1", "name": "Trip", "pinned": true, "kind": "chat", "at": "",
                    "accountId": "primary", "accountName": "Sam Lee"}])
        );
        assert_eq!(
            statuses["fo-s1"],
            json!({"label": "Connected", "detail": "Using Sam Lee.", "ready": true, "responding": false})
        );
        assert_eq!(world.fo.ready_count(), 1);
        // Signed out: nothing listed.
        let out = super::testing::world(None, |_| ok(json!({})));
        let (state, statuses) = rt.block_on(out.fo.state());
        assert_eq!(state["signedIn"], json!(false));
        assert_eq!(state["accounts"], json!([]));
        assert!(statuses.is_empty());
        // A failing account keeps its row with the reason.
        let failing = super::testing::world(Some(session(1)), |_| Answer::Json(500, json!({})));
        let (state, _) = rt.block_on(failing.fo.state());
        assert_eq!(
            state["error"],
            json!("Fo could not complete that (HTTP 500).")
        );
        assert_eq!(state["accounts"][0]["account"], json!("Account 1"));
        assert_eq!(state["accounts"][0]["chatCount"], json!(0));
        assert_eq!(state["accounts"][0]["error"], state["error"]);
        // One signed out by Fo is left out.
        let refused = super::testing::world(Some(session(1)), |_| Answer::Json(401, json!({})));
        let (state, _) = rt.block_on(refused.fo.state());
        assert_eq!(state["signedIn"], json!(false));
        assert_eq!(state["error"], json!(wire::EXPIRED));
    }

    // Sending.

    #[test]
    fn a_reply_shows_while_it_streams_then_history_takes_over() {
        let (feed, stream) = mpsc::channel::<Vec<u8>>();
        let stream = Mutex::new(Some(stream));
        let events = Arc::new(Mutex::new(
            json!({"events": [{"id": "u0", "author": "user", "text": "Hi"}]}),
        ));
        let held = events.clone();
        let world = world(Some(session(1)), move |seen| {
            match (seen.method.as_str(), path_of(seen).as_str()) {
                ("GET", "/v1/sessions/s-1/events") => ok(lock(&held).clone()),
                ("POST", "/v1/sessions/s-1:run") => Answer::Stream(lock(&stream).take().unwrap()),
                _ => Answer::Json(404, json!({})),
            }
        });
        let rt = runtime();
        rt.block_on(world.fo.history("s-1")).unwrap();
        rt.block_on(world.fo.send("s-1", "Book it")).unwrap();
        let run = world.wajo.seen().last().unwrap().clone();
        assert_eq!(run.body, r#"{"chatMessage":"Book it"}"#);
        assert_eq!(
            run.header("accept"),
            Some("application/x-ndjson, application/json")
        );
        assert_eq!(run.header("authorization"), Some("Bearer access-1"));
        assert_eq!(
            rt.block_on(world.fo.send("s-1", "Again")).unwrap_err(),
            FoError::conflict(wire::BUSY)
        );
        let line = |value: Value| format!("{value}\n").into_bytes();
        feed.send(line(json!({"started": {}}))).unwrap();
        // A frame may arrive in pieces.
        let delta = line(json!({"textDelta": {"text": "On "}}));
        feed.send(delta[..5].to_vec()).unwrap();
        feed.send(delta[5..].to_vec()).unwrap();
        let account = world.fo.primary.clone();
        let reply = || {
            lock(&account.state)
                .runs
                .get("fo-s-1")
                .map(|run| run.reply.clone())
        };
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while reply().as_deref() != Some("On ") {
            assert!(std::time::Instant::now() < until, "no delta");
            std::thread::sleep(Duration::from_millis(10));
        }
        let live = rt.block_on(world.fo.history("s-1")).unwrap();
        let shown: Vec<(Value, Value)> = live
            .iter()
            .map(|row| (row["self"].clone(), row["text"].clone()))
            .collect();
        assert_eq!(
            shown,
            vec![
                (json!(true), json!("Hi")),
                (json!(true), json!("Book it")),
                (json!(false), json!("On "))
            ]
        );
        assert!(live[2]["id"].as_str().unwrap().starts_with("fo-live-"));
        assert!(live[1]["id"].as_str().unwrap().starts_with("fo-sent-"));
        // While Fo replies, the history is not read again.
        let reads = || {
            world
                .wajo
                .seen()
                .iter()
                .filter(|s| s.path().ends_with("/events"))
                .count()
        };
        assert_eq!(reads(), 1);
        lock(&events)["events"].as_array_mut().unwrap().extend([
            json!({"id": "u1", "author": "user", "text": "Book it"}),
            json!({"id": "a1", "author": "assistant", "text": "On it."}),
        ]);
        feed.send(line(json!({"textDelta": {"text": "it."}})))
            .unwrap();
        feed.send(line(
            json!({"result": {"runDone": {"status": "AGENT_RUN_STATUS_COMPLETED"}}}),
        ))
        .unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while lock(&account.state).runs.contains_key("fo-s-1") {
            assert!(std::time::Instant::now() < until, "run did not end");
            std::thread::sleep(Duration::from_millis(10));
        }
        let rows = rt.block_on(world.fo.history("s-1")).unwrap();
        let ids: Vec<&str> = rows.iter().map(|row| row["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["u0", "u1", "a1"]);
        drop(feed);
    }

    #[test]
    fn a_send_shows_as_responding_in_status() {
        let (feed, stream) = mpsc::channel::<Vec<u8>>();
        let stream = Mutex::new(Some(stream));
        let world = world(Some(session(1)), move |seen| {
            match (seen.method.as_str(), path_of(seen).as_str()) {
                ("GET", "/v1/sessions:recent") => {
                    ok(json!({"pinnedSessions": [{"sessionId": "s-1", "sessionName": "Trip"}]}))
                }
                ("GET", "/v1/sessions") => ok(json!({"sessions": []})),
                ("POST", "/v1/sessions/s-1:run") => Answer::Stream(lock(&stream).take().unwrap()),
                ("GET", "/v1/sessions/s-1/events") => ok(json!({"events": []})),
                _ => Answer::Json(404, json!({})),
            }
        });
        let rt = runtime();
        rt.block_on(world.fo.state());
        rt.block_on(world.fo.send("s-1", "Hi")).unwrap();
        let (_, statuses) = rt.block_on(world.fo.state());
        assert_eq!(statuses["fo-s-1"]["responding"], json!(true));
        // An error frame ends the run.
        feed.send(b"{\"error\": {\"message\": \"x\"}}\n".to_vec())
            .unwrap();
        let account = world.fo.primary.clone();
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while lock(&account.state).runs.contains_key("fo-s-1") {
            assert!(std::time::Instant::now() < until, "run did not end");
            std::thread::sleep(Duration::from_millis(10));
        }
        let (_, statuses) = rt.block_on(world.fo.state());
        assert_eq!(statuses["fo-s-1"]["responding"], json!(false));
    }

    #[test]
    fn a_refused_send_raises_and_leaves_no_run() {
        for (code, expected) in [
            (429, FoError::new(429, wire::TOO_MANY)),
            (403, FoError::new(403, wire::CHAT_DECLINED)),
            (500, FoError::new(502, wire::NOT_ACCEPTED)),
            (401, FoError::conflict(wire::EXPIRED)),
        ] {
            let world = world(Some(session(1)), move |_| Answer::Json(code, json!({})));
            let rt = runtime();
            assert_eq!(
                rt.block_on(world.fo.send("s-1", "Hi")).unwrap_err(),
                expected
            );
            assert!(lock(&world.fo.primary.state).runs.is_empty());
            assert_eq!(world.primary.get().is_none(), code == 401);
        }
        let out = super::testing::world(None, |_| ok(json!({})));
        let rt = runtime();
        assert_eq!(
            rt.block_on(out.fo.send("s-1", "Hi")).unwrap_err(),
            FoError::conflict(wire::SIGN_IN_FIRST)
        );
        assert!(lock(&out.fo.primary.state).runs.is_empty());
    }

    // More than one account.

    const SLOT: &str = "acct-aaaaaaaaaaaa";

    fn redeeming(user: Session) -> impl Fn(&Seen) -> Answer + Send + Sync {
        let reply: Value = serde_json::from_str(&user.to_json_text()).unwrap();
        move |seen: &Seen| match path_of(seen).as_str() {
            "/auth/native-redeem" => ok(reply.clone()),
            _ => Answer::Json(404, json!({})),
        }
    }

    #[test]
    fn an_extra_account_survives_a_failed_keychain_read() {
        let world = world_with(Some(session(1)), &[(SLOT, None)], redeeming(session(3)));
        let rt = runtime();
        rt.block_on(world.fo.begin_login());
        rt.block_on(world.fo.finish_login(Some(&json!("wajo://auth?code=abc"))))
            .unwrap();
        let saved: Value =
            serde_json::from_slice(&std::fs::read(world.dir.join("accounts.json")).unwrap())
                .unwrap();
        let saved: Vec<&str> = saved
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap())
            .collect();
        assert_eq!(saved.len(), 2);
        assert!(saved.contains(&SLOT));
        assert!(saved.iter().all(|id| accounts::extra_slot(id)));
    }

    #[test]
    fn signing_back_in_to_an_extra_account_does_not_copy_it_to_the_main_slot() {
        let world = world_with(None, &[(SLOT, Some(session(2)))], redeeming(session(2)));
        let rt = runtime();
        rt.block_on(world.fo.begin_login());
        rt.block_on(world.fo.finish_login(Some(&json!("wajo://auth?code=abc"))))
            .unwrap();
        assert_eq!(world.primary.get(), None);
        assert!(!world.fo.primary.signed_in());
        assert_eq!(world.store(SLOT).get().unwrap().user_id, "user-2");
        assert_eq!(world.fo.extras().len(), 1);
    }

    #[test]
    fn fo_accounts_are_unlimited_and_each_chat_uses_its_own_account() {
        let redeem = Arc::new(Mutex::new(session(1)));
        let next = redeem.clone();
        let world = world(None, move |seen| match path_of(seen).as_str() {
            "/auth/native-redeem" => ok(serde_json::from_str(&lock(&next).to_json_text()).unwrap()),
            "/v1/sessions:recent" => ok(json!({"sessions": []})),
            "/v1/sessions" => {
                let mine = seen.header("authorization") == Some("Bearer access-2");
                let chat = if mine { "two" } else { "one" };
                ok(json!({"sessions": [{"sessionId": chat, "sessionName": chat}]}))
            }
            "/v1/users/me/profile" => ok(json!({})),
            "/v1/sessions/two/events" | "/v1/sessions/one/events" => ok(json!({"events": []})),
            "/auth/native-signout" => ok(json!({})),
            _ => Answer::Json(404, json!({})),
        });
        let rt = runtime();
        for user in [1, 2] {
            *lock(&redeem) = session(user);
            rt.block_on(world.fo.begin_login());
            rt.block_on(world.fo.finish_login(Some(&json!("wajo://auth?code=abc"))))
                .unwrap();
        }
        assert_eq!(world.primary.get().unwrap().user_id, "user-1");
        let saved = std::fs::read_to_string(world.dir.join("accounts.json")).unwrap();
        assert!(!saved.contains("access") && !saved.contains("refresh"));
        let extra = world.fo.extras()[0].id.clone();
        let (state, statuses) = rt.block_on(world.fo.state());
        let names: Vec<&str> = state["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["account"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["Account 1", "Account 2"]);
        assert_eq!(statuses.len(), 2);
        assert_eq!(state["chats"][1]["accountId"], json!(extra));
        // A chat's history goes through the account that lists it.
        rt.block_on(world.fo.history("two")).unwrap();
        let read = world
            .wajo
            .seen()
            .into_iter()
            .find(|s| s.path() == "/v1/sessions/two/events")
            .unwrap();
        assert_eq!(read.header("authorization"), Some("Bearer access-2"));
        let merged = rt.block_on(world.fo.all_chats(false)).unwrap();
        assert_eq!(merged.len(), 2);
        assert!(merged.iter().all(|row| row.get("accountId").is_some()));
        // Removing the extra leaves the main account.
        let removed = rt.block_on(world.fo.remove_account(&extra)).unwrap();
        assert_eq!(removed, json!({"removed": true, "id": extra}));
        assert!(world.fo.extras().is_empty());
        assert!(world.primary.get().is_some());
        assert_eq!(world.store(&extra).get(), None);
        assert_eq!(
            rt.block_on(world.fo.remove_account(&extra)).unwrap_err(),
            FoError::new(404, wire::NOT_LINKED)
        );
        let signout = world
            .wajo
            .seen()
            .into_iter()
            .find(|s| s.path() == "/auth/native-signout")
            .unwrap();
        assert_eq!(signout.body, r#"{"refreshToken":"refresh-2"}"#);
        // The main account's sign-out does not move an extra up.
        let main = rt.block_on(world.fo.remove_account("primary")).unwrap();
        assert_eq!(main, json!({"removed": true, "id": "primary"}));
        assert_eq!(world.primary.get(), None);
    }

    #[test]
    fn the_route_is_chosen_and_kept() {
        let world = world(None, |_| ok(json!({})));
        assert_eq!(world.fo.route(), "imessage");
        world.fo.choose(Some(&json!("account"))).unwrap();
        assert_eq!(world.fo.route(), "account");
        assert_eq!(
            world.fo.choose(Some(&json!("fax"))).unwrap_err(),
            FoError::new(400, wire::BAD_ROUTE)
        );
        assert_eq!(world.fo.choose(None).unwrap_err().status, 400);
        assert_eq!(world.changes.load(Ordering::SeqCst), 1);
    }
}
