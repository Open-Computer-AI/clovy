# Slack port progress

Contract: [slack.md](slack.md). One dated line per step, newest last. Build copy for gates:
`/private/tmp/claude-501/s/505375142172/scratchpad/desktop-build-slack` (never cargo in `desktop/`).

- 2026-12-14 batch A step 0 done: desktop/src/slack.rs moved to desktop/src/slack/mod.rs (socket code and tests unchanged; only a header of `pub mod` lines added). Next: wire.rs. Tests: not run yet.
- 2026-12-14 batch A step 1 done: slack/wire.rs (TS/D-id/revision/cursor checks, tokens, reply text, urlsplit-style link reader, dm_id, row with exact timestamp, thread list filter and title, replies page, permalink to composer link, API-ERR texts, manifest, SlackError). Next: store.rs. Tests: 17 new, all pass.
- 2026-12-14 batch A step 2 done: slack/store.rs (Connection, Keychain item in Agent Hub's exact format with Python's ensure_ascii escapes, lenient read, verify-after-write, never chunked, non-mac file path and 0600 file). Next: api.rs. Tests: 12 new, all pass.
- 2026-12-14 batch A step 3 done: slack/api.rs (Api::call with injectable base URL and timeout, form POST or GET query, no redirects, 16 MiB cap, every API-ERR row). Next: feed.rs. Tests: 10 new, all pass.
- 2026-12-14 batch A step 4 done: slack/feed.rs (revision, 120-event buffer, missed rule, 20 s long poll on Notify, live, generations, in-process watcher around slack::run with Agent Hub's translation, replaced on restart) and slack/fake.rs (test socket). Gate: cargo test 305 ok (all), clippy only the unneeded-return warning, fmt clean. Batch A complete (54 new tests; 15 in feed.rs). Next (batch B): service.rs, routes.rs, core.rs claim behind CLOVY_SLACK_CORE, Agent Hub --no-slack, live check, delete Python.
