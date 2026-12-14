# iMessage port progress (batch A)

One dated line per slice, newest last. Batch A = contract section 7, M1 and M2 (pure modules in
`desktop/src/imessage/`, nothing claimed or served). Build copy: `desktop-build-imessage` in the
session scratchpad; never cargo in `desktop/`.

- 2026-12-14 slice 1 done: `error.rs`, `decode.rs` (attributed_text, clean_text, image_type, apple_timestamp, contact_id, valid_contact, fold_reactions, rich_link via `plist =1.9.0`, quote_text), `links.rs` (read rules, atomic 0600 write), `mod imessage;` in main.rs, `plist` in desktop/Cargo.toml. 20 tests pass. Next: `db.rs` tests (fake `Run` + macOS fixture DB through real /usr/bin/sqlite3), then the full gate (test, clippy --all-targets, fmt --check).
- 2026-12-14 slice 2 done (batch A complete): `db.rs` (sqlite3 probe + history scripts with `.print @@` markers, hex() BLOBs, hex text literals, stamp cache over chat.db / chat.db-wal / imessage.json, check/link/history/selected_guid/attachment_row, error mapping incl. EPERM) with canned-`Run` tests plus macOS fixture tests against the real /usr/bin/sqlite3. Gate in the build copy: cargo test 344 pass (39 imessage), clippy --all-targets only the existing unneeded-return warning, fmt --check clean. Next (batch B, not started): service/routes, status merge + Linux constants, GET/POST /api/messages, attachment path rules + sips cache + open, /api/target, full-disk-access, osascript send, D5 header, claim in core.rs, CLOVY_IMESSAGE_CORE switch.

# Batch B (service, routes, switch; stops before the live check and deletion)

- 2026-12-14 step 1 done: `imessage/service.rs` (`Imessage`: statuses with the 12 s cache, `?refresh=1` bypass and invalidation on link, the non-macOS "Connect Beeper" constants and 409/404/400 replies, history, osascript send with the exact script/argv/30 s timeout, attachment path rules, sips cache with limits and prune, `/open`, link validation, Full Disk Access opener; `Programs` trait for osascript/sips/open because `Run` drops stderr, which the -1743 Automation error is read from). `dot/service.rs`: `OPENABLE` and `suffix` made `pub(crate)`.
- 2026-12-14 step 2 done: `imessage/routes.rs` (`ImessageRoutes`: claims, route table, `DotCore::admit`, 415 multipart, body rules via `read_body`, HEAD on `/api/messages/*` is a 404 (D8), `with_statuses`, `ready_list`; `LinkFailure::Io` is the 502 connector text).
- 2026-12-14 step 3 done: `core.rs` (new `Cores` bundle, `imessage` param of `start_with`, claim before Slack, statuses merged after Dot/Grok and before Fo, `X-Clovy-Messages-Ready` stripped from incoming requests and set on `/api/report-bug[/details]`), `main.rs` (`CLOVY_IMESSAGE_CORE` switch; `--mac-messages` omitted when on) and `scripts/mossline-desktop.mjs` likewise; `agent-hub/inbox_server.py` `report_connections` takes instinct/fo/boardy from the header when present, with 2 Python tests. With the switch off nothing changes. Next: step 4, offline route tests.
- 2026-12-14 step 4 done: offline tests, fakes only (fake `Programs` for osascript/sips/open, a stand-in Agent Hub, real `/usr/bin/sqlite3` over a temp fixture database; no real chat.db, imessage.json or osascript). 28 new Rust tests (25 route-level through the real core, 3 service-level; the DB ones macOS only), covering every contract route, the gate, body rules, 415, HEAD 404, Full Disk Access (unreadable database), osascript timeout/spawn/-1743/other failure, bad contact, oversized and unconvertible attachments, path escapes (outside, `..`, symlink, directory, relative, tilde), cache reuse/permissions/prune, open vs reveal, non-macOS constants, the status cache, and the D5 header (set by the core, forged copies stripped, absent with the switch off). Gate: cargo test 405 pass, clippy --all-targets only the existing unneeded-return warning, fmt --check clean; Python 56 pass. Batch B is complete up to the live check (M4); nothing committed.

# Deletion stage (core is the only iMessage path)

- 2026-12-14 deletion step 1 done: removed the `CLOVY_IMESSAGE_CORE` switch (`imessage_core_on`, `IMESSAGE_CORE`) and Agent Hub's `--mac-messages` argument from `desktop/src/main.rs` (packaged) and `scripts/mossline-desktop.mjs` (dev); `imessage_core` now always builds the routes. `core.rs` pass-through test now uses `/api/session?limit=5` (a route Agent Hub still serves); routes.rs/mod.rs comments no longer mention the switch.
- 2026-12-14 deletion step 2 done: deleted `agent-hub/messages_mac.py` and `agent-hub/local_files.py` (only iMessage imported it); `inbox_server.py` lost the Beeper client, `NAMES`, `contact_id`/`status`/`message`, the Beeper OAuth flow, `search_imessage`, `conversation`, `send`, the Full Disk Access opener, the `imessage` hub registration and the routes `/oauth/callback`, `/connect/beeper`, `/api/disconnect/beeper`, `/api/system/full-disk-access`, `/api/messages/*`, `/api/target/*`, plus the `--mac-messages` flag. `Inbox.connections()` answers only `{statuses:{}, beeper:"unauthorized"}` (what the core merges over). `report_connections` now takes instinct/fo/boardy only from `X-Clovy-Messages-Ready`. Tests: `MacMessagesTests`, the 4 Beeper `InboxTests`, the streamtyped and local_files regressions in `test_bridge_core.py` removed; Fo/Slack/Dot route tests and the Origin test repointed (the Origin test now uses `POST /api/system/microphone-access`); new test pins every removed route as 404 and the base `/api/status`. `package.json` had no entry for the deleted files. Python: 40 tests pass.
- 2026-12-14 deletion step 4 done: kept the Rust reads of `imessage.json` and `attachment-cache/` (nothing in `desktop/src/imessage/` removed); no user data deleted. `README.md`, `MOSSLINE.md` and `agent-hub/README.md` no longer describe `messages_mac.py`/Beeper as shipped code; `agent-hub/README.md` gained an iMessage section pointing at the core.
- 2026-12-14 deletion step 5: final list of what is left in Agent Hub written below (see the section at the end).

## What is left in Agent Hub after the iMessage deletion (the list for the final stage)

Routes, all in `agent-hub/inbox_server.py` (`Handler.route`), after the Host gate:
- `GET|HEAD /api/session`: issues `inbox_session`, answers `{"service":"agent-hub"}`; the core's `DotCore::hub_session` reads the token from it. Before the session gate.
- Static `dist/` serving for any `GET|HEAD` outside `/api/`, `/oauth/`, `/grok-viewer/` when `--static-dir` is set (packaged builds): COOP/COEP/CORP, index CSP, cookie on `index.html`.
- Legacy preview page, `GET`: `/`, `/inbox.css`, `/inbox.js`, `/grok_voice.js`, `/grok_voice_worklet.js`, `/orb.js`, `/vendor/thinking-orbs/engine.js` (the `STATIC` table). Its `inbox.js` still has dead Beeper buttons (`/connect/beeper`, `/api/disconnect/beeper` now 404).
- `GET /api/report-bug/details`, `POST /api/report-bug` (uses `bug_report.py`; counts connections from the core's `X-Clovy-Dot-Ready`, `-Grok-Ready`, `-Fo-Ready`, `-Messages-Ready` headers).
- `POST /api/system/microphone-access` (opens the macOS Microphone settings).
- `POST /api/transcribe`: the 503 stub text the core matches.
- `GET /api/health`, `GET /api/bridges`: no window consumer; delete.
- `GET /api/events`: SSE stream; the window subscribes, nothing publishes except `forget_status` (never called in production), so it only sends keepalives.
- `GET /api/status[?refresh=1]`: base `{"statuses":{}, "beeper":"unauthorized"}` (`Inbox.connections`); the core merges every status over it. The window still reads `beeper` (`useInbox.ts:497`).
Every other path: 404 "This inbox route does not exist.". `POST` needs the session cookie and an allowed Origin.

Modules and files:
- `inbox_server.py` (`Inbox`, `Handler`, `InboxServer`, `main` with `--port`, `--public-port`, `--frontend-origin`, `--static-dir`, `--watch-stdin`; env `MOSS_DOT_NATIVE_KEY`).
- `bridge_core.py`: only `BridgeHub` and `EventBus` are used in production; `HttpPool`, `SHARED_HTTP_POOL`, `write_private_json`, `SUPPORT` and the bridge registry have no production caller left (tests still cover `HttpPool`).
- `bug_report.py`.
- Legacy UI: `index.html`, `inbox.js`, `inbox.css`, `orb.js`, `grok_voice.js`, `grok_voice_worklet.js`, `vendor/thinking-orbs/engine.js`, `test_orb.cjs`.
- Tests: `test_inbox_server.py`, `test_bridge_core.py`, `test_bug_report.py` (`pnpm test:agent-hub`).
- Docs: `INBOX_PLAN.md`, `README.md`, `output/html/mossline-technical-plan.html` (historical, mentions Beeper).

Shell side still tied to Agent Hub: `desktop/src/main.rs` (`start_packaged_hub`, `wait_for_hub`, `hub_log_file`, `enriched_path`, `stop_packaged_hub`, `HUB_CHILD`), bundled CPython 3.13 in `scripts/package-desktop.mjs` and `scripts/package-linux-docker.mjs`, and the dev launcher `scripts/mossline-desktop.mjs`.

Dead in the window, not touched here: `Settings.tsx:256` compares `connections.dot?.label` with "Connect Beeper".

Stage 6 moved all of the above into the core and deleted it, with the shell's hub code and the
bundled CPython: see [agent-hub.md](agent-hub.md) and [agent-hub-progress.md](agent-hub-progress.md).
