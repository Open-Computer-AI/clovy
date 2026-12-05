# Mossline build plan

The [technical HTML plan](output/html/mossline-technical-plan.html) specifies the files, API and SQLite contracts, connector commands, and acceptance tests.

The desktop base is a local Clovy source checkout at `/Users/saksham/Documents/ChatGPT/Mossline Desktop`, branch `codex/mossline-desktop`, based on `8fed7acb51622d36bfaaa056f43931015dfd5d72`. The fork now has a focused React Home, four conversations, Connections and Appearance settings, sample setup, and a one-window Tauri entry. Its `MOSSLINE.md` has the local run and verification commands. The first Mossline HTML build and walkthrough provide an interaction reference.

Mossline puts your existing Instinct, Fo, ChatGPT Dot, and Grok Bot conversations in one inbox. Develop and use it locally in a **Tauri desktop development window** before packaging. Use **Computer Use** for the native window and the **Codex in-app browser** for any browser-only preview or sign-in. Package **Mossline.app** for Finder and the Dock after the pilot passes. The inbox service, data, and connectors run on this Mac.

## What ships in v1

- One inbox with four agent conversations, last-message previews, unread indicators, and search over locally available history.
- A transcript and composer with a clear destination, per-agent drafts, and honest status for sending, reconnecting, and uncertain delivery.
- Incoming replies and later updates appear without refreshing the page. Recent history remains readable when a connector is unavailable.
- Clovy-style setup checks for existing connections and gets the user into the first verified chat. The same Connections panel shows the source chat, latest sync, and the specific action needed when a connection stalls.
- Text first. Slack threads, Muse, LinkedIn, X, voice and richer cards can follow once ordinary chat works across all four agents.

## Clovy source scope

| Area | Desktop v1 |
| --- | --- |
| UI to keep | Clovy’s Home transcript surface, exact light and dark gradient, Sage palette, Home composer and its wrapping behavior, conversation sidebar styling, expandable activity rows, and onboarding chrome. Use Mossline branding and the Libraries.dev orb for visible waits. |
| Frontend to replace | Use a focused React inbox in `src/main.tsx` with four conversations. Extract the Home view and composer from `src/components/agent/AgentWorkspace.tsx`. Wire them to Mossline’s conversation and draft state in place of Clovy sessions, model selection, billing, and run dispatch. |
| Startup and build | The active path is `src/main.tsx`, `vite.config.ts`, `scripts/mossline-desktop.mjs`, and the lean crate in `desktop/`. The guard wraps the dev runner, which compiles the one-window host and manages Vite and the Python inbox service. The old Clovy API, HUDs, extension, updater and agent helpers are outside this path. |
| Features outside the pilot | Model picker, Clovy account and billing, dictation and microphone capture, meetings and notes, local agent execution, computer-control helpers inside the app, projects, routines, skills, extension, and companion sync. Developer QA can still use Computer Use on the window. |

Cut the imports, command registration, build hooks and startup services first. Verify the one-window pilot launches and only then prune the now-unreferenced modules. Use a Mossline bundle identifier, app data path and capability list, and keep upstream license notices. [Clovy source and license](https://github.com/open-software-network/os-clovy/tree/8fed7acb51622d36bfaaa056f43931015dfd5d72) · [Agent Workspace](https://github.com/open-software-network/os-clovy/blob/8fed7acb51622d36bfaaa056f43931015dfd5d72/src/components/agent/AgentWorkspace.tsx) · [Tauri bootstrap](https://github.com/open-software-network/os-clovy/blob/8fed7acb51622d36bfaaa056f43931015dfd5d72/scripts/tauri-before-dev.mjs)

## Local runtime and resource use

- Keep Clovy’s React/Vite frontend and Tauri system web view. During the dev pilot, one runner manages the Tauri window, Vite, and one local Python inbox service. Vite proxies the inbox routes to loopback. The service requires its existing session cookie and an exact allowed origin for writes. Verify that the process starts once, passes a readiness check, and exits when the app quits.
- Use one local inbox SQLite database for normalized messages, confirmed chat IDs, unread state, and sync positions. Start the single-user Synapse trial with its own SQLite database. Keep the Dots bridge as a separate local process registered with Synapse. Synapse serves Dot only. [Synapse installation](https://element-hq.github.io/synapse/latest/setup/installation.html) · [Dots bridge setup](https://github.com/beeper/chatgpt-dots/blob/main/docs/README.md)
- Use one iMessage reader for Instinct and Fo and one sync loop per provider. Prefer a verified event feed. If a connector needs polling, use bounded incremental reads and back off when idle or offline. Use the existing Nuncio CLI path for initial Grok validation and switch to a long-lived watcher if the incremental feed is reliable. Reopening the inbox reuses the same connector processes.
- Stream updates from the local service to the UI. On reconnect, reload the local snapshot and resume events. Page older messages. Closing the inbox window can leave the app and sync active. Quitting the app stops its workers.
- During the pilot, measure process RSS, CPU, disk growth, and upstream request cadence with all four connectors idle, during active sends, and after waking from sleep. Keep UI and connector measurements distinct. Run Mac builds and new dev stacks under the existing RAM guard with one guarded job at a time and keep the CSV. Use the pilot measurements as the baseline for the packaged app.

## Connectors and sign-in

| Agent | Local connection | Your step when ready | Proof required |
| --- | --- | --- | --- |
| Instinct | Standalone iMessage connector on this Mac | Keep your existing Apple Messages account signed in. Approve the connector’s macOS permissions if prompted and confirm the existing Instinct chat once. | Resolve one existing direct iMessage chat and verify recent history, a fresh send, and its reply with Beeper Desktop closed. |
| Fo | Same standalone iMessage connector | Confirm Fo’s existing iMessage chat. We already have the contact from the screenshot. | Pin that exact chat ID and verify history, send, and reply. An ambiguous match disables sending until resolved. |
| ChatGPT Dot | Local Dots bridge registered with local Synapse | Sign into the ChatGPT account that owns your primary Dot when the compatible sign-in flow is ready. | Confirm the right Dot, a fresh reply, a later update, and recovery across restart. Show the date history begins because the bridge starts collecting at link time. |
| Grok Bot | Local Nuncio and its macOS Keychain session | Reuse the existing sign-in where valid. If expired, finish Nuncio’s normal sign-in when prompted. | Verify account and bot, read history, then prove a fresh reply when usage is available and recover a later update after reconnecting. |

The prototype already displayed live history for Instinct, Fo, and Grok. The iMessage round trips were through Beeper Desktop. Standalone iMessage access still needs its own proof. The Dots bridge’s published setup uses Beeper’s sign-in flow, so a compatible login on our Synapse instance is the first Dot milestone. Preserve normal provider sign-in checks, keep credentials with the connector or Keychain, and scope inbox sync to the four confirmed conversations. [Standalone iMessage setup and macOS permissions](https://github.com/beeper/platform-imessage#usage) · [Dots setup and login](https://github.com/beeper/chatgpt-dots/blob/main/docs/README.md) · [Dots capabilities and history limits](https://github.com/beeper/chatgpt-dots#features) · [Nuncio setup](https://github.com/Nuncio-hq/grokbot-cli#install)

## Build order and acceptance

### 1. Launch a slim local desktop inbox

- [x] Preserve the sample inbox and recording as an interaction reference and prepare the pinned local Clovy checkout.
- [x] Add the focused React entry with Home and Settings. Route startup through a slim one-window Tauri host.
- [ ] Restore the pinned dependencies and run a guarded local Tauri development window with four sample chats.
- [ ] Use **Computer Use** on that window. Check the Home gradient, type and spacing, keyboard navigation, long replies, chat selection, drafts, and light and dark appearance. Use the in-app browser only for browser surfaces.
- [ ] Verify the one-window app starts and quits, only the retained process tree is present, and the new data directory is separate from any existing Clovy installation.

### 2. Put the existing iMessage conversations through the new inbox

- [ ] Extend the local Python app with a provider interface for connection status, incremental reads, and sending. Reuse the current API where its behavior fits. Build the first adapter around the installed standalone iMessage CLI and pin Instinct and Fo to confirmed chat IDs.
- [ ] Add the SQLite store and UI event stream. Store incoming messages by provider, conversation ID, and provider message ID. Commit each batch and its sync position together. If a feed has no durable cursor, reconcile a bounded overlap using stable IDs.
- [ ] Verify duplicate events, reconnect catch-up, provider outage isolation, and exact destination checks. A send with an uncertain outcome shows a pending check and is reconciled against upstream history before any manual retry. With consent for live test messages, verify one fresh send and reply per agent with Beeper Desktop closed.

### 3. Connect Grok and Dot

- [ ] Wire the existing Nuncio transcript and send path through the same adapter. Treat a queued receipt as distinct from a reply. Confirm the target Grok bot, then exercise history, a fresh round trip, later updates, and reconnect with the existing Keychain-backed login.
- [ ] Start local Synapse and register the Dots appservice on loopback. Verify the local provisioning flow before requesting ChatGPT sign-in. Bind the confirmed Dot room, consume Matrix events incrementally, and check a round trip, later update, and replay after restart.
- [ ] Expose per-agent health and next steps in Connections. A failed sign-in or an upstream limit affects only that agent.

### 4. Use the live inbox and refine it

- [ ] Use the **local desktop development window** for ordinary chats with all four agents. Refine the appearance and the daily flow using real conversations, especially long replies, switching between unread chats, and the composer.
- [ ] For each agent, confirm the right conversation, recent history where available, a fresh send and reply, a later update, and catch-up after a disconnect or service restart. Check Mac sleep and wake, duplicate-free recovery, and draft persistence.
- [ ] Record idle and active resource measurements. Verify that a second view reuses the existing workers and tune any connector whose polling, repeated CLI launches, or resource use stands out.
- [ ] Complete the pilot when all four routes pass, resource use is acceptable on this Mac, and you’re happy with the interface and the day-to-day flow.

### 5. Package Mossline.app after the pilot

- [ ] Bundle the same Tauri app and retained local service. Open from Finder or the Dock and reuse the pilot’s saved conversations and drafts.
- [ ] Use **Computer Use** on the Mossline window for desktop QA. Check Finder launch, macOS permission prompts, window sizing, close and reopen, quit and relaunch, and clean shutdown of managed processes. Repeat the conversation smoke tests and compare resource use with the pilot baseline.
- [ ] Document launching Mossline.app, quitting it, and reconnecting an account.

## Baseline verification

The earlier HTML pilot passed the JavaScript checks and eight focused tests, and its sample iMessage setup and Fo reply were captured in Codex. The Clovy checkout is staged. The lean Tauri window, standalone live round trips, local Dot sign-in, and desktop resource measurements are implementation milestones.
