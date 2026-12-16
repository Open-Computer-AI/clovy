//! Sign-in (G14): the browser sign-in for the primary Grok account and for extra
//! accounts, reopening and cancelling it, signing out, and which sign-in is in use.
//!
//! Ports `agent-hub/grok_signin.py` (which ran `grokbot login` and `grokbot logout`) and
//! the extra-account sign-in in `agent-hub/grok_nuncio.py` and `bridge_worker.mjs`, with the
//! PKCE flow of grokbot-core 0.5.1 (`auth-pkce.js`, `auth-poll.js`, `auth-login.js`), MIT,
//! Copyright (c) 2026 Nuncio. Pairs are kept where grokbot kept them, in the same formats,
//! so nothing already signed in has to sign in again.

use base64::Engine;
use sha2::{Digest, Sha256};

use super::*;
use crate::grok::accounts::Pair;

const ATTEMPTS: u32 = 150;
const POLL_TIMEOUT: Duration = Duration::from_secs(15);
const FAILURES_IN_A_ROW: u32 = 3;
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
const SECURITY: &str = "/usr/bin/security";

const FAILED: &str = "Grok sign-in did not finish. Try again.";
const TIMED_OUT: &str = "The Grok sign-in page timed out. Start again.";
const NO_SIGN_OUT: &str = "Could not sign out of Grok. Try again.";
const NOT_LINKED: &str = "That Grok account is not linked.";
const NO_PAIR: &str = "Sign-in finished but the server returned no token pair.";
const NOT_IN_TIME: &str =
    "Sign-in was not completed in the browser in time. Run grokbot login again.";

/// One browser sign-in: what the window is shown, the page to reopen, and the poll.
struct Login {
    state: Map<String, Value>,
    link: Option<String>,
    since: Option<Instant>,
    /// Bumped whenever a sign-in starts or stops, so a stale poll changes nothing.
    turn: u64,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Default for Login {
    fn default() -> Self {
        Self {
            state: Self::idle(),
            link: None,
            since: None,
            turn: 0,
            task: None,
        }
    }
}

impl Login {
    fn idle() -> Map<String, Value> {
        let mut state = Map::new();
        state.insert("state".into(), json!("idle"));
        state
    }

    fn set(&mut self, state: Value) {
        self.state = state.as_object().cloned().unwrap_or_default();
    }

    fn is(&self, name: &str) -> bool {
        self.state.get("state").and_then(Value::as_str) == Some(name)
    }

    /// Ends the running sign-in, if any.
    fn stop(&mut self) {
        self.turn += 1;
        self.link = None;
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[derive(Default)]
pub struct Logins {
    primary: Login,
    extra: Login,
}

/// A fresh PKCE pair and request id: verifier, challenge, uuid.
fn pkce() -> (String, String, String) {
    let encode = |bytes: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let verifier = encode(&random_bytes(32));
    let challenge = encode(&Sha256::digest(verifier.as_bytes()));
    (verifier, challenge, uuid_v4())
}

/// `encodeURIComponent`-style query escaping as `URLSearchParams` writes it.
fn form(text: &str) -> String {
    reqwest::Url::parse_with_params("http://x/", &[("v", text)])
        .ok()
        .and_then(|url| url.query().map(|q| q.trim_start_matches("v=").to_string()))
        .unwrap_or_default()
}

/// Whether a reply is the device-policy refusal.
fn policy(status: u16, body: &[u8]) -> bool {
    status == 403
        && serde_json::from_slice::<Value>(body)
            .ok()
            .is_some_and(|body| {
                body.get("error").and_then(Value::as_str) == Some("sign_in_policy_violation")
            })
}

impl Grok {
    fn opener(&self) -> &'static str {
        if self.config.mac {
            "/usr/bin/open"
        } else {
            "xdg-open"
        }
    }

    fn open_page(&self, url: &str) {
        let run = self.config.run.clone();
        let opener = self.opener();
        let url = url.to_string();
        std::thread::spawn(move || {
            let _ = run.run(opener, &[&url], None, OPEN_TIMEOUT);
        });
    }

    /// The sign-in page for one request.
    fn login_url(&self, challenge: &str, uuid: &str) -> String {
        format!(
            "{}/loginDeepControl?challenge={}&uuid={}&mode=login&redirectTarget=cli",
            self.config.website.trim_end_matches('/'),
            form(challenge),
            form(uuid)
        )
    }

    /// `pollLoginResult`: waits for the person to finish on the page.
    async fn poll_login(&self, uuid: &str, verifier: &str) -> Result<Pair, String> {
        let url = format!(
            "{}/auth/poll?uuid={}&verifier={}",
            self.config.auth_base.trim_end_matches('/'),
            form(uuid),
            form(verifier)
        );
        let timing = &self.config.timing;
        let (mut failures, mut last) = (0, String::new());
        for attempt in 0..ATTEMPTS {
            let sent = self
                .wire
                .http()
                .get(&url)
                .header("content-type", "application/json")
                .timeout(POLL_TIMEOUT)
                .send()
                .await;
            match sent {
                Err(error) => {
                    failures += 1;
                    last = if error.is_timeout() {
                        "timeout".into()
                    } else {
                        "network error".into()
                    };
                }
                Ok(response) => {
                    let code = response.status().as_u16();
                    let ok = response.status().is_success();
                    let body = crate::grok::wire::read_body(response, 1 << 20)
                        .await
                        .unwrap_or_default();
                    if code == 404 {
                        failures = 0;
                    } else if policy(code, &body) {
                        return Err(AuthError::Policy.to_string());
                    } else if ok {
                        let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                        return Pair::from_json(&parsed).ok_or_else(|| NO_PAIR.to_string());
                    } else {
                        failures += 1;
                        last = format!("HTTP {code}");
                    }
                }
            }
            if failures >= FAILURES_IN_A_ROW {
                return Err(format!(
                    "Sign-in polling failed {FAILURES_IN_A_ROW} times in a row (last: {last})."
                ));
            }
            if attempt < ATTEMPTS - 1 {
                let delay = timing
                    .poll_first
                    .mul_f64(1.2f64.powi(attempt as i32))
                    .min(timing.poll_most);
                tokio::time::sleep(delay).await;
            }
        }
        Err(NOT_IN_TIME.into())
    }

    /// `loginWithBrowser`: the page, the poll, then the pair kept by `account`'s store.
    async fn browser_login(
        &self,
        account: &str,
        challenge_url: &str,
        uuid: &str,
        verifier: &str,
    ) -> Result<(), String> {
        self.open_page(challenge_url);
        let pair = self.poll_login(uuid, verifier).await?;
        let source = self
            .accounts
            .source(account)
            .ok_or_else(|| FAILED.to_string())?;
        source.save(pair).await.map_err(|_| FAILED.to_string())
    }

    fn changed(&self) {
        self.accounts.forget();
        (self.on_status)();
    }

    // The primary account (`grok_signin.py`).

    fn shown(login: &Login) -> Value {
        let mut state = login.state.clone();
        state.insert(
            "canReopen".into(),
            json!(login.is("pending") && login.link.is_some()),
        );
        Value::Object(state)
    }

    fn expire(&self, login: &mut Login) {
        let late = login
            .since
            .is_some_and(|since| since.elapsed() > self.config.timing.login_life);
        if login.is("pending") && late {
            login.stop();
            login.set(json!({"state": "failed", "detail": TIMED_OUT}));
        }
    }

    pub fn signin_start(self: &Arc<Self>) -> Value {
        let mut logins = lock(&self.logins);
        let login = &mut logins.primary;
        self.expire(login);
        if login.is("pending") {
            return Self::shown(login);
        }
        login.stop();
        let (verifier, challenge, uuid) = pkce();
        let url = self.login_url(&challenge, &uuid);
        login.since = Some(Instant::now());
        login.set(json!({"state": "pending"}));
        login.link = Some(url.clone());
        let turn = login.turn;
        let grok = self.clone();
        login.task = Some(tokio::spawn(async move {
            let done = grok
                .browser_login(DEFAULT_ACCOUNT, &url, &uuid, &verifier)
                .await;
            let linked = {
                let mut logins = lock(&grok.logins);
                let login = &mut logins.primary;
                if login.turn != turn {
                    return;
                }
                login.link = None;
                login.task = None;
                match done {
                    Ok(()) => login.set(json!({"state": "linked"})),
                    Err(_) => login.set(json!({"state": "failed", "detail": FAILED})),
                }
                login.is("linked")
            };
            if linked {
                grok.check();
                grok.changed();
            }
        }));
        Self::shown(login)
    }

    pub fn signin_status(&self) -> Value {
        let mut logins = lock(&self.logins);
        self.expire(&mut logins.primary);
        Self::shown(&logins.primary)
    }

    pub fn signin_reopen(&self) -> Value {
        let mut logins = lock(&self.logins);
        let login = &mut logins.primary;
        self.expire(login);
        if let (true, Some(link)) = (login.is("pending"), &login.link) {
            self.open_page(link);
        }
        Self::shown(login)
    }

    pub fn signin_cancel(&self) -> Value {
        let mut logins = lock(&self.logins);
        let login = &mut logins.primary;
        login.stop();
        login.state = Login::idle();
        Self::shown(login)
    }

    /// `sign_out`: removes grokbot's own sign-in; the Grok Bot app's stays, and
    /// `removed` false says so.
    pub async fn signin_sign_out(self: &Arc<Self>) -> Value {
        {
            let mut logins = lock(&self.logins);
            logins.primary.stop();
            logins.primary.state = Login::idle();
        }
        let removed = match self.accounts.source(DEFAULT_ACCOUNT) {
            Some(source) => source.remove().await,
            None => Err(AuthError::Keychain),
        };
        let Ok(removed) = removed else {
            return json!({"state": "failed", "canReopen": false, "detail": NO_SIGN_OUT});
        };
        self.check();
        self.changed();
        let mut shown = Self::shown(&lock(&self.logins).primary);
        shown["removed"] = json!(removed);
        shown
    }

    /// `account`: which sign-in grokbot would use, by names only (reading a secret can
    /// show a Keychain prompt).
    pub async fn signin_account(&self) -> Value {
        let home = self.config.home.clone();
        let app = home.join("Library/Application Support/Grok Bot/sand-secrets.json");
        if self.config.mac {
            let run = self.config.run.clone();
            let found = tokio::task::spawn_blocking(move || {
                run.run(
                    SECURITY,
                    &["find-generic-password", "-s", "grokbot-cli"],
                    None,
                    OPEN_TIMEOUT,
                )
            })
            .await;
            return match found {
                Ok(Ok(ran)) if ran.code == Some(0) => json!({"source": "cli"}),
                Ok(Ok(_)) => json!({"source": if app.is_file() { "app" } else { "none" }}),
                _ => json!({"source": "unknown"}),
            };
        }
        // Off macOS only Clovy's own sign-in counts: the Grok Bot app's token is sealed
        // with a key Clovy cannot read there. A file that holds no pair is no sign-in.
        if crate::grok::accounts::load_file(&home.join(".grokbot/credentials.json")).is_some() {
            return json!({"source": "cli"});
        }
        json!({"source": "none"})
    }

    pub fn signin_check(self: &Arc<Self>) -> Value {
        self.check();
        self.changed();
        json!({"ok": true})
    }

    // Extra accounts.

    fn extra_shown(&self) -> Value {
        let logins = lock(&self.logins);
        let mut state = logins.extra.state.clone();
        if state.is_empty() {
            state = Login::idle();
        }
        state.entry("canReopen").or_insert_with(|| json!(false));
        Value::Object(state)
    }

    /// `add_account_start`: a new account id and its browser sign-in.
    pub fn add_account_start(self: &Arc<Self>) -> Value {
        let account = format!("acct-{}", crate::dot::accounts::random_hex(6));
        let mut logins = lock(&self.logins);
        let login = &mut logins.extra;
        login.stop();
        let (verifier, challenge, uuid) = pkce();
        let url = self.login_url(&challenge, &uuid);
        login.link = Some(url.clone());
        login.set(json!({"state": "pending", "accountId": account, "canReopen": true}));
        let turn = login.turn;
        let grok = self.clone();
        let id = account.clone();
        login.task = Some(tokio::spawn(async move {
            let done = grok.browser_login(&id, &url, &uuid, &verifier).await;
            if done.is_ok() {
                grok.keep_extra(&id);
            }
            {
                let mut logins = lock(&grok.logins);
                let login = &mut logins.extra;
                if login.turn != turn {
                    return;
                }
                login.link = None;
                login.task = None;
                match &done {
                    Ok(()) => {
                        login.set(json!({"state": "linked", "accountId": id, "canReopen": false}))
                    }
                    Err(detail) => login.set(json!({"state": "failed", "accountId": id,
                                                   "canReopen": false, "detail": detail})),
                }
            }
            if done.is_ok() {
                grok.check();
                grok.changed();
            }
        }));
        Value::Object(login.state.clone())
    }

    /// Adds a newly signed-in account to `accounts.json` as `Account <n+2>`.
    fn keep_extra(&self, id: &str) {
        let mut extras = load_extras(&self.config.accounts_path);
        if !extras.iter().any(|extra| extra.id == id) {
            let label = format!("Account {}", extras.len() + 2);
            extras.push(Extra {
                id: id.into(),
                label,
            });
            self.save_extras(&extras);
        }
        lock(&self.state).extras = extras;
    }

    fn save_extras(&self, extras: &[Extra]) {
        let rows: Vec<Value> = extras
            .iter()
            .map(|extra| json!({"id": extra.id, "label": extra.label}))
            .collect();
        if let Ok(text) = serde_json::to_string_pretty(&rows) {
            let _ = write_private(&self.config.accounts_path, text.as_bytes());
        }
    }

    pub fn add_account_status(&self) -> Value {
        self.extra_shown()
    }

    pub fn add_account_open(&self) -> Value {
        let link = lock(&self.logins).extra.link.clone();
        if let Some(link) = link {
            self.open_page(&link);
        }
        self.extra_shown()
    }

    pub fn add_account_cancel(&self) -> Value {
        let mut logins = lock(&self.logins);
        logins.extra.stop();
        logins
            .extra
            .set(json!({"state": "idle", "canReopen": false}));
        json!({"state": "idle", "canReopen": false})
    }

    /// `remove_account`: forgets an extra account and deletes its sign-in.
    pub async fn remove_account(self: &Arc<Self>, id: &str) -> Result<Value, GrokError> {
        let mut extras = load_extras(&self.config.accounts_path);
        let before = extras.len();
        extras.retain(|extra| extra.id != id);
        if extras.len() == before {
            return Err(refused(NOT_LINKED));
        }
        self.save_extras(&extras);
        {
            let mut state = lock(&self.state);
            state.extras = extras;
            state.account_ready.remove(id);
        }
        {
            let mut logins = lock(&self.logins);
            if logins.extra.state.get("accountId").and_then(Value::as_str) == Some(id) {
                logins.extra.stop();
            }
        }
        self.gateways.lock().await.remove(id);
        if let Some(source) = self.accounts.source(id) {
            let _ = source.remove().await;
        }
        self.check();
        self.changed();
        Ok(json!({"removed": true, "id": id}))
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use crate::dot::fake::{Reply, Seen};
    use std::collections::VecDeque;

    type Script = Arc<Mutex<VecDeque<Reply>>>;

    /// Grok's backend with a scripted `/auth/poll`: 404 (not yet) once the script ends.
    fn backend(script: Script) -> impl Fn(&Seen) -> Reply + Send + Sync {
        move |seen| {
            if seen.path() == "/auth/poll" {
                return script
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| Reply::json(404, json!({})));
            }
            match method(seen) {
                "ListGrokBotAgents" => agents(&[(MAIN, "Grok Bot")]),
                "WatchGrokBotTranscripts" => hold(),
                _ => Reply::json(200, json!({})),
            }
        }
    }

    fn script(replies: Vec<Reply>) -> Script {
        Arc::new(Mutex::new(replies.into()))
    }

    fn linked() -> Reply {
        Reply::json(
            200,
            json!({"accessToken": access("default"), "refreshToken": "r2"}),
        )
    }

    fn opened(world: &World) -> Vec<String> {
        world
            .programs
            .lines()
            .into_iter()
            .filter(|line| line[0] == "/usr/bin/open" || line[0] == "xdg-open")
            .map(|line| line[1].clone())
            .collect()
    }

    #[test]
    fn a_linux_sign_in_opens_the_page_and_keeps_the_pair() {
        let world = world_with(&[], false, backend(script(vec![linked()])), |config| {
            config.mac = false;
        });
        let rt = runtime();
        let grok = world.grok.clone();
        let _guard = rt.enter();
        assert_eq!(
            grok.signin_start(),
            json!({"state": "pending", "canReopen": true})
        );
        eventually(&rt, || !opened(&world).is_empty());
        let opener = world.programs.lines()[0][0].clone();
        assert_eq!(opener, "xdg-open");
        assert!(opened(&world)[0].contains("/loginDeepControl?"));
        wait_for(&rt, || grok.signin_status(), "linked");
        assert_eq!(
            world.primary.pair.lock().unwrap().clone().unwrap().refresh,
            "r2"
        );

        // Another account signs in the same way.
        let extra = world_with(&[], true, backend(script(vec![linked()])), |config| {
            config.mac = false;
        });
        let started = extra.grok.add_account_start();
        assert_eq!(started["state"], json!("pending"));
        let done = wait_for(&rt, || extra.grok.add_account_status(), "linked");
        assert_eq!(done["accountId"], started["accountId"]);
        let kept = std::fs::read_to_string(extra.dir.join("accounts.json")).unwrap();
        assert!(kept.contains(started["accountId"].as_str().unwrap()));
    }

    fn wait_for(rt: &tokio::runtime::Runtime, read: impl Fn() -> Value, state: &str) -> Value {
        eventually(rt, || read()["state"] == json!(state));
        read()
    }

    #[test]
    fn a_browser_sign_in_keeps_the_pair_grokbot_reads() {
        let polls = script(vec![
            Reply::json(404, json!({})),
            Reply::json(500, json!({})),
            linked(),
        ]);
        let world = world(&[], false, backend(polls));
        let rt = runtime();
        let grok = world.grok.clone();
        let _guard = rt.enter();
        let started = grok.signin_start();
        assert_eq!(started, json!({"state": "pending", "canReopen": true}));
        // A second start while one is pending shows the same sign-in.
        assert_eq!(grok.signin_start(), started);
        eventually(&rt, || !opened(&world).is_empty());
        let page = opened(&world);
        let url = reqwest::Url::parse(&page[0]).unwrap();
        assert_eq!(url.origin().ascii_serialization(), "https://cursor.example");
        assert_eq!(url.path(), "/loginDeepControl");
        let query: HashMap<String, String> = url.query_pairs().into_owned().collect();
        assert_eq!(query["mode"], "login");
        assert_eq!(query["redirectTarget"], "cli");
        let done = wait_for(&rt, || grok.signin_status(), "linked");
        assert_eq!(done, json!({"state": "linked", "canReopen": false}));
        let pair = world.primary.pair.lock().unwrap().clone().unwrap();
        assert_eq!(pair.refresh, "r2");
        // The poll proves the browser's page was this one.
        let poll = world
            .fake
            .seen()
            .into_iter()
            .find(|s| s.path() == "/auth/poll")
            .unwrap();
        let asked: HashMap<String, String> =
            reqwest::Url::parse(&format!("http://x{}", poll.target))
                .unwrap()
                .query_pairs()
                .into_owned()
                .collect();
        use base64::Engine;
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(asked["verifier"].as_bytes()));
        assert_eq!(challenge, query["challenge"]);
        assert_eq!(asked["uuid"], query["uuid"]);
        eventually(&rt, || grok.roster().len() == 1);

        let out = rt.block_on(grok.signin_sign_out());
        assert_eq!(
            out,
            json!({"state": "idle", "canReopen": false, "removed": true})
        );
        assert!(world.primary.pair.lock().unwrap().is_none());
    }

    #[test]
    fn a_sign_in_can_be_reopened_cancelled_or_left_to_expire() {
        let world = world_with(&[], false, backend(script(Vec::new())), |config| {
            config.timing.login_life = Duration::from_millis(200);
        });
        let rt = runtime();
        let grok = world.grok.clone();
        let _guard = rt.enter();
        grok.signin_start();
        eventually(&rt, || opened(&world).len() == 1);
        assert_eq!(grok.signin_reopen()["state"], json!("pending"));
        eventually(&rt, || opened(&world).len() == 2);
        assert_eq!(opened(&world)[0], opened(&world)[1]);
        assert_eq!(
            grok.signin_cancel(),
            json!({"state": "idle", "canReopen": false})
        );
        grok.signin_start();
        let late = wait_for(&rt, || grok.signin_status(), "failed");
        assert_eq!(
            late,
            json!({"state": "failed", "detail": TIMED_OUT, "canReopen": false})
        );
    }

    #[test]
    fn a_refused_or_failing_sign_in_says_so() {
        let polls = script(vec![Reply::json(
            403,
            json!({"error": "sign_in_policy_violation"}),
        )]);
        let world = world(&[], false, backend(polls.clone()));
        let rt = runtime();
        let grok = world.grok.clone();
        let _guard = rt.enter();
        grok.signin_start();
        let failed = wait_for(&rt, || grok.signin_status(), "failed");
        assert_eq!(failed["detail"], json!(FAILED));

        // An extra account shows why.
        polls.lock().unwrap().push_back(Reply::json(
            403,
            json!({"error": "sign_in_policy_violation"}),
        ));
        let started = grok.add_account_start();
        assert_eq!(started["state"], json!("pending"));
        let failed = wait_for(&rt, || grok.add_account_status(), "failed");
        assert_eq!(failed["detail"], json!(AuthError::Policy.to_string()));
        assert_eq!(failed["accountId"], started["accountId"]);
        let errors = vec![Reply::json(500, json!({})); 3];
        polls.lock().unwrap().extend(errors);
        grok.add_account_start();
        let failed = wait_for(&rt, || grok.add_account_status(), "failed");
        assert_eq!(
            failed["detail"],
            json!("Sign-in polling failed 3 times in a row (last: HTTP 500).")
        );
    }

    #[test]
    fn an_extra_account_is_added_listed_and_removed() {
        let world = world(&[], true, backend(script(vec![linked()])));
        let rt = runtime();
        let grok = world.grok.clone();
        let _guard = rt.enter();
        probe(&rt, &grok);
        assert_eq!(
            grok.add_account_status(),
            json!({"state": "idle", "canReopen": false})
        );
        let started = grok.add_account_start();
        let id = started["accountId"].as_str().unwrap().to_string();
        assert!(crate::grok::accounts::valid_account(&id));
        let done = wait_for(&rt, || grok.add_account_status(), "linked");
        assert_eq!(
            done,
            json!({"state": "linked", "accountId": id, "canReopen": false})
        );
        let listed: Value = serde_json::from_str(
            &std::fs::read_to_string(world.dir.join("accounts.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(listed, json!([{"id": id, "label": "Account 2"}]));
        assert_eq!(
            grok.add_account_cancel(),
            json!({"state": "idle", "canReopen": false})
        );
        let removed = rt.block_on(grok.remove_account(&id)).unwrap();
        assert_eq!(removed, json!({"removed": true, "id": id}));
        let listed = std::fs::read_to_string(world.dir.join("accounts.json")).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&listed).unwrap(), json!([]));
        let again = rt.block_on(grok.remove_account(&id)).unwrap_err();
        assert_eq!(again.0, NOT_LINKED);
    }

    #[test]
    fn the_sign_in_in_use_is_named_without_reading_it() {
        let world = world(&[], true, backend(script(Vec::new())));
        let rt = runtime();
        assert_eq!(
            rt.block_on(world.grok.signin_account()),
            json!({"source": "cli"})
        );
        assert_eq!(
            world.programs.lines()[0],
            [
                "/usr/bin/security",
                "find-generic-password",
                "-s",
                "grokbot-cli"
            ]
        );
        lock(&world.programs.codes).insert(SECURITY.into(), 44);
        assert_eq!(
            rt.block_on(world.grok.signin_account()),
            json!({"source": "none"})
        );
        let app = world.dir.join("home/Library/Application Support/Grok Bot");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("sand-secrets.json"), "{}").unwrap();
        assert_eq!(
            rt.block_on(world.grok.signin_account()),
            json!({"source": "app"})
        );

        let linux = world_with(&[], true, backend(script(Vec::new())), |config| {
            config.mac = false;
        });
        assert_eq!(
            rt.block_on(linux.grok.signin_account()),
            json!({"source": "none"})
        );
        // Off macOS the Grok Bot app's sealed token cannot be read, so its login is no
        // login Clovy can use, and saying "found" would only send people in circles.
        let app = linux.dir.join("home/.config/Grok Bot");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("sand-secrets.json"), "{}").unwrap();
        assert_eq!(
            rt.block_on(linux.grok.signin_account()),
            json!({"source": "none"})
        );
        let cli = linux.dir.join("home/.grokbot");
        std::fs::create_dir_all(&cli).unwrap();
        // A file that holds no pair would read as signed in while every request fails.
        std::fs::write(cli.join("credentials.json"), "{}").unwrap();
        assert_eq!(
            rt.block_on(linux.grok.signin_account()),
            json!({"source": "none"})
        );
        std::fs::write(
            cli.join("credentials.json"),
            r#"{"accessToken":"a","refreshToken":"r"}"#,
        )
        .unwrap();
        assert_eq!(
            rt.block_on(linux.grok.signin_account()),
            json!({"source": "cli"})
        );
    }
}
