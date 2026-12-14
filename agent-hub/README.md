# Mossline

Open `index.html` to try the four-agent inbox with sample conversations. In the Codex in-app browser, use `http://127.0.0.1:4391/?preview=1#instinct` when the guarded service below is running. Sample sends, drafts, and connection setup stay in the current tab. **Connections** lets you try all three provider setup paths with sample accounts.

The [technical plan](output/html/mossline-technical-plan.html) records the design sources, current implementation, and the remaining local connector and packaging work.

## Local live inbox

The first implementation uses HTML, CSS, and JavaScript with the existing Python service. It uses the pinned Libraries.dev Thinking Orbs canvas engine locally. Run from this folder when the Mac has enough memory headroom.

```sh
python3 "$HOME/.codex/benchmarks/ram-guard.py" \
  --log /private/tmp/mossline-inbox-memory.csv -- python3 inbox_server.py
```

Open `http://127.0.0.1:4391/`. Use **Connections → Authorize Beeper** with Beeper Desktop running and its local API enabled. Instinct and Fo use your existing iMessage chats. If Fo is unresolved, enter the number or email from its contact card. For Dot, add **ChatGPT Dots** in Beeper and sign into the ChatGPT account that owns your primary Dot.

For Grok, pass `--grokbot /absolute/path/to/grokbot` after `inbox_server.py` if the signed-in Nuncio CLI is outside your PATH. Pass `--grok-agent` with the bot's name or ID to choose one explicitly. Otherwise Nuncio uses its usual targeting rules.

When Grok is connected through Nuncio, the mic beside the composer starts a voice call with that same bot. Clovy obtains the bot's voice instructions and supported native tools through Nuncio, then mints a short-lived credential for the browser's realtime WebSocket to `api.x.ai`. Audio streams as 24 kHz PCM; conversation search returns through Nuncio, and ending the call closes the local session. This uses private, version-sensitive Grok Bot voice RPCs, so a Grok Bot or Nuncio update can change the behavior. The browser asks for microphone access when you start a call.

The service binds to loopback. It keeps Beeper approval and the Fo lookup in memory for the local session. **Disconnect Beeper** removes the local API approval without disconnecting iMessage from Beeper. Existing conversation history stays with the source connectors. This local version depends on Beeper and Apple Messages for iMessage.

## Dot

ChatGPT Dot is not part of Agent Hub. Clovy's Rust core (`desktop/src/dot/`) serves every Dot route itself and talks to ChatGPT with each account's own sign-in, which it keeps in Keychain and renews. Users upgrading from Clovy 0.2.4 or earlier keep their Dots: the core imports the old Dots bridge's sign-ins once from its files. Agent Hub's only Dot input is the `X-Clovy-Dot-Ready` count the core adds to bug report requests. The core provides:

- **Load older messages** reads ChatGPT's message history before the point the Dot was linked, 32 at a time, keeping what older questions asked (their options and the one you chose) and how confirmations ended.
- **Watch browser** wakes Dot's cloud computer if needed and negotiates the view-only video session; Clovy receives the video directly over WebRTC.
- **Name and character** read and change Dot through ChatGPT's own `PATCH /backend-api/tbo/{id}`. A character is one of the ready-made characters in the installed ChatGPT app (the core reads them, their portraits and the 3D engine files from its `webview.asar`; the portrait is scaled to 512 pixels and uploaded as the saved picture) or the user's own design, which Clovy keeps with its picture in `clovy-kept-characters.json` before replacing it. ChatGPT only accepts look changes for Dots on an active plan. Grok bots are renamed and restyled through Nuncio's gateway `updateAgent` (`grok_profile.mjs`).
- **Voice calls**: `start` posts the browser's WebRTC offer (one two-way audio track and the `oai-events` data channel) to ChatGPT's `POST /backend-api/tbo/{id}/voice/calls` and returns `{answer, callId, attachmentOwner}`. Audio then flows directly between the browser and ChatGPT's realtime service. Unless `attachmentOwner` is `voice-backend`, `attach` brings Dot's own harness into the call; `stop` ends it with its duration.
- **Working status** ("🔍 Searching the web" under Dot's name while it works) reads `GET /backend-api/tbo/{id}/activity/header`. Clovy polls it every two seconds while the Dot is replying and shows it under Dot's name and in place of the typing dots.
- **Dot's name and picture** are read from ChatGPT every 20 seconds, so a change made in a ChatGPT app shows within seconds. An unchanged picture is not downloaded again.

## Checks

```sh
node --check inbox.js
node --check grok_voice.js
node --check grok_voice_worklet.js
node --check grok_voice.mjs
node --check orb.js
node --test test_orb.cjs
node --test test_grok_voice.cjs
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest -v test_inbox_server
```
