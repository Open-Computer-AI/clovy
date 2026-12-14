# Mossline

Open `index.html` to try the four-agent inbox with sample conversations. In the Codex in-app browser, use `http://127.0.0.1:4391/?preview=1#instinct` when the guarded service below is running. Sample sends, drafts, and connection setup stay in the current tab. **Connections** lets you try all three provider setup paths with sample accounts.

The [technical plan](output/html/mossline-technical-plan.html) records the design sources, current implementation, and the remaining local connector and packaging work.

## Local live inbox

The first implementation uses HTML, CSS, and JavaScript with the existing Python service. It uses the pinned Libraries.dev Thinking Orbs canvas engine locally. Run from this folder when the Mac has enough memory headroom.

```sh
python3 "$HOME/.codex/benchmarks/ram-guard.py" \
  --log /private/tmp/mossline-inbox-memory.csv -- python3 inbox_server.py
```

Open `http://127.0.0.1:4391/`. Agent Hub no longer serves any connection: Clovy's Rust core serves every connector, so this page shows no connection status of its own.

## Grok

Grok is not part of Agent Hub either. Clovy's Rust core (`desktop/src/grok/`) serves every Grok route, including voice calls, files, profiles and sign-in, with the Grok Bot app's existing sign-in. This page's Grok voice script (`grok_voice.js`) talks to those core routes. Agent Hub's only Grok input is the `X-Clovy-Grok-Ready` count the core adds to bug report requests.

## Slack

Slack is not part of Agent Hub. Clovy's Rust core (`desktop/src/slack/`) serves every Slack route and runs the Socket Mode websocket, and reads the connection Agent Hub kept before (the Keychain item, or its file off macOS), so nobody connects again. Agent Hub has no Slack routes, socket or bridge entry.

The service binds to loopback and keeps nothing about any connector.

## iMessage

Apple Messages (Instinct, Fo and Boardy over iMessage) is not part of Agent Hub. Clovy's Rust core (`desktop/src/imessage/`) reads `chat.db` read-only through `/usr/bin/sqlite3`, sends with `osascript`, serves `/api/messages/<agent>`, its attachments, `/api/target/<agent>` and the Full Disk Access opener, and merges the three agents' statuses. It reads the linked chats Agent Hub kept (`imessage.json`) and its attachment cache, so nobody links again. Off macOS the core answers the same "Connect Beeper" statuses Agent Hub did; Agent Hub has no Beeper client any more. Agent Hub's only iMessage input is the `X-Clovy-Messages-Ready` list the core adds to bug report requests.

## Fo

Fo through your Fo account (Wajo) is not part of Agent Hub. Clovy's Rust core (`desktop/src/fo/`) serves every Fo account route, sign-in included, and reads the Fo sign-ins and chat data Agent Hub kept before, so nobody signs in again. Agent Hub's only input about Fo accounts is the `X-Clovy-Fo-Ready` count the core adds to bug report requests.

## Dot

ChatGPT Dot is not part of Agent Hub. Clovy's Rust core (`desktop/src/dot/`) serves every Dot route itself and talks to ChatGPT with each account's own sign-in, which it keeps in Keychain and renews. Users upgrading from Clovy 0.2.4 or earlier keep their Dots: the core imports the old Dots bridge's sign-ins once from its files. Agent Hub's only Dot input is the `X-Clovy-Dot-Ready` count the core adds to bug report requests. The core provides:

- **Load older messages** reads ChatGPT's message history before the point the Dot was linked, 32 at a time, keeping what older questions asked (their options and the one you chose) and how confirmations ended.
- **Watch browser** wakes Dot's cloud computer if needed and negotiates the view-only video session; Clovy receives the video directly over WebRTC.
- **Name and character** read and change Dot through ChatGPT's own `PATCH /backend-api/tbo/{id}`. A character is one of the ready-made characters in the installed ChatGPT app (the core reads them, their portraits and the 3D engine files from its `webview.asar`; the portrait is scaled to 512 pixels and uploaded as the saved picture) or the user's own design, which Clovy keeps with its picture in `clovy-kept-characters.json` before replacing it. ChatGPT only accepts look changes for Dots on an active plan.
- **Voice calls**: `start` posts the browser's WebRTC offer (one two-way audio track and the `oai-events` data channel) to ChatGPT's `POST /backend-api/tbo/{id}/voice/calls` and returns `{answer, callId, attachmentOwner}`. Audio then flows directly between the browser and ChatGPT's realtime service. Unless `attachmentOwner` is `voice-backend`, `attach` brings Dot's own harness into the call; `stop` ends it with its duration.
- **Working status** ("🔍 Searching the web" under Dot's name while it works) reads `GET /backend-api/tbo/{id}/activity/header`. Clovy polls it every two seconds while the Dot is replying and shows it under Dot's name and in place of the typing dots.
- **Dot's name and picture** are read from ChatGPT every 20 seconds, so a change made in a ChatGPT app shows within seconds. An unchanged picture is not downloaded again.

## Checks

```sh
node --check inbox.js
node --check grok_voice.js
node --check grok_voice_worklet.js
node --check orb.js
node --test test_orb.cjs
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest -v test_inbox_server
```
