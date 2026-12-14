//! Signing in to Dot: the ChatGPT window, the ChatGPT sign-in on this Mac, and Codex's
//! device code. Each ends with an account in the core's vault and its Dot room found and
//! checked with ChatGPT.
//!
//! Ports `DotSignIn` from the removed `agent-hub/dot_signin.py` and the window half of the Python Dot
//! service (`begin_login`, `window_open`, `end_window`, `finish_login`) from
//! the removed `agent-hub/dot_matrix.py`. The bridge's own sign-in steps are replaced by
//! [`ChatGpt::discover`]; nothing else changed.

use super::*;
use crate::dot::accounts::{read_local, Account, DeviceCode, Kind, DEVICE_PAGE, KEYCHAIN, NETWORK};

/// How long a sign-in started in Clovy's ChatGPT window holds off other sign-ins.
const WINDOW_HOLD: i64 = 15 * 60;
/// How long a device code stays good.
const DEVICE_LIFE: i64 = 15 * 60;

pub const NO_LOCAL: &str =
    "ChatGPT on this Mac is not signed in. Use Sign in with ChatGPT instead.";
pub const WINDOW: &str = "Finish or close the ChatGPT sign-in window first.";
pub const NOT_RENEWABLE: &str = "ChatGPT did not return a renewable sign-in.";
pub const START_AGAIN: &str = "Start ChatGPT sign-in again in Clovy.";
pub const REMOVED: &str = "That ChatGPT account was removed from Clovy.";
/// What the bridge said when the account had no Dot chosen.
pub const NO_DOT: &str =
    "No Dot is selected in ChatGPT. Pick your Dot at chatgpt.com/dots, then connect again.";
/// The bridge said "The bridge could not link your Dot..."; there is no bridge now.
pub const LINK_FAILED: &str =
    "Clovy could not link your Dot. Check the ChatGPT account and try again.";

#[derive(Debug, Clone, Default, PartialEq)]
enum Device {
    #[default]
    Idle,
    Pending {
        code: String,
        since: i64,
    },
    Expired,
    Failed(String),
    Linked(bool),
}

#[derive(Default)]
pub(super) struct SignIn {
    /// When Clovy's ChatGPT window started its sign-in.
    window: Option<i64>,
    turn: u64,
    device: Device,
}

impl Device {
    fn to_json(&self) -> Value {
        match self {
            Device::Idle => json!({"state": "idle"}),
            Device::Pending { code, .. } => json!({"state": "pending", "code": code}),
            Device::Expired => json!({"state": "expired"}),
            Device::Failed(detail) => json!({"state": "failed", "detail": detail}),
            Device::Linked(added) => json!({"state": "linked", "added": added}),
        }
    }
}

/// The text for a Dot that could not be found or checked after signing in.
fn link_problem(error: &Error) -> String {
    match error {
        Error::NotFound => NO_DOT.into(),
        Error::SignIn(error) => error.to_string(),
        Error::Transport => NETWORK.into(),
        Error::Upstream { status, .. } if *status >= 500 || *status == 429 => NETWORK.into(),
        _ => LINK_FAILED.into(),
    }
}

/// `0 < len(value) < 24000` for a string.
fn renewable(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|text| (1..24_000).contains(&text.chars().count()))
}

impl Service {
    fn signing(&self) -> MutexGuard<'_, SignIn> {
        lock(&self.sign_in)
    }

    // The ChatGPT window.

    /// `begin_login`: Clovy opened its ChatGPT window.
    pub fn begin_window(&self) -> Value {
        self.signing().window = Some(self.accounts.now());
        json!({"ok": true})
    }

    /// `window_open`: a window sign-in started less than 15 minutes ago.
    fn window_open(&self) -> bool {
        let now = self.accounts.now();
        self.signing()
            .window
            .is_some_and(|started| now - started < WINDOW_HOLD)
    }

    /// `window_closed`: the window's sign-in no longer holds others off.
    pub fn window_closed(&self) -> Value {
        self.signing().window = None;
        json!({"ok": true})
    }

    /// `finish_login`: the window's `{accessToken, sessionToken}` become a web account. A
    /// failure keeps the window's sign-in open, so the same window can try again.
    pub async fn finish_window(&self, access: &Value, session: &Value) -> Result<Value, DotError> {
        let (Some(access), Some(session)) = (renewable(access), renewable(session)) else {
            return Err(refuse(NOT_RENEWABLE));
        };
        if self.signing().window.take().is_none() {
            return Err(refuse(START_AGAIN));
        }
        let linked = match Account::new(Kind::Web, access, Some(session.into())) {
            Some(account) => self.link(account, None, &|| true).await,
            None => Err(refuse(NOT_RENEWABLE)),
        };
        match linked {
            Ok(_) => Ok(json!({"ok": true})),
            Err(error) => {
                self.signing().window = Some(self.accounts.now());
                Err(error)
            }
        }
    }

    // Use ChatGPT on this Mac.

    /// `local`: the ChatGPT sign-in Codex keeps on this Mac, and whether it is linked.
    pub fn local(&self) -> Value {
        let Some(found) = read_local(self.accounts.codex_auth(), self.accounts.now()) else {
            return json!({});
        };
        let linked = self
            .accounts
            .logins()
            .is_ok_and(|logins| logins.contains(&found.login))
            && !matches!(
                self.accounts.status(&found.login),
                Err(_) | Ok(Status::NeedsSignIn)
            )
            && self.accounts.attention(&found.login).is_none();
        json!({"email": found.email, "linked": linked})
    }

    /// `import_local`: links the ChatGPT sign-in on this Mac.
    pub async fn import_local(&self) -> Result<Value, DotError> {
        let Some(found) = read_local(self.accounts.codex_auth(), self.accounts.now()) else {
            return Err(bad(NO_LOCAL));
        };
        if self.window_open() {
            return Err(refuse(WINDOW));
        }
        let account = Account::new(Kind::Mac, &found.access_token, None)
            .ok_or_else(|| bad(accounts::REFUSED))?;
        let login = account.login.clone();
        let added = self.link(account, Some("mac"), &|| true).await?;
        Ok(json!({"loginId": login, "added": added}))
    }

    // Sign in with ChatGPT (device code).

    /// `device_start`: asks OpenAI for a code, opens its page and waits for approval.
    pub async fn device_start(&self) -> Result<Value, DotError> {
        if self.window_open() {
            return Err(refuse(WINDOW));
        }
        let turn = {
            let mut signing = self.signing();
            signing.turn += 1;
            signing.device = Device::Idle;
            signing.turn
        };
        let started = self.accounts.device_start().await.map_err(bad)?;
        let reply = json!({"code": started.user_code, "url": DEVICE_PAGE});
        {
            let mut signing = self.signing();
            if signing.turn != turn {
                return Ok(reply);
            }
            signing.device = Device::Pending {
                code: started.user_code.clone(),
                since: self.accounts.now(),
            };
        }
        if let Some(me) = self.me.upgrade() {
            tokio::spawn(async move { me.poll_device(turn, started).await });
        }
        self.open_page().await;
        Ok(reply)
    }

    async fn open_page(&self) {
        let run = self.config.run.clone();
        let opener = if cfg!(target_os = "macos") {
            "/usr/bin/open"
        } else {
            "xdg-open"
        };
        let _ = tokio::task::spawn_blocking(move || {
            run.run(opener, &[DEVICE_PAGE], None, Duration::from_secs(10))
        })
        .await;
    }

    /// `_expired`: a pending code too old to approve.
    fn expire(&self, signing: &mut SignIn) {
        if let Device::Pending { since, .. } = signing.device {
            if self.accounts.now() - since >= DEVICE_LIFE {
                signing.device = Device::Expired;
            }
        }
    }

    fn device_active(&self, turn: u64) -> bool {
        self.signing().turn == turn
    }

    fn settle(&self, turn: u64, device: Device) {
        let mut signing = self.signing();
        if signing.turn == turn {
            signing.device = device;
        }
    }

    /// `_poll`: waits for approval, then signs in. A newer start or a cancel ends it.
    async fn poll_device(&self, turn: u64, started: DeviceCode) {
        let outcome: Result<_, DotError> = async {
            loop {
                {
                    let mut signing = self.signing();
                    if signing.turn != turn {
                        return Ok(None);
                    }
                    self.expire(&mut signing);
                    if !matches!(signing.device, Device::Pending { .. }) {
                        return Ok(None);
                    }
                }
                match self.accounts.device_poll(&started).await.map_err(bad)? {
                    Some(grant) => break Ok(Some(grant)),
                    None => {
                        tokio::time::sleep(self.config.poll_unit * started.interval as u32).await
                    }
                }
            }
        }
        .await;
        let grant = match outcome {
            Ok(Some(grant)) => grant,
            Ok(None) => return,
            Err(error) => {
                if self.device_active(turn) {
                    self.settle(turn, Device::Failed(error.text));
                }
                return;
            }
        };
        let linked = async {
            let account = self.accounts.exchange(&grant).await.map_err(bad)?;
            if !self.device_active(turn) {
                return Ok(None);
            }
            self.link(account, Some("device"), &|| self.device_active(turn))
                .await
                .map(Some)
        }
        .await;
        match linked {
            Ok(Some(added)) => self.settle(turn, Device::Linked(added)),
            Ok(None) => {}
            Err(error) => self.settle(turn, Device::Failed(error.text)),
        }
    }

    pub fn device_status(&self) -> Value {
        let mut signing = self.signing();
        self.expire(&mut signing);
        signing.device.to_json()
    }

    /// `device_open`: opens OpenAI's page again for a code still waiting for approval.
    pub async fn device_open(&self) -> Value {
        let status = self.device_status();
        if status["state"] == "pending" {
            self.open_page().await;
        }
        status
    }

    pub fn device_cancel(&self) -> Value {
        let mut signing = self.signing();
        signing.turn += 1;
        signing.device = Device::Idle;
        json!({"state": "idle"})
    }

    // Linking.

    /// Saves `account`, finds and checks its Dot, and starts serving it. A repeat sign-in
    /// keeps the account's rooms (and with them its archive and kept character); a new
    /// account whose Dot cannot be found is not kept. `source` (`mac` or `device`) is
    /// recorded in `links.json` as Agent Hub recorded it. Answers whether it was new.
    async fn link(
        &self,
        mut account: Account,
        source: Option<&str>,
        wanted: &(dyn Fn() -> bool + Sync),
    ) -> Result<bool, DotError> {
        if source.is_some() && self.window_open() {
            return Err(refuse(WINDOW));
        }
        if !wanted() {
            return Err(refuse(REMOVED));
        }
        let login = account.login.clone();
        let accounts = self.accounts.clone();
        let before = {
            let login = login.clone();
            tokio::task::spawn_blocking(move || {
                let known = accounts.logins().unwrap_or_default().contains(&login);
                (known, accounts.account(&login).ok())
            })
            .await
            .unwrap_or((false, None))
        };
        let added = !before.0;
        if let Some(existing) = before.1 {
            account.rooms = existing.rooms;
        }
        self.save(account.clone()).await?;
        let found = self.client(&login).discover(self.accounts.now()).await;
        let found = match found {
            Ok(found) => found,
            Err(error) => {
                if added {
                    let accounts = self.accounts.clone();
                    let forget = login.clone();
                    let _ = tokio::task::spawn_blocking(move || accounts.remove(&forget)).await;
                }
                return Err(refuse(&link_problem(&error)));
            }
        };
        let known = account.rooms.iter().any(|(key, state)| {
            key == &found.room
                || state
                    .pointer("/profile/messaging_room_id")
                    .and_then(Value::as_str)
                    == Some(found.room.as_str())
        });
        if !known {
            account.rooms.insert(found.room.clone(), found.state);
            self.save(account).await?;
        }
        if let Some(source) = source {
            self.put_link(&login, source);
        }
        self.adopt(&login);
        self.start_live();
        self.labels_changed();
        (self.on_status)();
        Ok(added)
    }

    async fn save(&self, account: Account) -> Result<(), DotError> {
        let accounts = self.accounts.clone();
        tokio::task::spawn_blocking(move || accounts.insert(account))
            .await
            .unwrap_or(Err(AccountError::Keychain))
            .map_err(|_| bad(KEYCHAIN))
    }

    /// Serves `login` from its saved rooms, on the route it gets: `dot` for the primary
    /// account (the first one signed in), else its own. Its number is kept or given.
    fn adopt(&self, login: &str) {
        let primary_path = self.config.dir.join("primary-account.json");
        let saved = std::fs::read(&primary_path)
            .ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .and_then(|saved| saved.get("id").and_then(Value::as_str).map(String::from));
        let primary = match saved {
            Some(primary) => primary,
            None => {
                let _ = accounts::write_private(
                    &primary_path,
                    json!({ "id": login }).to_string().as_bytes(),
                );
                login.to_string()
            }
        };
        let route = route_of(login, Some(&primary));
        let rooms = self
            .accounts
            .account(login)
            .map(|account| account.rooms)
            .unwrap_or_default();
        let room = choose_room(&rooms);
        let saved = room
            .as_ref()
            .and_then(|room| rooms.get(room).cloned())
            .unwrap_or(Value::Null);
        self.forget_looks(&route);
        let mut state = lock(&self.state);
        let generation = state
            .convs
            .get(&route)
            .map_or(0, |conv| conv.generation + 1);
        state.convs.insert(
            route,
            Conv {
                login: login.into(),
                room,
                saved,
                good: None,
                check: None,
                checked_at: None,
                checking: false,
                generation,
                cache: None,
                typing: false,
                typing_until: Instant::now(),
                archive: None,
            },
        );
        let routes: Vec<String> = state.convs.keys().cloned().collect();
        state.numbers = account_numbers(&self.config.dir, &routes);
        state.loaded = true;
        state.failure = None;
    }

    fn links_path(&self) -> PathBuf {
        self.config.dir.join("links.json")
    }

    fn read_link_file(&self) -> Map<String, Value> {
        std::fs::read(self.links_path())
            .ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .and_then(|saved| match saved {
                Value::Object(saved) => Some(saved),
                _ => None,
            })
            .map(|saved| {
                saved
                    .into_iter()
                    .filter(|(_, link)| link.is_object())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// `Links.put`: `{source, linkedAt}` for the login. No tokens.
    fn put_link(&self, login: &str, source: &str) {
        let _held = lock(&self.kept_lock);
        let mut saved = self.read_link_file();
        saved.insert(
            login.into(),
            json!({"source": source, "linkedAt": self.accounts.now()}),
        );
        let _ = accounts::write_private(
            &self.links_path(),
            Value::Object(saved).to_string().as_bytes(),
        );
    }

    /// `Links.remove`.
    pub(super) fn drop_link(&self, login: &str) {
        let _held = lock(&self.kept_lock);
        let mut saved = self.read_link_file();
        if saved.remove(login).is_some() {
            let _ = accounts::write_private(
                &self.links_path(),
                Value::Object(saved).to_string().as_bytes(),
            );
        }
    }
}
