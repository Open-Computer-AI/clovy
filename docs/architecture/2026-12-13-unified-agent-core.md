# One core for every agent: how Clovy connects today, and how to unify it

Status: proposal, not decided. Written 2026-12-13.

## Why

Clovy only needs to do four things for each agent: sign the user in, read
messages, send messages, and hear about new ones. Today it ships five runtimes
and runs six processes to do that. The download is 198 MB and the installed
app is about 368 MB, of which 365 MB is bundled runtimes. The goal is one
small, unified layer that does those four things for every agent, keeps
syncing when the window is closed, and is cheap to extend.

## 1. How it works today

```
 React UI (WebKit webview, src/mossline)
   │  fetch /api/*, long-polls, SSE /api/events          Tauri invoke (sign-in windows,
   ▼                                                      Slack composer, mic, updates)
 Agent Hub  (Python 3.13 stdlib, agent-hub/inbox_server.py, 127.0.0.1:4391)   ◄── Rust shell
   ├─ iMessage ──── reads ~/Library/Messages/chat.db, sends with AppleScript
   ├─ Fo ────────── HTTPS JSON to agent.api.wajo.ai (NDJSON reply stream)
   ├─ Slack ─────── HTTPS to slack.com/api  +  Socket Mode WebSocket (in Node)
   │                 send = a hidden Slack webview typing into the composer
   ├─ Grok ──────── Node worker (bridge_worker.mjs) using the grokbot-core SDK
   │                 Connect-JSON over HTTPS to api2.cursor.sh + streams, VNC proxy
   └─ Dot ───────── local Matrix homeserver (Synapse, Python venv, :8396)
                     └─ Beeper's chatgpt-dots Go bridge (:8397)
                          └─ chatgpt.com/backend-api/messaging + /celsius/ws/user
                     plus direct chatgpt.com/backend-api calls for history,
                     profile, voice, computer, transcription
```

### What each piece costs

| Piece | Why it exists | Shipped size | Running memory |
|---|---|---|---|
| Rust shell (Tauri) | window, sign-in webviews, mic, updates | ~10 MB | 17 MB |
| Python 3.13 runtime + Agent Hub | the local API and every adapter | 92 MB | 87 MB |
| Node binary + grokbot SDK | Grok SDK; WebSocket client for Slack and transcription | 115 MB + 4 MB | 23 MB |
| Synapse (Matrix server, ~115 Python packages) | only so the Dot bridge has a Matrix server to talk to | 116 MB | 47 MB |
| chatgpt-dots-clovy (Go) | sends and receives Dot messages | 37 MB | 24 MB |
| **Total** | | **~368 MB** | **~200 MB + webview** |

So 268 MB, and 94 MB of memory, exist only to move Dot and Grok messages. Dot
goes through three hops (Python → Matrix server → Go bridge → ChatGPT) to make
an HTTPS call and hold one WebSocket.

### Per agent

| Agent | Sign-in | Reads | Sends | Live updates | Could be plain HTTP? |
|---|---|---|---|---|---|
| iMessage | none (Full Disk Access) | SQLite chat.db | AppleScript | none, UI re-polls every 5 s | no, but it's local: SQLite + osascript |
| Fo | PKCE in a webview, Keychain | HTTPS JSON | HTTPS, NDJSON stream | none, 20 to 60 s caches | yes, already is |
| Slack | pasted tokens, Keychain | HTTPS | webview typing into Slack (a `chat.postMessage` path exists but is unused) | Socket Mode WebSocket | yes + one WebSocket |
| Grok | browser login via SDK, Keychain | Connect-JSON over HTTPS | same | server stream, per account | yes (Connect-JSON is HTTPS + chunked JSON); the SDK is MIT |
| Dot | webview cookies, device code, or Codex import | Matrix ← bridge ← chatgpt.com | same path | Matrix /sync ← bridge ← chatgpt.com WebSocket | yes: the bridge itself only calls `backend-api/messaging` and `/celsius/ws/user` |

### What happens when you close the window

Clovy quits. There is no menu bar item, so Agent Hub, Synapse, the bridge and
the Node worker all stop. Nothing syncs and nothing notifies you until you open
it again. Even with the window open but hidden, the UI stops its Dot and Grok
polls. There is no shared message store either: each agent keeps its own JSON
cache, so the UI always asks the network.

### Already in the right direction

`bridge_core.py` has a provider registry, one shared HTTP pool and one event
stream, and `bridge_worker.mjs` folded seven Node scripts into one warm
worker. That shape is right. The weight comes from the runtimes underneath it.

## 2. What the unified layer has to do

One **agent core** with the same small contract per agent:

```
sign_in / sign_out / status
list_threads(cursor)      read_messages(thread, cursor)
send(thread, text, files) → stream of reply events
watch() → pushes new messages, typing, read state into one event stream
```

Around it, shared once instead of per agent:

- **One local store** (SQLite): threads, messages, read markers, sync cursors.
  The UI reads from the store, so it opens instantly and works offline, and
  "unread" means the same thing everywhere.
- **One event stream** to the UI (the SSE stream that exists today).
- **One secrets layer** (Keychain), one HTTP client with a WebSocket, one log.
- **One scheduler**: sockets for agents that push, polling with backoff for the
  ones that don't, and file watching for iMessage instead of a 5 s poll.

## 3. Where should that core live? Three options

### A. In the app itself, written in Rust (recommended)

The core is a module of the Tauri binary: `reqwest` + `tokio-tungstenite` for
HTTPS and WebSockets, `rusqlite` for chat.db and the store,
`security-framework` for Keychain, `osascript` for iMessage sends.

- Shipped size: about 368 MB → **25 to 40 MB**. Memory: ~200 MB → ~40 to 60 MB.
  Six processes → one.
- One language for the whole back half. No interpreter to bundle or sign, no
  child processes to start, babysit and kill.
- Cost: the biggest rewrite. Agent Hub is about 10,000 lines of Python plus
  1,500 of Node. Grok's protocol has to be ported from the SDK (MIT, readable
  JS). Dot's has to be ported from what the Go bridge does against
  `backend-api/messaging` and `/celsius/ws/user`.

### B. Keep Python, drop Synapse, the Go bridge and Node

Agent Hub talks to ChatGPT and Grok directly, with a small hand-written
WebSocket client (Python's standard library has none).

- Size: 368 MB → about **95 MB** (Python stays). Processes: six → two.
- Less to rewrite: the adapters, routes and tests stay.
- Keeps the second language and the bundled interpreter, and Python is the
  weakest of the three at many long-lived sockets.

### C. Move everything into one Node/TypeScript worker

Use grokbot-core as is, and Node's built-in WebSocket.

- Size: about **125 MB** (Node is the biggest single runtime). Processes: two.
- Grok gets easiest. Everything else (iMessage, Fo, Slack, Dot) is ported anyway.

Recommendation: **A**, done in stages (section 5), so the app keeps working the
whole way and each stage removes one runtime. B is a sensible first half if
you want the size win sooner: stages 1 to 3 below are the same either way.

## 4. Running in the background

Recommended behaviour, using macOS's normal patterns:

- **Closing the window keeps Clovy running**, with a small menu bar icon
  (unread count, Open Clovy, Quit). Quit stops everything.
- **Notifications** for new replies, through the system notification center.
  Clicking one opens that chat.
- **Optional "Open at login"**, starting hidden in the menu bar.
- In the background the core keeps its sockets open (Slack, Grok, Dot), polls
  Fo with backoff, and watches chat.db for iMessage. Everything lands in the
  local store, so the window opens with it all there.

This belongs inside the app process, not in a separate daemon. A separate
login daemon would survive a quit, but it adds a second process to sign,
update and talk to, and the menu bar pattern covers the real need: "I closed
the window, tell me when someone replies."

## 5. Staged migration

The Rust core takes over the same `/api/*` routes the UI calls today and passes
any route it doesn't own yet to Agent Hub. The UI doesn't change during the
move, and each stage can ship on its own.

| Stage | What moves | What gets deleted | Win |
|---|---|---|---|
| 0 | Rust core skeleton: loopback API, local SQLite store, event stream, Keychain, forwarding to Agent Hub. Menu bar icon, close-keeps-running, notifications. | nothing | background sync and notifications |
| 1 | Fo (pure HTTPS) | `wajo_fo.py` | proves the pattern |
| 2 | Slack: HTTPS + Socket Mode in Rust; send with `chat.postMessage` | `slack_direct.py`, `slack_socket.mjs`, the Slack composer webview | one Node use gone |
| 3 | iMessage: chat.db + AppleScript, file watching | `messages_mac.py` | no more 5 s polls |
| 4 | Grok: port the Connect-JSON calls and streams from grokbot-core | `grok_*.py/.mjs`, `bridge_worker.mjs`, **Node (119 MB)** | |
| 5 | Dot: call `backend-api/messaging` and `/celsius/ws/user` directly; keep the sign-in flows | `dot_matrix.py`, **Synapse (116 MB), Go bridge (37 MB)** | the biggest cut |
| 6 | Move Clovy's extra Dot features (history, profile, voice, computer, transcription), sign-in, bug report | **Python (92 MB)**, Agent Hub | one process, ~30 MB app |

Each stage keeps the existing tests for its routes passing against the new
code, then deletes the old adapter.

### Stage 0 in slices

1. **Keep running on close** (built 2026-12-14): closing the window hides it,
   a menu bar item offers Open and Quit, the Dock icon reopens the window, and
   Quit (menu bar, app menu, Cmd+Q) still installs a downloaded update. The
   icon is the original app's template mark, stored as raw pixels so the
   shell needs no image decoder. No new crates.
2. **Unread badge and notifications** (built 2026-12-14): the window reports
   the unread total; the menu bar item and Dock show it, and a new reply posts
   a system notification (via `mac-notification-sys`, in the vetted lock)
   that opens its chat when clicked. It only notifies while Clovy is not the
   app in front.
3. **The core in front of Agent Hub** (built 2026-12-14): `desktop/src/core.rs`
   owns the window's loopback port (4391 when free, so the window keeps its
   origin and saved state) and Agent Hub moves to a private port behind it
   (`--public-port`; it accepts both addresses). The core answers
   `/api/core` and streams every other request through unchanged. Later
   stages claim routes here one by one. `CLOVY_CORE_TRACE=1` prints each
   request's method and path (never the query).
4. **The local store:** SQLite for threads, messages, read markers and sync
   cursors, which the core fills and the window reads.
5. **Background sync without the window:** the core keeps the agents' live
   connections and notifies from there, so sync no longer depends on the
   window's polling loops.

**Measured 2026-12-14 with the core's trace:** visible, the window makes about
34 requests a minute (Fo, Instinct and Boardy each every ~9 s). Hidden, the
window skipped sync on purpose (`refresh` returns while `document.hidden`),
and after about five minutes WebKit suspended the page entirely, so a closed
window stopped syncing. Two changes fix it: the main window uses
`BackgroundThrottlingPolicy::Throttle` (WebKit's `inactiveSchedulingPolicy`,
macOS 14+), which keeps the page alive with slowed timers, and the core
publishes a `tick` on `/api/core/events` every 10 s, on which a hidden window
runs a background sync (normal spacing, no forced upstream refresh). Measured
again: about 36, 32 and 30 requests a minute at minutes 1, 7 and 11 after
hiding, with status every ~10 s and every chat synced. The core also watches
`chat.db` and publishes `imessage` the moment Messages writes, so iMessage
chats refresh at once.

## Goal and validation gates (set 2026-12-14)

**Goal:** Clovy ships as one Rust process. No Node, Synapse, Go bridge,
Python or Agent Hub in the app bundle; every agent works as it does today.
Work runs stage by stage without a check-in per stage; each stage passes its
gate before the next one starts.

**Order** (biggest runtime cuts first, chosen 2026-12-14): Dot (stage 5),
then Grok (stage 4), Fo (1), Slack (2), iMessage (3), and the rest with
Python and Agent Hub last (6). Stage 0 slices 4 and 5 are folded into the
agent stages: each ported agent syncs inside the core and publishes on
`/api/core/events`. A SQLite store is added only if a vetted crate allows it.

**Gate for every stage** (all must pass, with output seen, before moving on):

1. **Contract:** the core answers the agent's routes with the same JSON shapes
   the window reads today. The agent's existing Python route tests are ported
   to Rust tests against the new code, and a live read-only comparison of old
   and new responses matches in shape.
2. **Unit tests:** new Rust code has tests, including failure cases (signed
   out, network down, expired token, upstream error).
3. **Full gate:** vitest (only the 3 known failures), typecheck, Biome,
   `cargo test` / `clippy --all-targets` / `fmt --check`, Python tests while
   Python remains.
4. **Live in the dev app:** the agent's chats load, history scrolls, unread
   counts and notifications work, a reply arrives with the window closed, and
   the sign-in carries over with no new sign-in. Sending is checked with a
   short test message to the agent (AI agents only, never people).
5. **Packaged build:** `pnpm package:desktop` launches; the agent works there;
   Quit leaves no processes.
6. **Delete the old adapter**, re-run 3 to 5, measure the bundle size, commit,
   push.
7. **Release** after each removed runtime (Node, Synapse and Go, Python), and
   check the published assets, `latest.json` and signatures.

**Stops only for:** an irreversible step outside the repo, a sign-in or
password only the user can give, messaging a real person, or a product
decision that changes what the user sees (such as dropping a feature).

**Dot protocol rule:** the core talks to ChatGPT only with the account's own
sign-in token, as the bridge and the Dot spike do. It never imitates or
works around ChatGPT's anti-abuse checks (the web client's Sentinel headers,
the iOS app attestation). If a call starts to require them, that feature
stops and the user decides.

**Resuming.** Each stage's port contract, with the rulings made for it, is in
`docs/architecture/ports/`. Work in progress that a stopped session left
uncommitted sits under `desktop/src/<stage>/`; gate it before committing.

**Progress log** (one line per finished stage, with the commit):

- Stage 0 slices 1 to 3: done (`0186e3da`, `55c660a5`, `193b52a5`,
  `cac42d95`, `3a3a7847`, `0d251833`).
- Dot, findings (2026-12-14): live messages can be read from the same
  `messaging/rooms/<room>/messages` endpoint the older pages use, so live and
  older messages share one id scheme and one mapper (the Python
  `project_history`). Sign-ins on this Mac: one device-code account (refresh
  token in Keychain) and four window sign-ins whose only credential is the
  bridge's web access token (about a day long) plus the session token. Checked
  live: `GET chatgpt.com/api/auth/session` with the session token cookie
  answers 200 with `accessToken` and a rotated `sessionToken`, no browser
  challenge, so the core can renew those four itself and nobody signs in
  again. The core imports them once from `bridge.db` and owns renewal after.
- Dot, core behind `CLOVY_DOT_CORE` (`fc4328c3`, `27b6e616`, `e58e60e4`),
  checked live 2026-12-14 with the switch on: no Synapse or Go bridge running;
  the same four Dots connected and the same two asking to sign in as before;
  live and older messages load for all four (the first run found ChatGPT
  refuses pages over 32, fixed); a test message and a test file reached a Dot
  and the live feed reported them; the file downloaded back byte-identical.
  Not checkable live: answering a card (no Dot opened one), and a Dot's reply
  (these Dots had not answered recent messages before the switch either).
  Bundle baseline (v0.2.4): app.tar.gz 128 MiB, dmg 188 MiB, amd64 AppImage
  211 MiB, amd64 deb 181 MiB.
- Dot stage (stage 5): done (`d6f5f887`). The core is Dot's only path;
  Synapse, the Go bridge and Agent Hub's Dot code (about 7,000 lines) are
  deleted. Gate: 117 Rust, 130 Python, 1966 vitest (3 known failures),
  typecheck and Biome clean; dev app and packaged app run with no Synapse or
  bridge process and the same Dots connected. macOS dmg 188 MiB to 99 MiB.
  Released as 0.2.5. Next: Grok (stage 4), which removes Node.
- Grok, first half (G1 to G7 of the port contract) behind `CLOVY_GROK_CORE`
  (`e4c8e623`): checked live 2026-12-14 with the switch on: the core read the
  existing Grok sign-in, listed the bot, loaded 54 messages, ran the live feed,
  and a test message got Grok's reply in about 10 s. 0.2.5 sizes: dmg 98 MiB,
  app.tar.gz 81 MiB, amd64 deb 100 MiB.
- Grok, second half (G8 to G14) behind the switch (`b3a21972`): checked live
  with Agent Hub on `--no-grok`: status with the attachment limit, the
  inspector (218 files, 6 routines), the profile, a test file sent to Grok
  (echo shows its name, Grok replied) and opened back byte-identical. Not
  exercised on the real account on purpose: sign-out, deletes, renames,
  routine toggles, voice calls. Next: Slack's live socket into the core, then
  delete Node and Agent Hub's Grok code, release.
- Grok stage (stage 4): Node removed. The Grok core is the only Grok path;
  Agent Hub's Grok code, the grokbot runtime and every Node file Clovy ran are
  deleted. Slack's live socket moved into the core with the smallest seam: the
  core holds the Socket Mode connection (`POST /api/core/slack/watch`, process
  secret, one JSON line per event) and Agent Hub keeps the rest of Slack until
  stage 2. Checked live: no Node process under Clovy, every connection as
  before, Grok served by the core, Slack `live: true`, and a test reply in the
  Instinct DM came back as a socket event.
  Packaged app: only the app and Python run; Grok, Dot and Slack work; quit
  leaves nothing. macOS dmg 99 MiB to 57 MiB. Released as 0.2.6. Next: Fo
  (stage 1).
- Fo behind `CLOVY_FO_CORE` (`ed57edc2`): checked live 2026-12-14: Agent Hub on
  `--no-fo`; the core read the existing Fo sign-in with no new sign-in, showed
  the same five Fo chats, 45 chats in history and the open chat's messages; a
  test message to Fo streamed its reply ("OK") with `responding` set and then
  cleared. Next: delete Agent Hub's Fo code and the switch, release.
- Fo stage (stage 1): done. The core is the only Fo (Wajo) path; `wajo_fo.py`
  and the switch are deleted (about 1,600 lines). Checked in the dev app with
  no switch: the five Fo chats from the core, iMessage `fo` from Agent Hub,
  Slack live, every connection as before. No runtime removed, so no release
  of its own. Next: Slack (stage 2).
- 0.2.7 (2026-12-14): 86ee31b2 had removed the `port` name Agent Hub's built-window
  page rule still read, so every 0.2.6 install failed to load its window (dev builds
  load from Vite and missed it). Fixed with a test in `3d2fb40f`, checked in a
  packaged build, released as 0.2.7.
- Slack behind `CLOVY_SLACK_CORE` (`64b320b9`): checked live 2026-12-14: Agent Hub on
  `--no-slack`; the core read the saved Slack connection with no new sign-in
  (ready, live socket, workspace); 30 threads plus a second page of 29, a thread of
  21 messages, the composer link, and the update feed; a test reply in the Instinct
  DM was sent, shown as yours, and came back as two feed events (the send and the
  core's own socket), as with Agent Hub; the window's Slack unread count came from
  the core. Next: delete Agent Hub's Slack code and the switch.
- Slack stage (stage 2): done. The core is the only Slack path; the `CLOVY_SLACK_CORE`
  switch, Agent Hub's `--no-slack` flag, `slack_direct.py`, its tests and the core's
  `/api/core/slack/watch` route are deleted (about 1,240 lines). The saved connection is
  read as before; no user data is removed. Checked in the dev app with no switch: Slack
  ready and live from the core, 30 threads, every connection as before. No runtime
  removed, so no release of its own. Next: iMessage (stage 3), batch B.
- iMessage behind `CLOVY_IMESSAGE_CORE` (`26a465fb`): checked live 2026-12-14: Agent Hub
  without `--mac-messages`; Instinct, Fo and Boardy Connected from the core with 100
  messages each; every listed attachment served (a HEIC photo and two PDFs as JPEGs
  through `sips`, PNGs byte for byte, as Agent Hub did); a test iMessage to Fo sent by
  the core's own `osascript` with no new permission prompt, and Fo's reply read back
  from `chat.db` within 20 s; the bug report lists Instinct and Boardy from the new
  header. Not exercised live: turning Full Disk Access off and on, re-linking a chat
  (it rewrites the user's links file). Next: delete Agent Hub's iMessage code and the
  switch.
- iMessage stage (stage 3): done. The core is the only iMessage path; the switch, Agent
  Hub's `--mac-messages` flag, `messages_mac.py`, `local_files.py` and the Beeper client
  are deleted (about 1,300 lines). Checked in the dev app with no switch: every
  connection as before, 100 messages for each iMessage agent, Slack live. Agent Hub now
  serves only its own plumbing (listed at the end of `ports/imessage-progress.md`).
  Released as 0.2.8 so installs get the core for Fo, Slack and iMessage before stage 6.
  Next: stage 6, move that plumbing into the core and delete Python and Agent Hub.

## 6. Risks and open questions

- **Dot with no bridge and no web session: tested 2026-12-13.** The Go
  bridge's source is public (github.com/beeper/chatgpt-dots, AGPL-3.0; the
  ChatGPT client is `pkg/chatgpt`, about 2,000 lines). With the Codex
  device-code OAuth token alone (no link-session, no session token),
  chatgpt.com answered 200 to `GET /backend-api/tbo/primary`,
  `GET /messaging/rooms/<room>`, `GET /messaging/rooms/<room>/messages` and
  `GET /celsius/ws/user`, and `POST /messaging/rooms/<room>/messages` stored a
  message with a matching `request_id`. Messages list oldest first.
  **Rust spike, 2026-12-14** (`clovy-spikes/dot-direct`, outside this repo,
  4.8 MB release binary, only crates already in `src-tauri/Cargo.lock`): a
  fresh device-code sign-in with Clovy's own tokens, then one question to the
  Dot. Live socket subscribed in 0.1 s (`wss://ws.chatgpt.com`, `connect` +
  `subscribe` to `calpico-chatgpt-messaging`); the send POST took 8.2 s to
  confirm; then `calpico-message-add`, read and read-receipt signals,
  `calpico-is-responding-heartbeat` every ~1 s while Dot worked (this can
  replace today's 2 s working-status polling), and Dot's reply as
  `calpico-message-add` 6.3 s after the send. So the whole Dot message path
  needs no bridge, no Matrix server and no web session: Dot sign-in can be
  device code plus a standard refresh. Clovy must hold its own refresh token
  rather than share `~/.codex/auth.json`, because OpenAI rotates refresh
  tokens on use. Port from a written protocol description, not by
  translating the AGPL code, since Clovy is MIT.
- **Dot's protocol.** The Go bridge (mautrix-go based) is the only working
  reference, and Clovy runs a patched build whose source isn't in this repo.
  Stage 5 should start with a short spike: one account sends and receives
  through `backend-api/messaging` + `/celsius/ws/user` with no bridge. If that
  fails, keep the Go bridge for Dot, but talk to it directly and drop Synapse.
  That alone saves 116 MB.
- **Grok's protocol** is private to its SDK and may change with its versions.
  Pin the tested SDK version, and port with a recorded set of request and
  response fixtures.
- **Slack sending as you.** Today's composer webview sends from your real Slack
  session. `chat.postMessage` with your user token also sends as you; check it
  looks the same in the thread before deleting the webview.
- **Linux.** The deb/rpm builds use system Python today. The Rust core makes
  Linux simpler, but iMessage stays macOS only.
- **Rewrite risk.** Stage-by-stage with forwarding means there is never a
  big-bang switch, and any stage can stop with Agent Hub still covering the rest.
- This changes the app's shape for a long time, so record the decision as an
  ADR once it's made.

## 7. Decisions needed

1. Which option: A (Rust in the app), B (slim Python), or C (Node).
2. Background behaviour: menu bar + keep running on close + notifications, and
   whether "Open at login" is on by default.
3. Whether to start with stage 0 (background + store) or with the size win
   (the Dot spike).
- Stage 6, batch 1: the core answers every request itself and forwards nothing to
  Agent Hub (new `desktop/src/base/`: session token, bug report, static `dist/`,
  `clovy.log` with a panic hook, status base, events, microphone access, the
  transcribe 503). Gate: 451 Rust tests, clippy and fmt clean, Python OK, vitest
  only the 3 known failures. Checked in the dev app: window loads with every agent,
  status merges Dot, Grok, Fo, Slack and iMessage, `/api/events` streams, removed
  routes are 404, bug report preview matches Agent Hub's (no home path), `clovy.log`
  is 0600. Agent Hub still starts but nothing talks to it. Next: batch 2, delete
  Agent Hub, Python and the shell's hub code, then the packaged check and release.
- Stage 6 (Agent Hub and Python): done. `agent-hub/` is deleted, the shell starts only
  the core (`start_packaged_core` needs only `Resources/dist`), the dev launcher waits
  for Vite only, and neither packager bundles Python; both fail the build if
  `agent-hub`, `runtime` or `python3*` reappears. Gate: 452 Rust tests, clippy and fmt
  clean, vitest only the 3 known failures. Dev: no Python and nothing on 4393, every
  agent as before, bug report preview shows the agents and "No recent errors".
  Packaged Mac app: 24 MB (dmg 9.7 MiB, was 56 MiB), window served by the core at
  4391 with CSP, COOP/COEP and the session cookie, immutable assets, `localhost`
  Host refused, statuses as in 0.2.8, quit leaves no process. Goal met: one Rust
  process, no Node, Python, Go or Synapse. Released as 0.2.9.
