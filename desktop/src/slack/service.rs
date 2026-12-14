//! Slack's account actions in the core: connect, the thread list, one thread, the link the
//! composer window opens, and a send through the API. A port of Agent Hub's `SlackDirect`
//! (the actions half; the update feed is [`super::feed`]).
//!
//! The saved connection is read once, at launch, from the same Keychain item (or file)
//! Agent Hub wrote, and the live socket follows it. Connecting a new account replaces the
//! connection, restarts the socket and starts a new feed generation.

use std::sync::{Arc, Mutex};

use serde_json::{json, Map, Value};
use tokio::sync::OnceCell;

use super::api::Api;
use super::feed::Feed;
use super::store::{Connection, Store};
use super::wire::{self, SlackError};
use super::{Endpoints, Timing};
use crate::grok::transcript::py_truthy;

/// The connection in use, and the feed generation it started.
#[derive(Clone)]
struct Current {
    connection: Arc<Connection>,
    generation: u64,
}

pub struct Slack {
    api: Api,
    store: Arc<Store>,
    feed: Arc<Feed>,
    http: reqwest::Client,
    endpoints: Endpoints,
    timing: Timing,
    current: Mutex<Option<Current>>,
    loaded: OnceCell<()>,
}

impl Slack {
    pub fn new(
        api: Api,
        store: Store,
        feed: Arc<Feed>,
        http: reqwest::Client,
        endpoints: Endpoints,
        timing: Timing,
    ) -> Arc<Self> {
        Arc::new(Self {
            api,
            store: Arc::new(store),
            feed,
            http,
            endpoints,
            timing,
            current: Mutex::new(None),
            loaded: OnceCell::new(),
        })
    }

    /// Reads the saved connection and, when it has all five fields, starts following it
    /// (`SlackDirect.start`). Runs once; every action waits for it. Needs a Tokio runtime.
    pub async fn start(&self) {
        self.loaded
            .get_or_init(|| async {
                let store = self.store.clone();
                let saved = tokio::task::spawn_blocking(move || store.load())
                    .await
                    .ok()
                    .flatten();
                if let Some(connection) = saved {
                    self.use_connection(connection);
                }
            })
            .await;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Current>> {
        self.current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `use`: a new generation of the feed, and the live socket on `connection`.
    fn use_connection(&self, connection: Connection) {
        let mut current = self.lock();
        self.feed.restart(
            self.http.clone(),
            self.endpoints.clone(),
            self.timing,
            Some(connection.watch()),
        );
        *current = Some(Current {
            connection: Arc::new(connection),
            generation: self.feed.generation(),
        });
    }

    /// `selected`: the connection, or "connect first".
    fn selected(&self) -> Result<Current, SlackError> {
        self.lock()
            .clone()
            .ok_or_else(|| SlackError::conflict(wire::NOT_READY))
    }

    /// `{ready, live, workspace}`; the workspace is null when not connected.
    pub async fn status(&self) -> Value {
        self.start().await;
        let current = self.lock().clone();
        json!({
            "ready": current.is_some(),
            "live": self.feed.live(),
            "workspace": current.map_or(Value::Null, |current| current.connection.workspace()),
        })
    }

    /// `updates(after)`: the long poll.
    pub async fn updates(&self, after: u64) -> Value {
        self.start().await;
        self.feed.updates(after).await
    }

    async fn call(
        &self,
        token: &str,
        method: &str,
        fields: &[(&str, &str)],
        get: bool,
    ) -> Result<Value, SlackError> {
        self.api.call(token, method, fields, get).await
    }

    /// `connect`: the checks in Agent Hub's order, then the probes, then save and use.
    pub async fn connect(&self, body: &Map<String, Value>) -> Result<Value, SlackError> {
        self.start().await;
        let null = Value::Null;
        let field = |name: &str| body.get(name).unwrap_or(&null);
        let user = wire::user_token(field("userToken"))
            .ok_or_else(|| SlackError::new(400, wire::NEED_USER_TOKEN))?;
        let app = wire::app_token(field("appToken"))
            .ok_or_else(|| SlackError::new(400, wire::NEED_APP_TOKEN))?;
        let channel = wire::dm_id(field("conversation"))
            .ok_or_else(|| SlackError::new(400, wire::NEED_DM))?;
        let account = self.call(&user, "auth.test", &[], false).await?;
        let info = self
            .call(&user, "conversations.info", &[("channel", &channel)], false)
            .await?;
        // `.get('channel', {})` then `.get(...)`: a channel that is not an object raises.
        let empty = json!({});
        let info = match info.get("channel") {
            None => &empty,
            Some(found) if found.is_object() => found,
            Some(_) => return Err(SlackError::connector()),
        };
        if !py_truthy(info.get("is_im")) || info.get("id").and_then(Value::as_str) != Some(&channel)
        {
            return Err(SlackError::conflict(wire::NOT_ONE_TO_ONE));
        }
        self.call(
            &user,
            "conversations.history",
            &[("channel", &channel), ("limit", "1")],
            false,
        )
        .await?;
        // The app token's check; the address it returns is not used here.
        self.call(&app, "apps.connections.open", &[], false).await?;
        let identity = |name: &str| {
            account
                .get(name)
                .and_then(Value::as_str)
                .map(String::from)
                .ok_or_else(SlackError::connector)
        };
        let connection = Connection {
            actor: identity("user_id")?,
            team: identity("team_id")?,
            // `account.get('team', 'Slack')`: only a missing team is "Slack".
            workspace: account.get("team").cloned().unwrap_or(json!("Slack")),
            user,
            app,
            channel,
        };
        let store = self.store.clone();
        let saved = connection.clone();
        tokio::task::spawn_blocking(move || store.save(&saved))
            .await
            .map_err(|_| SlackError::connector())??;
        self.use_connection(connection);
        Ok(self.status().await)
    }

    /// `threads`: the DM's root messages, newest first as Slack lists them.
    pub async fn threads(&self, cursor: &str) -> Result<Value, SlackError> {
        self.start().await;
        let current = self.selected()?;
        let connection = &current.connection;
        let mut fields = vec![("channel", connection.channel.as_str()), ("limit", "30")];
        if !cursor.is_empty() {
            fields.push(("cursor", cursor));
        }
        let result = self
            .call(&connection.user, "conversations.history", &fields, false)
            .await?;
        Ok(wire::threads(&result, &connection.actor))
    }

    /// `thread`: the replies under `root`, optionally only those after `after`.
    pub async fn thread(&self, root: &str, cursor: &str, after: &str) -> Result<Value, SlackError> {
        self.start().await;
        let current = self.selected()?;
        let connection = &current.connection;
        let mut fields = vec![
            ("channel", connection.channel.as_str()),
            ("ts", root),
            ("limit", "50"),
        ];
        if !cursor.is_empty() {
            fields.push(("cursor", cursor));
        }
        if !after.is_empty() {
            fields.push(("oldest", after));
        }
        let result = self
            .call(&connection.user, "conversations.replies", &fields, false)
            .await?;
        Ok(wire::replies(&result, &connection.actor))
    }

    /// `composer`: where the shell's Slack window goes to write in the thread.
    pub async fn composer(&self, root: &str) -> Result<Value, SlackError> {
        self.start().await;
        let current = self.selected()?;
        let connection = &current.connection;
        let result = self
            .call(
                &connection.user,
                "chat.getPermalink",
                &[("channel", &connection.channel), ("message_ts", root)],
                true,
            )
            .await?;
        wire::composer(
            result.get("permalink"),
            result.get("channel"),
            &connection.channel,
            &connection.team,
            root,
        )
    }

    /// `send`: a reply in the thread through the API, which the window does not use (it
    /// sends through the composer window). The text is checked before the connection.
    pub async fn send(&self, root: &str, text: &Value) -> Result<Value, SlackError> {
        self.start().await;
        let text = wire::reply_text(text).ok_or_else(|| SlackError::new(400, wire::BAD_REPLY))?;
        let current = self.selected()?;
        let connection = &current.connection;
        let result = self
            .call(
                &connection.user,
                "chat.postMessage",
                &[
                    ("channel", &connection.channel),
                    ("thread_ts", root),
                    ("text", &text),
                    ("unfurl_links", "false"),
                    ("unfurl_media", "false"),
                ],
                false,
            )
            .await?;
        // `result.get('message', {})`: a message that is not an object raises.
        let item = match result.get("message") {
            None => None,
            Some(message) if message.is_object() => wire::row(message, &connection.actor),
            Some(_) => return Err(SlackError::connector()),
        };
        let item = item.ok_or_else(|| SlackError::conflict(wire::NO_CONFIRMATION))?;
        // Only if the connection is still the one that sent it.
        if let Some(id) = item.get("id").and_then(Value::as_str) {
            self.feed.publish(
                current.generation,
                json!({"thread": root, "incoming": false, "ts": id}),
            );
        }
        Ok(item)
    }
}

impl Drop for Slack {
    fn drop(&mut self) {
        self.feed.stop();
    }
}

#[cfg(test)]
pub mod testing {
    use super::*;
    use crate::dot::fake::{Fake, Reply, Seen};
    use std::time::Duration;

    pub fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    pub fn timing() -> Timing {
        Timing {
            start: Duration::from_secs(5),
            silence: Duration::from_secs(5),
            first_backoff: Duration::from_millis(20),
            most_backoff: Duration::from_millis(100),
            keepalive: Duration::from_millis(100),
        }
    }

    pub const USER: &str = "xoxp-111-aaa";
    pub const APP: &str = "xapp-1-BBB-222";
    pub const DM: &str = "D0123456789";

    pub fn saved() -> Connection {
        Connection {
            user: USER.into(),
            app: APP.into(),
            channel: DM.into(),
            actor: "U1".into(),
            team: "T1".into(),
            workspace: json!("Acme"),
        }
    }

    /// A service wired to a fake Slack: Web API at `/api/`, a socket address that is
    /// refused (so the watcher only backs off), a fast feed and a file store in a fresh
    /// folder. `saved` is written first when given.
    pub struct World {
        pub slack: Arc<Slack>,
        pub fake: Arc<Fake>,
        pub store_path: std::path::PathBuf,
    }

    pub fn world(
        saved: Option<Connection>,
        wait: Duration,
        handler: impl Fn(&Seen) -> Reply + Send + Sync + 'static,
    ) -> World {
        let fake = Arc::new(Fake::new(handler));
        let dir = std::env::temp_dir().join(format!(
            "clovy-slack-service-{}",
            crate::dot::accounts::random_hex(8)
        ));
        let store_path = dir.join("slack/connection.json");
        if let Some(saved) = &saved {
            crate::dot::accounts::write_private(
                &store_path,
                serde_json::to_string(&saved.to_json()).unwrap().as_bytes(),
            )
            .unwrap();
        }
        let http = crate::grok::wire::test_client();
        let slack = Slack::new(
            Api::at(
                http.clone(),
                &format!("{}/api/", fake.origin),
                Duration::from_secs(5),
            ),
            Store::file(store_path.clone()),
            Feed::new(wait),
            http,
            Endpoints {
                open: format!("{}/api/apps.connections.open", fake.origin),
                accept: |address| address.starts_with("ws://127.0.0.1:"),
            },
            timing(),
        );
        World {
            slack,
            fake,
            store_path,
        }
    }

    impl World {
        pub fn calls(&self, method: &str) -> Vec<Seen> {
            self.fake
                .seen()
                .into_iter()
                .filter(|seen| seen.path() == format!("/api/{method}"))
                .collect()
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            if let Some(dir) = self.store_path.parent().and_then(|dir| dir.parent()) {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use crate::dot::fake::{Reply, Seen};
    use std::time::Duration;

    fn form(seen: &Seen, key: &str) -> Option<String> {
        wire::query_values(&seen.body, key).into_iter().next()
    }

    /// A Slack that answers every method of a healthy workspace.
    fn healthy(seen: &Seen) -> Reply {
        match seen.path() {
            "/api/auth.test" => Reply::json(
                200,
                json!({"ok": true, "user_id": "U1", "team_id": "T1", "team": "Acme"}),
            ),
            "/api/conversations.info" => Reply::json(
                200,
                json!({"ok": true, "channel": {"id": DM, "is_im": true}}),
            ),
            "/api/conversations.history" => Reply::json(
                200,
                json!({"ok": true, "messages": [
                    {"ts": "1769767200.000001", "text": " Hello ", "user": "U1",
                     "reply_count": 2, "latest_reply": "1769767300.000001",
                     "assistant_app_thread": {"title": " Plan "}},
                    {"ts": "1769767201.000001", "thread_ts": "1769767200.000001", "text": "reply"},
                    "junk"],
                    "response_metadata": {"next_cursor": "NEXT"}}),
            ),
            "/api/conversations.replies" => Reply::json(
                200,
                json!({"ok": true, "messages": [
                    {"ts": "1769767200.000001", "text": "root"},
                    {"ts": "bad", "text": "dropped"}]}),
            ),
            "/api/chat.getPermalink" => Reply::json(
                200,
                json!({"ok": true, "channel": DM, "permalink":
                    format!("https://acme.slack.com/archives/{DM}/p1769767200000001?thread_ts=1769767200.000001&cid={DM}")}),
            ),
            "/api/chat.postMessage" => Reply::json(
                200,
                json!({"ok": true, "message": {"ts": "1769767400.000001", "text": "Sent", "user": "U1", "app_id": "A1"}}),
            ),
            "/api/apps.connections.open" => {
                Reply::json(200, json!({"ok": false, "error": "invalid_auth"}))
            }
            _ => Reply::json(404, json!({})),
        }
    }

    fn connect_body(conversation: &str) -> Map<String, Value> {
        let Value::Object(body) = json!({
            "userToken": format!(" {USER} "), "appToken": APP, "conversation": conversation,
        }) else {
            unreachable!()
        };
        body
    }

    #[test]
    fn not_connected_is_not_ready_everywhere_but_status_and_updates() {
        let world = world(None, Duration::from_millis(20), healthy);
        runtime().block_on(async {
            assert_eq!(
                world.slack.status().await,
                json!({"ready": false, "live": false, "workspace": null})
            );
            for result in [
                world.slack.threads("").await,
                world.slack.thread("1769767200.000001", "", "").await,
                world.slack.composer("1769767200.000001").await,
                world.slack.send("1769767200.000001", &json!("hi")).await,
            ] {
                assert_eq!(result, Err(SlackError::conflict(wire::NOT_READY)));
            }
            let polled = world.slack.updates(0).await;
            assert_eq!(polled["revision"], 0);
            assert_eq!(polled["events"], json!([]));
        });
        assert!(world.fake.seen().is_empty());
    }

    #[test]
    fn a_saved_connection_is_used_at_launch_without_saving_again() {
        let world = world(Some(saved()), Duration::from_millis(20), healthy);
        let before = std::fs::read(&world.store_path).unwrap();
        runtime().block_on(async {
            assert_eq!(
                world.slack.status().await,
                json!({"ready": true, "live": false, "workspace": "Acme"})
            );
            // `use` starts the feed with a reset.
            let polled = world.slack.updates(0).await;
            assert_eq!(polled["events"][0], json!({"reset": true}));
        });
        assert_eq!(std::fs::read(&world.store_path).unwrap(), before);
    }

    #[test]
    fn an_incomplete_saved_connection_reads_as_not_connected() {
        let mut half = saved();
        half.actor = String::new();
        let world = world(Some(half), Duration::from_millis(20), healthy);
        runtime().block_on(async {
            assert_eq!(world.slack.status().await["ready"], false);
        });
    }

    #[test]
    fn connect_checks_then_probes_then_saves_and_uses() {
        let world = world(None, Duration::from_millis(20), |seen| {
            if seen.path() == "/api/apps.connections.open" {
                return Reply::json(200, json!({"ok": true, "url": "wss://ignored.slack.com/x"}));
            }
            healthy(seen)
        });
        let status = runtime().block_on(async {
            let status = world
                .slack
                .connect(&connect_body(&format!(
                    "https://acme.slack.com/archives/{DM}/p1769767200000001"
                )))
                .await
                .unwrap();
            // The first event after connecting is the reset.
            let polled = world.slack.updates(0).await;
            assert_eq!(polled["events"][0], json!({"reset": true}));
            status
        });
        assert_eq!(
            status,
            json!({"ready": true, "live": false, "workspace": "Acme"})
        );
        // The order: user token calls, then the app token's.
        let order: Vec<String> = world
            .fake
            .seen()
            .iter()
            .map(|seen| seen.path().to_string())
            .take(4)
            .collect();
        assert_eq!(
            order,
            [
                "/api/auth.test",
                "/api/conversations.info",
                "/api/conversations.history",
                "/api/apps.connections.open"
            ]
        );
        let seen = world.fake.seen();
        assert_eq!(seen[0].header("authorization"), Some("Bearer xoxp-111-aaa"));
        assert_eq!(form(&seen[1], "channel").as_deref(), Some(DM));
        assert_eq!(form(&seen[2], "limit").as_deref(), Some("1"));
        assert_eq!(
            seen[3].header("authorization"),
            Some("Bearer xapp-1-BBB-222")
        );
        // Saved with the identity and workspace Slack gave.
        let on_disk: Value =
            serde_json::from_slice(&std::fs::read(&world.store_path).unwrap()).unwrap();
        assert_eq!(on_disk, saved().to_json());
    }

    #[test]
    fn the_workspace_is_the_team_as_given_and_slack_only_when_missing() {
        for (team, expected) in [
            (json!({"team": ""}), json!("")),
            (json!({"team": null}), json!(null)),
            (json!({}), json!("Slack")),
        ] {
            let world = world(None, Duration::from_millis(20), move |seen| {
                if seen.path() == "/api/auth.test" {
                    let mut body = json!({"ok": true, "user_id": "U1", "team_id": "T1"});
                    body.as_object_mut()
                        .unwrap()
                        .extend(team.as_object().unwrap().clone());
                    return Reply::json(200, body);
                }
                if seen.path() == "/api/apps.connections.open" {
                    return Reply::json(200, json!({"ok": true}));
                }
                healthy(seen)
            });
            let status = runtime()
                .block_on(world.slack.connect(&connect_body(DM)))
                .unwrap();
            assert_eq!(status["workspace"], expected);
        }
    }

    #[test]
    fn connect_refuses_in_agent_hubs_order_without_calling_slack() {
        let world = world(None, Duration::from_millis(20), healthy);
        let rt = runtime();
        let mut body = connect_body(DM);
        let expect = |body: &Map<String, Value>, text: &str| {
            assert_eq!(
                rt.block_on(world.slack.connect(body)),
                Err(SlackError::new(400, text))
            );
        };
        // Every field wrong: the user token is named first, then the app token, then the DM.
        let wrong = json!({"userToken": 5, "appToken": "x", "conversation": "C01234567890"});
        expect(wrong.as_object().unwrap(), wire::NEED_USER_TOKEN);
        body.insert("userToken".into(), json!("xoxp-"));
        expect(&body, wire::NEED_USER_TOKEN);
        body.insert("userToken".into(), json!(USER));
        body.insert("appToken".into(), json!("xoxb-1"));
        expect(&body, wire::NEED_APP_TOKEN);
        body.insert("appToken".into(), json!(APP));
        for bad in [
            json!("C0123456789"),
            json!("https://evil.com/archives/D0123456789"),
            json!(7),
        ] {
            body.insert("conversation".into(), bad);
            expect(&body, wire::NEED_DM);
        }
        assert!(world.fake.seen().is_empty());
        assert!(!world.store_path.exists());
    }

    #[test]
    fn connect_stops_at_the_first_slack_refusal_and_saves_nothing() {
        // A token Slack rejects: 409 with its text, and nothing after auth.test runs.
        let world = world(None, Duration::from_millis(20), |_| {
            Reply::json(200, json!({"ok": false, "error": "invalid_auth"}))
        });
        let error = runtime()
            .block_on(world.slack.connect(&connect_body(DM)))
            .unwrap_err();
        assert_eq!(
            error,
            SlackError::conflict("Slack rejected this token. Check which token you copied.")
        );
        assert_eq!(world.fake.seen().len(), 1);
        assert!(!world.store_path.exists());
        assert_eq!(runtime().block_on(world.slack.status())["ready"], false);
    }

    #[test]
    fn connect_refuses_a_dm_that_is_not_the_exact_one_to_one() {
        for info in [
            json!({"ok": true, "channel": {"id": DM, "is_im": false}}),
            json!({"ok": true, "channel": {"id": "D0000000000", "is_im": true}}),
            json!({"ok": true}),
        ] {
            let world = world(None, Duration::from_millis(20), move |seen| {
                if seen.path() == "/api/conversations.info" {
                    return Reply::json(200, info.clone());
                }
                healthy(seen)
            });
            assert_eq!(
                runtime().block_on(world.slack.connect(&connect_body(DM))),
                Err(SlackError::conflict(wire::NOT_ONE_TO_ONE))
            );
            assert_eq!(world.fake.seen().len(), 2);
        }
        // A channel that is not an object is an unexpected shape: 502.
        let world = world(None, Duration::from_millis(20), |seen| {
            if seen.path() == "/api/conversations.info" {
                return Reply::json(200, json!({"ok": true, "channel": "D0123456789"}));
            }
            healthy(seen)
        });
        assert_eq!(
            runtime().block_on(world.slack.connect(&connect_body(DM))),
            Err(SlackError::connector())
        );
    }

    #[test]
    fn connect_surfaces_each_probe_failure_with_its_text() {
        for (failing, answer, expected) in [
            (
                "/api/conversations.history",
                Reply::json(200, json!({"ok": false, "error": "missing_scope"})),
                SlackError::conflict(
                    "Install Clovy Instinct with the user permissions in the manifest.",
                ),
            ),
            (
                "/api/apps.connections.open",
                Reply::json(200, json!({"ok": false, "error": "invalid_auth"})),
                SlackError::conflict("Slack rejected this token. Check which token you copied."),
            ),
            (
                "/api/apps.connections.open",
                Reply::json(429, json!({})),
                SlackError::new(429, wire::LIMITED),
            ),
        ] {
            let world = world(None, Duration::from_millis(20), move |seen| {
                if seen.path() == failing {
                    return answer.clone();
                }
                healthy(seen)
            });
            assert_eq!(
                runtime().block_on(world.slack.connect(&connect_body(DM))),
                Err(expected)
            );
            assert!(!world.store_path.exists(), "{failing}");
        }
    }

    #[test]
    fn an_identity_slack_does_not_give_is_a_502() {
        let world = world(None, Duration::from_millis(20), |seen| {
            if seen.path() == "/api/auth.test" {
                return Reply::json(200, json!({"ok": true, "team": "Acme"}));
            }
            if seen.path() == "/api/apps.connections.open" {
                return Reply::json(200, json!({"ok": true}));
            }
            healthy(seen)
        });
        assert_eq!(
            runtime().block_on(world.slack.connect(&connect_body(DM))),
            Err(SlackError::connector())
        );
        assert!(!world.store_path.exists());
    }

    #[test]
    fn a_connection_that_cannot_be_saved_is_refused_and_not_used() {
        let world = world(None, Duration::from_millis(20), |seen| {
            if seen.path() == "/api/apps.connections.open" {
                return Reply::json(200, json!({"ok": true}));
            }
            healthy(seen)
        });
        // A file where the folder must be.
        let folder = world.store_path.parent().unwrap().to_path_buf();
        std::fs::create_dir_all(folder.parent().unwrap()).unwrap();
        std::fs::write(&folder, b"x").unwrap();
        assert_eq!(
            runtime().block_on(world.slack.connect(&connect_body(DM))),
            Err(SlackError::conflict(wire::FILE_SAVE))
        );
        assert_eq!(runtime().block_on(world.slack.status())["ready"], false);
    }

    #[test]
    fn the_thread_list_asks_once_and_keeps_roots_with_their_titles() {
        let world = world(Some(saved()), Duration::from_millis(20), healthy);
        let rt = runtime();
        let list = rt.block_on(world.slack.threads("")).unwrap();
        assert_eq!(
            list,
            json!({"threads": [{
                "id": "1769767200.000001", "text": "Hello", "self": true,
                "timestamp": "2026-01-30T10:00:00.000001+00:00", "appSent": false,
                "replies": 2, "lastReply": "1769767300.000001", "title": "Plan"}],
                "next": "NEXT"})
        );
        let calls = world.calls("conversations.history");
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].header("authorization"),
            Some("Bearer xoxp-111-aaa")
        );
        assert_eq!(calls[0].body, format!("channel={DM}&limit=30"));
        rt.block_on(world.slack.threads("abc=")).unwrap();
        assert_eq!(
            world.calls("conversations.history")[1].body,
            format!("channel={DM}&limit=30&cursor=abc%3D")
        );
    }

    #[test]
    fn a_thread_asks_for_its_root_and_only_newer_messages_when_told() {
        let world = world(Some(saved()), Duration::from_millis(20), healthy);
        let rt = runtime();
        let got = rt
            .block_on(world.slack.thread("1769767200.000001", "", ""))
            .unwrap();
        assert_eq!(got["messages"].as_array().unwrap().len(), 1);
        assert_eq!(got["next"], "");
        rt.block_on(
            world
                .slack
                .thread("1769767200.000001", "C1", "1769767250.000001"),
        )
        .unwrap();
        let calls = world.calls("conversations.replies");
        assert_eq!(
            calls[0].body,
            format!("channel={DM}&ts=1769767200.000001&limit=50")
        );
        assert_eq!(
            calls[1].body,
            format!(
                "channel={DM}&ts=1769767200.000001&limit=50&cursor=C1&oldest=1769767250.000001"
            )
        );
    }

    #[test]
    fn the_composer_link_comes_from_a_get_permalink_and_is_rewritten() {
        let world = world(Some(saved()), Duration::from_millis(20), healthy);
        let target = runtime()
            .block_on(world.slack.composer("1769767200.000001"))
            .unwrap();
        assert_eq!(
            target,
            json!({"url": format!("https://acme.slack.com/messages/{DM}/p1769767200000001?thread_ts=1769767200.000001"),
                   "team": "T1", "channel": DM, "root": "1769767200.000001"})
        );
        let call = &world.calls("chat.getPermalink")[0];
        assert_eq!(call.method, "GET");
        assert_eq!(
            call.target,
            format!("/api/chat.getPermalink?channel={DM}&message_ts=1769767200.000001")
        );
        // A link for another thread is refused.
        assert_eq!(
            runtime().block_on(world.slack.composer("1769767999.000001")),
            Err(SlackError::conflict(wire::BAD_LINK))
        );
    }

    #[test]
    fn a_send_posts_the_trimmed_text_and_publishes_the_thread() {
        let world = world(Some(saved()), Duration::from_millis(20), healthy);
        let rt = runtime();
        let sent = rt
            .block_on(
                world
                    .slack
                    .send("1769767200.000001", &json!("  Hello there \n")),
            )
            .unwrap();
        assert_eq!(sent["id"], "1769767400.000001");
        assert_eq!(sent["appSent"], true);
        let call = &world.calls("chat.postMessage")[0];
        assert_eq!(call.method, "POST");
        assert_eq!(
            call.body,
            format!(
                "channel={DM}&thread_ts=1769767200.000001&text=Hello+there&unfurl_links=false&unfurl_media=false"
            )
        );
        let polled = rt.block_on(world.slack.updates(0));
        assert_eq!(
            polled["events"].as_array().unwrap().last().unwrap(),
            &json!({"thread": "1769767200.000001", "incoming": false, "ts": "1769767400.000001"})
        );
    }

    #[test]
    fn a_send_is_checked_before_slack_and_before_the_connection() {
        let world = world(None, Duration::from_millis(20), healthy);
        let rt = runtime();
        for bad in [
            json!(""),
            json!("   "),
            json!(5),
            Value::Null,
            json!("a".repeat(10_001)),
        ] {
            assert_eq!(
                rt.block_on(world.slack.send("1769767200.000001", &bad)),
                Err(SlackError::new(400, wire::BAD_REPLY)),
                "{bad}"
            );
        }
        // Exactly 10,000 code points passes the text check, then meets the connection.
        assert_eq!(
            rt.block_on(
                world
                    .slack
                    .send("1769767200.000001", &json!("é".repeat(10_000)))
            ),
            Err(SlackError::conflict(wire::NOT_READY))
        );
        assert!(world.fake.seen().is_empty());
    }

    #[test]
    fn a_send_without_a_usable_message_is_not_confirmed() {
        for answer in [
            json!({"ok": true}),
            json!({"ok": true, "message": {"text": "no ts"}}),
        ] {
            let world = world(Some(saved()), Duration::from_millis(20), move |seen| {
                if seen.path() == "/api/chat.postMessage" {
                    return Reply::json(200, answer.clone());
                }
                healthy(seen)
            });
            let rt = runtime();
            assert_eq!(
                rt.block_on(world.slack.send("1769767200.000001", &json!("hi"))),
                Err(SlackError::conflict(wire::NO_CONFIRMATION))
            );
            // Nothing is published for it.
            let events = rt.block_on(world.slack.updates(0))["events"].clone();
            assert!(events
                .as_array()
                .unwrap()
                .iter()
                .all(|event| event.get("thread").is_none()));
        }
        let world = world(Some(saved()), Duration::from_millis(20), |seen| {
            if seen.path() == "/api/chat.postMessage" {
                return Reply::json(200, json!({"ok": true, "message": "oops"}));
            }
            healthy(seen)
        });
        assert_eq!(
            runtime().block_on(world.slack.send("1769767200.000001", &json!("hi"))),
            Err(SlackError::connector())
        );
    }

    #[test]
    fn a_send_that_finishes_after_a_new_connection_is_not_published() {
        // The slow answer holds the send while another account is connected.
        let release = Arc::new(std::sync::Barrier::new(2));
        let gate = release.clone();
        let world = world(Some(saved()), Duration::from_millis(20), move |seen| {
            if seen.path() == "/api/chat.postMessage" {
                gate.wait();
            }
            if seen.path() == "/api/apps.connections.open" {
                return Reply::json(200, json!({"ok": true}));
            }
            healthy(seen)
        });
        let rt = runtime();
        rt.block_on(async {
            let sending = {
                let slack = world.slack.clone();
                tokio::spawn(async move { slack.send("1769767200.000001", &json!("hi")).await })
            };
            tokio::time::sleep(Duration::from_millis(100)).await;
            world.slack.connect(&connect_body(DM)).await.unwrap();
            release.wait();
            sending.await.unwrap().unwrap();
            let events = world.slack.updates(0).await["events"].clone();
            assert!(
                events
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|event| event.get("incoming").is_none()),
                "{events}"
            );
        });
    }

    #[test]
    fn slack_errors_pass_through_with_their_status() {
        let world = world(
            Some(saved()),
            Duration::from_millis(20),
            |seen| match seen.path() {
                "/api/conversations.history" => Reply::json(429, json!({})),
                "/api/conversations.replies" => {
                    Reply::json(200, json!({"ok": false, "error": "thread_not_found"}))
                }
                _ => Reply::bytes(200, "text/html", b"<html>"),
            },
        );
        let rt = runtime();
        assert_eq!(
            rt.block_on(world.slack.threads("")),
            Err(SlackError::new(429, wire::LIMITED))
        );
        assert_eq!(
            rt.block_on(world.slack.thread("1769767200.000001", "", "")),
            Err(SlackError::conflict("Slack could not find that thread."))
        );
        assert_eq!(
            rt.block_on(world.slack.composer("1769767200.000001")),
            Err(SlackError::new(502, wire::UNREACHABLE))
        );
    }
}
