//! Slack's Web API: one call, as `slack_api` in Agent Hub's `slack_direct.py` made it.
//!
//! Form-encoded POST with `Authorization: Bearer <token>`, except `chat.getPermalink`, which
//! is a GET with a query. 12 seconds, TLS verified, redirects not followed, replies over
//! 16 MiB refused. No `Retry-After`, no retry, no paging: a 429 reaches the window with its
//! own text and the window's timers try again.

use std::time::Duration;

use reqwest::Method;
use serde_json::Value;

use super::wire::{self, SlackError};
use crate::dot::accounts::{escape, read_limited};

pub const BASE: &str = "https://slack.com/api/";
pub const TIMEOUT: Duration = Duration::from_secs(12);
/// The most of one reply Clovy reads.
pub const MAX_RESPONSE: usize = 16 * 1024 * 1024;

#[derive(Clone)]
pub struct Api {
    http: reqwest::Client,
    base: String,
    timeout: Duration,
}

impl Api {
    /// Slack itself. `http` must not follow redirects (`grok::wire::http_client` does not).
    pub fn live(http: reqwest::Client) -> Self {
        Self::at(http, BASE, TIMEOUT)
    }

    /// Another origin ending in `/` (a fake server in tests), and its own timeout.
    pub fn at(http: reqwest::Client, base: &str, timeout: Duration) -> Self {
        Self {
            http,
            base: base.into(),
            timeout,
        }
    }

    /// `method` with `fields`, answered by Slack's JSON with `ok` true, or the error the
    /// window shows. `get` sends the fields in the query instead of the body.
    pub async fn call(
        &self,
        token: &str,
        method: &str,
        fields: &[(&str, &str)],
        get: bool,
    ) -> Result<Value, SlackError> {
        let unreachable = || SlackError::new(502, wire::UNREACHABLE);
        let encoded = form(fields);
        let url = format!("{}{method}", self.base);
        let request = if get {
            let url = if encoded.is_empty() {
                url
            } else {
                format!("{url}?{encoded}")
            };
            self.http.request(Method::GET, url)
        } else {
            self.http
                .request(Method::POST, url)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(encoded)
        };
        let sent = request
            .timeout(self.timeout)
            .header("authorization", format!("Bearer {token}"))
            .send()
            .await
            .map_err(|_| unreachable())?;
        let code = sent.status().as_u16();
        if code == 429 {
            return Err(SlackError::new(429, wire::LIMITED));
        }
        if code >= 300 {
            return Err(SlackError::new(502, wire::NOT_COMPLETED));
        }
        let raw = read_limited(sent, MAX_RESPONSE)
            .await
            .map_err(|_| unreachable())?;
        let answer: Value = serde_json::from_slice(&raw).map_err(|_| unreachable())?;
        wire::checked(answer)
    }
}

/// `urllib.parse.urlencode`: `key=value` pairs joined by `&`, a space as `+`.
fn form(fields: &[(&str, &str)]) -> String {
    fields
        .iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                escape(key).replace("%20", "+"),
                escape(value).replace("%20", "+")
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dot::fake::{Fake, Reply};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn api(fake: &Fake) -> Api {
        Api::at(
            crate::grok::wire::test_client(),
            &format!("{}/api/", fake.origin),
            Duration::from_secs(5),
        )
    }

    fn call(
        api: &Api,
        method: &str,
        fields: &[(&str, &str)],
        get: bool,
    ) -> Result<Value, SlackError> {
        runtime().block_on(api.call("xoxp-secret", method, fields, get))
    }

    #[test]
    fn a_post_is_a_form_with_the_bearer_token() {
        let fake = Fake::new(|_| Reply::json(200, json!({"ok": true, "user_id": "U1"})));
        let got = call(
            &api(&fake),
            "conversations.history",
            &[
                ("channel", "D0123456789"),
                ("limit", "30"),
                ("cursor", "a b+c=&é"),
            ],
            false,
        )
        .unwrap();
        assert_eq!(got["user_id"], "U1");
        let seen = fake.seen();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[0].target, "/api/conversations.history");
        assert_eq!(seen[0].header("authorization"), Some("Bearer xoxp-secret"));
        assert_eq!(
            seen[0].header("content-type"),
            Some("application/x-www-form-urlencoded")
        );
        assert_eq!(
            seen[0].body,
            "channel=D0123456789&limit=30&cursor=a+b%2Bc%3D%26%C3%A9"
        );
    }

    #[test]
    fn a_call_without_fields_sends_an_empty_body() {
        let fake = Fake::new(|_| Reply::json(200, json!({"ok": true, "url": "wss://x"})));
        call(&api(&fake), "apps.connections.open", &[], false).unwrap();
        let seen = fake.seen();
        assert_eq!(seen[0].target, "/api/apps.connections.open");
        assert_eq!(seen[0].body, "");
    }

    #[test]
    fn a_get_puts_the_fields_in_the_query() {
        let fake = Fake::new(|_| Reply::json(200, json!({"ok": true, "permalink": "https://x"})));
        let got = call(
            &api(&fake),
            "chat.getPermalink",
            &[
                ("channel", "D0123456789"),
                ("message_ts", "1767000000.000100"),
            ],
            true,
        )
        .unwrap();
        assert_eq!(got["permalink"], "https://x");
        let seen = fake.seen();
        assert_eq!(seen[0].method, "GET");
        assert_eq!(
            seen[0].target,
            "/api/chat.getPermalink?channel=D0123456789&message_ts=1767000000.000100"
        );
        assert_eq!(seen[0].header("authorization"), Some("Bearer xoxp-secret"));
        assert_eq!(seen[0].body, "");
        assert!(seen[0].header("content-type").is_none());
    }

    #[test]
    fn slack_error_codes_become_the_windows_texts() {
        for (code, text) in [
            (
                "invalid_auth",
                "Slack rejected this token. Check which token you copied.",
            ),
            ("not_authed", "Slack requires authorization."),
            (
                "token_revoked",
                "The Slack token was revoked. Reconnect in Clovy.",
            ),
            (
                "missing_scope",
                "Install Clovy Instinct with the user permissions in the manifest.",
            ),
            (
                "channel_not_found",
                "This Slack account cannot open the specified direct message.",
            ),
            ("thread_not_found", "Slack could not find that thread."),
            (
                "not_in_channel",
                "This Slack account is not a member of the direct message.",
            ),
            (
                "fatal_error",
                "Slack declined this request. Check the chat before retrying.",
            ),
        ] {
            let fake = Fake::new(move |_| Reply::json(200, json!({"ok": false, "error": code})));
            assert_eq!(
                call(&api(&fake), "auth.test", &[], false),
                Err(SlackError::new(409, text)),
                "{code}"
            );
        }
        let general = SlackError::new(
            409,
            "Slack declined this request. Check the chat before retrying.",
        );
        for answer in [
            json!({"ok": false}),
            json!({}),
            json!([]),
            json!(null),
            json!("x"),
        ] {
            let fake = Fake::new(move |_| Reply::json(200, answer.clone()));
            assert_eq!(
                call(&api(&fake), "auth.test", &[], false),
                Err(general.clone())
            );
        }
    }

    #[test]
    fn http_failures_have_their_own_texts() {
        let reach = SlackError::new(502, "Clovy could not reach Slack. Check your connection.");
        let fake = Fake::new(|_| {
            Reply::json(429, json!({"ok": false, "error": "ratelimited"}))
                .header("Retry-After", "30")
        });
        assert_eq!(
            call(&api(&fake), "conversations.history", &[], false),
            Err(SlackError::new(
                429,
                "Slack is limiting history requests. Try again shortly."
            ))
        );
        // A 429 is not retried, whatever Retry-After says.
        assert_eq!(fake.seen().len(), 1);
        for status in [500, 503, 400, 404, 300] {
            let fake = Fake::new(move |_| Reply::json(status, json!({"ok": true})));
            assert_eq!(
                call(&api(&fake), "auth.test", &[], false),
                Err(SlackError::new(
                    502,
                    "Slack could not complete this request."
                )),
                "{status}"
            );
        }
        for body in [&b"not json"[..], b"", b"<html>", b"{\"ok\": tru"] {
            let fake = Fake::new(move |_| Reply::bytes(200, "application/json", body));
            assert_eq!(
                call(&api(&fake), "auth.test", &[], false),
                Err(reach.clone())
            );
        }
        // Nothing listens: the transport fails.
        let closed = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}/api/", listener.local_addr().unwrap())
        };
        let api = Api::at(
            crate::grok::wire::test_client(),
            &closed,
            Duration::from_secs(5),
        );
        assert_eq!(call(&api, "auth.test", &[], false), Err(reach));
    }

    #[test]
    fn a_redirect_is_not_followed() {
        let target = Fake::new(|_| Reply::json(200, json!({"ok": true})));
        let to = format!("{}/elsewhere", target.origin);
        let fake = Fake::new(move |_| Reply::json(302, json!({})).header("Location", &to));
        assert_eq!(
            call(&api(&fake), "auth.test", &[], false),
            Err(SlackError::new(
                502,
                "Slack could not complete this request."
            ))
        );
        assert!(target.seen().is_empty(), "the redirect was followed");
    }

    #[test]
    fn a_reply_over_16_mib_is_refused() {
        let reach = SlackError::new(502, "Clovy could not reach Slack. Check your connection.");
        let fill = |size: usize| {
            let pad = "x".repeat(size - r#"{"ok":true,"pad":""}"#.len());
            format!(r#"{{"ok":true,"pad":"{pad}"}}"#).into_bytes()
        };
        let big = fill(MAX_RESPONSE + 1);
        let fake = Fake::new(move |_| Reply::bytes(200, "application/json", &big));
        assert_eq!(call(&api(&fake), "auth.test", &[], false), Err(reach));
        // Exactly the limit is read.
        let exact = fill(MAX_RESPONSE);
        let fake = Fake::new(move |_| Reply::bytes(200, "application/json", &exact));
        assert_eq!(
            call(&api(&fake), "auth.test", &[], false).unwrap()["ok"],
            true
        );
    }

    #[test]
    fn a_slow_answer_times_out() {
        let fake = Fake::new(|_| {
            std::thread::sleep(Duration::from_millis(600));
            Reply::json(200, json!({"ok": true}))
        });
        let api = Api::at(
            crate::grok::wire::test_client(),
            &format!("{}/api/", fake.origin),
            Duration::from_millis(100),
        );
        assert_eq!(
            call(&api, "auth.test", &[], false),
            Err(SlackError::new(
                502,
                "Clovy could not reach Slack. Check your connection."
            ))
        );
    }

    #[test]
    fn no_error_carries_the_token() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let fake = Fake::new(move |request| {
            log.lock().unwrap().push(request.target.clone());
            Reply::json(
                200,
                json!({"ok": false, "error": "invalid_auth", "echo": "xoxp-secret"}),
            )
        });
        let error = call(&api(&fake), "auth.test", &[], false).unwrap_err();
        assert!(!format!("{error:?}").contains("xoxp"));
        assert!(!seen
            .lock()
            .unwrap()
            .iter()
            .any(|target| target.contains("xoxp")));
    }

    #[test]
    fn the_live_api_is_slack_with_twelve_seconds() {
        assert_eq!(BASE, "https://slack.com/api/");
        assert_eq!(TIMEOUT, Duration::from_secs(12));
        assert_eq!(MAX_RESPONSE, 16 << 20);
    }
}
