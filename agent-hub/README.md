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

## Clovy's own Dot features

The Dots bridge is [Beeper's chatgpt-dots](https://github.com/beeper/chatgpt-dots) exactly as published (pinned at `9da78ab5e6c4`, built with its own `build.sh` and installed as `chatgpt-dots` in `~/Library/Application Support/Mossline/runtime`). It signs in to ChatGPT, keeps and renews each account's sign-in in its `bridge.db`, and carries Dot's messages, questions and confirmations through Matrix.

Everything Clovy adds on top lives in `dot_chatgpt.py`, which Agent Hub uses to call ChatGPT directly with the sign-in the bridge keeps. Agent Hub only reads `bridge.db` and never renews or writes the sign-in, so the two can't sign each other out: if ChatGPT says the sign-in expired, Agent Hub reads `bridge.db` again for the bridge's renewal and otherwise reports the failure. Before each call it checks, as the bridge does, that the Matrix room is a Dot room of the owner's linked account and that ChatGPT still says it is that Dot's one-to-one room with the signed-in user.

- **Load older messages** reads ChatGPT's message history before the point the Dot was linked, 32 at a time, keeping what older questions asked (their options and the one you chose) and how confirmations ended.
- **Watch browser** wakes Dot's cloud computer if needed and negotiates the view-only video session; Clovy receives the video directly over WebRTC.
- **Name and character** read and change Dot through ChatGPT's own `PATCH /backend-api/tbo/{id}`. A character is one of the ready-made characters in the installed ChatGPT app (`dot_characters.py` reads them and their portraits; the portrait is scaled to 512 pixels and uploaded as the saved picture) or the user's own design, which Clovy keeps with its picture in `clovy-kept-characters.json` before replacing it. ChatGPT only accepts look changes for Dots on an active plan. Grok bots are renamed and restyled through Nuncio's gateway `updateAgent` (`grok_profile.mjs`).
- **Voice calls**: `start` posts the browser's WebRTC offer (one two-way audio track and the `oai-events` data channel) to ChatGPT's `POST /backend-api/tbo/{id}/voice/calls` and returns `{answer, callId, attachmentOwner}`. Audio then flows directly between the browser and ChatGPT's realtime service. Unless `attachmentOwner` is `voice-backend`, `attach` brings Dot's own harness into the call; `stop` ends it with its duration.
- **Working status** ("🔍 Searching the web" under Dot's name while it works) reads `GET /backend-api/tbo/{id}/activity/header`. Clovy polls it every two seconds while the Dot is replying and shows it under Dot's name and in place of the typing dots.
- **Dot's name and picture** are read from ChatGPT every 20 seconds, so a change made in a ChatGPT app shows within seconds. An unchanged picture is not downloaded again.

The bridge's own Matrix copies of Dot's name and picture refresh on its own schedule; Clovy doesn't depend on them once ChatGPT has answered.

## Checks

```sh
node --check inbox.js
node --check grok_voice.js
node --check grok_voice_worklet.js
node --check grok_voice.mjs
node --check orb.js
node --test test_orb.cjs
node --test test_grok_voice.cjs
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest -v test_inbox_server test_dot_chatgpt
```
