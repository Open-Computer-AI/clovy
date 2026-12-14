//! The update feed the window long-polls (`GET /api/slack/updates`), and the in-process
//! watcher that fills it from the live socket. A port of the feed half of Agent Hub's
//! `SlackDirect`: a revision that counts every published event, the last 120 events, and a
//! wait of up to 20 seconds for something new.
//!
//! The watcher runs [`super::run`] inside the core and turns its lines the way Agent Hub's
//! watch loop did: `{"live": ...}` lines set `live` and are published as they are, and the
//! last line Slack's rejection leaves, `{"live":false,"authError":true}`, is published as
//! `{"live": false}` and ends the watch until the next connect or launch.
//!
//! Every event belongs to a *generation*: connecting a Slack account starts a new one, and
//! anything an older watcher or a slow send still reports is dropped.

use std::collections::VecDeque;
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_util::future::join;
use serde_json::{json, Value};
use tokio::sync::{mpsc, Notify};
use tokio::task::AbortHandle;
use tokio::time::Instant;

use super::{run, Endpoints, Timing, Watch};
use crate::grok::transcript::py_truthy;

/// How long one poll waits for news.
pub const WAIT: Duration = Duration::from_secs(20);
/// How many events are kept for a window that fell behind.
pub const KEPT: usize = 120;

struct State {
    revision: u64,
    events: VecDeque<(u64, Value)>,
    live: bool,
    stopped: bool,
    generation: u64,
    watcher: Option<AbortHandle>,
}

pub struct Feed {
    state: Mutex<State>,
    wake: Notify,
    wait: Duration,
}

impl Feed {
    /// A feed whose polls wait `wait` (`WAIT` in the app; short in tests).
    pub fn new(wait: Duration) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                revision: 0,
                events: VecDeque::new(),
                live: false,
                stopped: false,
                generation: 0,
                watcher: None,
            }),
            wake: Notify::new(),
            wait,
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn publish_in(&self, state: &mut State, event: Value) {
        state.revision += 1;
        let revision = state.revision;
        state.events.push_back((revision, event));
        while state.events.len() > KEPT {
            state.events.pop_front();
        }
        self.wake.notify_waiters();
    }

    /// Whether the socket is up.
    pub fn live(&self) -> bool {
        self.lock().live
    }

    #[cfg(test)]
    pub fn revision(&self) -> u64 {
        self.lock().revision
    }

    /// The generation events must carry to be kept.
    pub fn generation(&self) -> u64 {
        self.lock().generation
    }

    /// Starts a new generation (`use`): the old watcher is stopped, `live` is false, the
    /// buffer is empty and `{"reset": true}` is the first event. The revision goes on.
    pub fn reset(&self) -> u64 {
        let mut state = self.lock();
        if let Some(old) = state.watcher.take() {
            old.abort();
        }
        state.generation += 1;
        state.live = false;
        state.events.clear();
        self.publish_in(&mut state, json!({"reset": true}));
        state.generation
    }

    /// Publishes `event` if `generation` is still the current one; whether it was kept.
    pub fn publish(&self, generation: u64, event: Value) -> bool {
        let mut state = self.lock();
        if state.stopped || state.generation != generation {
            return false;
        }
        self.publish_in(&mut state, event);
        true
    }

    /// One line of the live socket, as Agent Hub's watch loop took it.
    pub fn apply(&self, generation: u64, line: Value) {
        let Some(event) = line.as_object() else {
            return;
        };
        let mut state = self.lock();
        if state.stopped || state.generation != generation {
            return;
        }
        if py_truthy(event.get("authError")) {
            state.live = false;
            self.publish_in(&mut state, json!({"live": false}));
            return;
        }
        if let Some(live) = event.get("live") {
            state.live = py_truthy(Some(live));
        }
        self.publish_in(&mut state, line);
    }

    /// A new generation, following `watch` over the live socket when there is one. Needs a
    /// running Tokio runtime.
    pub fn restart(
        self: &Arc<Self>,
        http: reqwest::Client,
        endpoints: Endpoints,
        timing: Timing,
        watch: Option<Watch>,
    ) {
        let generation = self.reset();
        let Some(watch) = watch else {
            return;
        };
        let feed = self.clone();
        let (tx, mut rx) = mpsc::channel::<Value>(32);
        let task = tokio::spawn(async move {
            let runner = run(http, endpoints, timing, watch, tx);
            let pump = async {
                while let Some(line) = rx.recv().await {
                    feed.apply(generation, line);
                }
            };
            join(runner, pump).await;
        });
        let mut state = self.lock();
        if state.generation == generation && !state.stopped {
            state.watcher = Some(task.abort_handle());
        } else {
            task.abort();
        }
    }

    /// Ends the feed: the watcher stops and every poll returns at once.
    pub fn stop(&self) {
        let mut state = self.lock();
        state.stopped = true;
        if let Some(old) = state.watcher.take() {
            old.abort();
        }
        self.wake.notify_waiters();
    }

    /// The answer to a poll that has nothing to wait for.
    pub fn snapshot(&self, after: u64) -> Value {
        let state = self.lock();
        let first = state.events.front().map(|(revision, _)| *revision);
        let missed =
            after > state.revision || first.is_some_and(|first| after != 0 && after + 1 < first);
        let events: Vec<&Value> = state
            .events
            .iter()
            .filter(|(revision, _)| missed || *revision > after)
            .map(|(_, event)| event)
            .collect();
        json!({"revision": state.revision, "live": state.live, "missed": missed, "events": events})
    }

    /// `updates(after)`: waits up to the poll time for the revision to differ from `after`.
    pub async fn updates(&self, after: u64) -> Value {
        let deadline = Instant::now() + self.wait;
        loop {
            let mut notified = pin!(self.wake.notified());
            notified.as_mut().enable();
            {
                let state = self.lock();
                if state.revision != after || state.stopped {
                    break;
                }
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                break;
            }
        }
        self.snapshot(after)
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(old) = state.watcher.take() {
            old.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dot::fake::{Fake, Reply};
    use crate::slack::fake::FakeSocket;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn events(feed: &Feed) -> Vec<Value> {
        feed.snapshot(0)["events"].as_array().unwrap().clone()
    }

    fn with_events(count: u64) -> (Arc<Feed>, u64) {
        let feed = Feed::new(Duration::from_millis(50));
        let generation = feed.generation();
        for n in 1..=count {
            assert!(feed.publish(generation, json!({"n": n})));
        }
        (feed, generation)
    }

    #[test]
    fn a_new_feed_is_at_revision_zero_and_times_out_empty() {
        runtime().block_on(async {
            let feed = Feed::new(Duration::from_millis(50));
            let started = std::time::Instant::now();
            assert_eq!(
                feed.updates(0).await,
                json!({"revision": 0, "live": false, "missed": false, "events": []})
            );
            assert!(started.elapsed() >= Duration::from_millis(45));
            assert_eq!(WAIT, Duration::from_secs(20));
            assert_eq!(KEPT, 120);
        });
    }

    #[test]
    fn a_poll_returns_the_events_after_its_revision() {
        runtime().block_on(async {
            let (feed, _) = with_events(5);
            let got = feed.updates(2).await;
            assert_eq!(got["revision"], 5);
            assert_eq!(got["missed"], false);
            assert_eq!(got["events"], json!([{"n": 3}, {"n": 4}, {"n": 5}]));
            // At the latest revision nothing is new: it waits, then answers with no events.
            let got = feed.updates(5).await;
            assert_eq!(
                (got["revision"].clone(), got["events"].clone()),
                (json!(5), json!([]))
            );
            // From the start, every kept event.
            assert_eq!(feed.updates(0).await["events"].as_array().unwrap().len(), 5);
        });
    }

    #[test]
    fn a_waiting_poll_wakes_when_something_is_published() {
        runtime().block_on(async {
            let feed = Feed::new(Duration::from_secs(30));
            let generation = feed.generation();
            let waiting = {
                let feed = feed.clone();
                tokio::spawn(async move { feed.updates(0).await })
            };
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(!waiting.is_finished());
            feed.publish(
                generation,
                json!({"thread": "t", "ts": "x", "incoming": true}),
            );
            let got = tokio::time::timeout(Duration::from_secs(5), waiting)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(got["revision"], 1);
            assert_eq!(
                got["events"],
                json!([{"thread": "t", "ts": "x", "incoming": true}])
            );
        });
    }

    #[test]
    fn a_window_ahead_of_the_feed_is_told_it_missed_events() {
        // After a launch the revision starts again at 0 while the window may remember more.
        let (feed, _) = with_events(3);
        let got = feed.snapshot(99);
        assert_eq!(got["missed"], true);
        assert_eq!(got["events"].as_array().unwrap().len(), 3);
        assert_eq!(feed.snapshot(3)["missed"], false);
    }

    #[test]
    fn only_the_last_120_events_are_kept_and_a_gap_is_missed() {
        let (feed, _) = with_events(130);
        assert_eq!(events(&feed).len(), 120);
        assert_eq!(events(&feed)[0], json!({"n": 11}));
        // Revision 10 is just before the first kept (11): nothing is missing.
        let got = feed.snapshot(10);
        assert_eq!(got["missed"], false);
        assert_eq!(got["events"].as_array().unwrap().len(), 120);
        // Revision 9 lost event 10; 5 lost more; both get everything and `missed`.
        for after in [9, 5, 1] {
            let got = feed.snapshot(after);
            assert_eq!(got["missed"], true, "after {after}");
            assert_eq!(got["events"].as_array().unwrap().len(), 120);
        }
        // A window that has seen nothing (0) is never "missed", whatever was dropped.
        let got = feed.snapshot(0);
        assert_eq!(got["missed"], false);
        assert_eq!(got["events"].as_array().unwrap().len(), 120);
        assert_eq!(got["revision"], 130);
        // Caught up, with the buffer full: nothing new, nothing missed.
        let got = feed.snapshot(130);
        assert_eq!(
            (got["missed"].clone(), got["events"].clone()),
            (json!(false), json!([]))
        );
    }

    #[test]
    fn reset_starts_a_generation_with_a_clean_buffer() {
        let (feed, old) = with_events(4);
        feed.apply(old, json!({"live": true, "reset": true}));
        assert!(feed.live());
        let generation = feed.reset();
        assert_eq!(generation, old + 1);
        assert!(!feed.live());
        assert_eq!(events(&feed), [json!({"reset": true})]);
        // The revision goes on, so a window polling `after=5` hears about the reset.
        assert_eq!(feed.revision(), 6);
        let got = feed.snapshot(5);
        assert_eq!(
            (got["missed"].clone(), got["events"].clone()),
            (json!(false), json!([{"reset": true}]))
        );
        // An older generation's events, and a send that finished late, are dropped.
        assert!(!feed.publish(old, json!({"thread": "t"})));
        feed.apply(old, json!({"live": true}));
        assert!(!feed.live());
        assert_eq!(feed.revision(), 6);
        assert!(feed.publish(generation, json!({"thread": "t"})));
        assert_eq!(feed.revision(), 7);
    }

    #[test]
    fn socket_lines_are_published_and_set_live() {
        let feed = Feed::new(Duration::from_millis(10));
        let generation = feed.reset();
        feed.apply(generation, json!({"live": true, "reset": true}));
        assert!(feed.live());
        let message = json!({"thread": "1.000001", "ts": "1.000001", "incoming": true});
        feed.apply(generation, message.clone());
        assert!(feed.live(), "a message does not touch live");
        feed.apply(generation, json!({"live": false}));
        assert!(!feed.live());
        feed.apply(generation, json!({"live": 1}));
        assert!(feed.live());
        feed.apply(generation, json!({"live": ""}));
        assert!(!feed.live());
        // Lines that are not objects are skipped.
        feed.apply(generation, json!("x"));
        feed.apply(generation, json!(null));
        assert_eq!(
            events(&feed),
            [
                json!({"reset": true}),
                json!({"live": true, "reset": true}),
                message,
                json!({"live": false}),
                json!({"live": 1}),
                json!({"live": ""}),
            ]
        );
    }

    #[test]
    fn a_rejected_token_is_published_as_a_plain_live_false() {
        let feed = Feed::new(Duration::from_millis(10));
        let generation = feed.reset();
        feed.apply(generation, json!({"live": true, "reset": true}));
        feed.apply(generation, json!({"live": false, "authError": true}));
        assert!(!feed.live());
        let list = events(&feed);
        assert_eq!(list.last().unwrap(), &json!({"live": false}));
        assert!(list.iter().all(|event| event.get("authError").is_none()));
    }

    #[test]
    fn stopping_ends_every_poll_and_every_publish() {
        runtime().block_on(async {
            let feed = Feed::new(Duration::from_secs(30));
            let generation = feed.generation();
            let waiting = {
                let feed = feed.clone();
                tokio::spawn(async move { feed.updates(0).await })
            };
            tokio::time::sleep(Duration::from_millis(30)).await;
            feed.stop();
            let got = tokio::time::timeout(Duration::from_secs(5), waiting)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(got["revision"], 0);
            // After stop a poll answers at once, and nothing more is published.
            let started = std::time::Instant::now();
            feed.updates(0).await;
            assert!(started.elapsed() < Duration::from_secs(5));
            assert!(!feed.publish(generation, json!({"x": 1})));
        });
    }

    // The watcher, against a fake Slack and a fake socket.

    fn fast() -> Timing {
        Timing {
            start: Duration::from_secs(5),
            silence: Duration::from_secs(5),
            first_backoff: Duration::from_millis(20),
            most_backoff: Duration::from_millis(100),
            keepalive: Duration::from_millis(100),
        }
    }

    fn endpoints(fake: &Fake) -> Endpoints {
        Endpoints {
            open: format!("{}/api/apps.connections.open", fake.origin),
            accept: |address| address.starts_with("ws://127.0.0.1:"),
        }
    }

    fn watch(channel: &str) -> Watch {
        Watch {
            app: "xapp-test".into(),
            channel: channel.into(),
            team: "T1".into(),
            actor: "U1".into(),
        }
    }

    fn message(channel: &str, ts: &str) -> Value {
        json!({"type": "events_api", "envelope_id": "e-1",
               "payload": {"team_id": "T1", "event": {"type": "message", "channel": channel,
                                                      "user": "U2", "ts": ts}}})
    }

    fn open(url: String) -> Fake {
        Fake::new(move |_| Reply::json(200, json!({"ok": true, "url": url})))
    }

    async fn eventually(check: impl Fn() -> bool, what: &str) {
        for _ in 0..500 {
            if check() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never happened: {what}");
    }

    fn start(feed: &Arc<Feed>, api: &Fake, channel: &str) {
        feed.restart(
            crate::grok::wire::test_client(),
            endpoints(api),
            fast(),
            Some(watch(channel)),
        );
    }

    #[test]
    fn the_watcher_publishes_reset_hello_and_messages_in_order() {
        runtime().block_on(async {
            let socket = FakeSocket::start(vec![
                json!({"type": "hello"}),
                message("D0123456789", "1767175200.000100"),
            ])
            .await;
            let api = open(socket.url.clone());
            let feed = Feed::new(Duration::from_millis(50));
            start(&feed, &api, "D0123456789");
            eventually(|| feed.revision() >= 3, "three events").await;
            assert_eq!(
                events(&feed),
                [
                    json!({"reset": true}),
                    json!({"live": true, "reset": true}),
                    json!({"thread": "1767175200.000100", "ts": "1767175200.000100", "incoming": true}),
                ]
            );
            assert!(feed.live());
            // Only the app token goes to Slack, and each envelope is acknowledged.
            let seen = api.seen();
            assert_eq!(seen[0].header("authorization"), Some("Bearer xapp-test"));
            assert!(seen.iter().all(|s| !s.body.contains("xoxp")));
            eventually(|| !socket.received.lock().unwrap().is_empty(), "an ack").await;
        });
    }

    #[test]
    fn an_ended_socket_publishes_live_false_and_reopens() {
        runtime().block_on(async {
            let socket = FakeSocket::start(vec![json!({"type": "hello"}), json!("close")]).await;
            let api = open(socket.url.clone());
            let feed = Feed::new(Duration::from_millis(50));
            start(&feed, &api, "D0123456789");
            eventually(
                || socket.connections.load(Ordering::SeqCst) >= 2,
                "a reopen",
            )
            .await;
            eventually(|| feed.revision() >= 5, "events of two sockets").await;
            let list = events(&feed);
            assert_eq!(list[0], json!({"reset": true}));
            assert_eq!(list[1], json!({"live": true, "reset": true}));
            assert_eq!(list[2], json!({"live": false}));
            assert_eq!(list[3], json!({"live": true, "reset": true}));
            feed.stop();
        });
    }

    #[test]
    fn a_rejected_app_token_ends_the_watch_for_good() {
        runtime().block_on(async {
            let api =
                Fake::new(|_| Reply::json(200, json!({"ok": false, "error": "invalid_auth"})));
            let feed = Feed::new(Duration::from_millis(50));
            start(&feed, &api, "D0123456789");
            eventually(|| feed.revision() >= 2, "the rejection").await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(api.seen().len(), 1, "the watch went on");
            assert_eq!(
                events(&feed),
                [json!({"reset": true}), json!({"live": false})]
            );
            assert!(!feed.live());
            // The next connect starts again.
            let socket = FakeSocket::start(vec![json!({"type": "hello"})]).await;
            let working = open(socket.url.clone());
            start(&feed, &working, "D0123456789");
            eventually(|| feed.live(), "live again").await;
        });
    }

    #[test]
    fn a_refused_open_is_retried_with_backoff() {
        runtime().block_on(async {
            let socket = FakeSocket::start(vec![json!({"type": "hello"})]).await;
            let url = socket.url.clone();
            let tries = Arc::new(AtomicUsize::new(0));
            let counted = tries.clone();
            let api = Fake::new(move |_| {
                if counted.fetch_add(1, Ordering::SeqCst) < 2 {
                    Reply::json(200, json!({"ok": false, "error": "ratelimited"}))
                } else {
                    Reply::json(200, json!({"ok": true, "url": url}))
                }
            });
            let feed = Feed::new(Duration::from_millis(50));
            start(&feed, &api, "D0123456789");
            eventually(|| feed.live(), "live after retries").await;
            assert_eq!(tries.load(Ordering::SeqCst), 3);
            assert_eq!(
                events(&feed),
                [
                    json!({"reset": true}),
                    json!({"live": false}),
                    json!({"live": false}),
                    json!({"live": true, "reset": true}),
                ]
            );
        });
    }

    #[test]
    fn a_new_connection_replaces_the_old_watch() {
        runtime().block_on(async {
            let first = FakeSocket::start(vec![json!({"type": "hello"})]).await;
            let second = FakeSocket::start(vec![
                json!({"type": "hello"}),
                message("D9999999999", "1767175200.000200"),
            ])
            .await;
            let (api_one, api_two) = (open(first.url.clone()), open(second.url.clone()));
            let feed = Feed::new(Duration::from_millis(50));
            start(&feed, &api_one, "D0123456789");
            eventually(|| feed.live(), "the first socket").await;
            start(&feed, &api_two, "D9999999999");
            eventually(|| feed.revision() >= 5, "the second socket's events").await;
            // The old socket is hung up on, and nothing of it is left in the feed.
            eventually(|| first.closed.load(Ordering::SeqCst) == 1, "the old hang-up").await;
            assert_eq!(
                events(&feed),
                [
                    json!({"reset": true}),
                    json!({"live": true, "reset": true}),
                    json!({"thread": "1767175200.000200", "ts": "1767175200.000200", "incoming": true}),
                ]
            );
            assert_eq!(first.connections.load(Ordering::SeqCst), 1);
            // Stopping hangs up the new one.
            feed.stop();
            eventually(|| second.closed.load(Ordering::SeqCst) == 1, "the stop").await;
        });
    }

    #[test]
    fn restarting_without_a_watch_only_resets() {
        runtime().block_on(async {
            let socket = FakeSocket::start(vec![json!({"type": "hello"})]).await;
            let api = open(socket.url.clone());
            let feed = Feed::new(Duration::from_millis(50));
            start(&feed, &api, "D0123456789");
            eventually(|| feed.live(), "live").await;
            feed.restart(
                crate::grok::wire::test_client(),
                endpoints(&api),
                fast(),
                None,
            );
            assert!(!feed.live());
            eventually(|| socket.closed.load(Ordering::SeqCst) == 1, "the hang-up").await;
            assert_eq!(events(&feed), [json!({"reset": true})]);
            assert_eq!(api.seen().len(), 1);
        });
    }
}
