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

## Older Dot messages in Clovy Desktop

The desktop inbox offers **Load older messages** when it detects the history-enabled local Dots bridge. To rebuild that bridge, check out `9da78ab5e6c4` from [Beeper’s Dots repository](https://github.com/beeper/chatgpt-dots), apply `dot-history.patch` with `git apply`, and build with the upstream `build.sh`. Install the resulting executable as `chatgpt-dots-history` alongside `chatgpt-dots` in `~/Library/Application Support/Mossline/runtime` and restart Clovy. The history reader uses the existing linked Dot and leaves the live Matrix checkpoint intact.

For **Watch browser**, apply `dot-computer.patch` after `dot-history.patch`. Build with the same script and install the result as `chatgpt-dots-clovy` in the runtime directory. Clovy prefers this executable and exposes the viewer in the linked Dot conversation. The bridge negotiates the video session through the authenticated Dot room. Clovy receives the video directly over WebRTC, and leaving the viewer closes the connection.

For **profile editing**, also apply `dot-profile.patch` (after the other two) before building `chatgpt-dots-clovy`. It adds `GET`/`PATCH /v3/clovy/profile/{room}`, which reads and changes Dot's name and character through ChatGPT's own `PATCH /backend-api/tbo/{id}`, and re-reads Dots' names and looks every 20 seconds. A character is one of the ready-made characters in the installed ChatGPT app (`dot_characters.py` reads them and their portraits from its bundle; the portrait is uploaded as the saved picture), or the user's own design, which Clovy keeps with its picture in `clovy-kept-characters.json` before replacing it. ChatGPT only accepts look changes for Dots on an active plan. The editor UI for characters is not built yet. Grok bots are renamed and restyled through Nuncio's gateway `updateAgent` (`grok_profile.mjs`).

For **questions and confirmations in older history**, apply `dot-cards.patch` last. It makes `GET /v3/clovy/history/{room}` keep what an older question asked (its options and the one you chose) and how a confirmation ended, instead of only their text, and reads older history with whichever linked account owns the Dot room (the original patch refused when more than one Dot account was linked). Live questions and confirmations need no patch: they arrive as Matrix polls, and Clovy answers them with a poll response that the bridge passes to ChatGPT.

For **experimental Dot voice**, apply `dot-voice.patch` after all the patches above, then rebuild `chatgpt-dots-clovy`. The local composer requests microphone access and negotiates WebRTC with ChatGPT's `POST /backend-api/tbo/{dot_id}/voice/calls`; the bridge attaches and stops the returned call. The app sends a JSON object containing `sdp` and `instant_connect: true`. A signed-in browser control returned HTTP 201 and attached/stopped with HTTP 200, including a no-cookie Bearer-authenticated browser request. Clovy's Bearer-authenticated bridge still receives HTTP 409, `The main Orbit task is paused`, without a call ID. The browser Dot profile currently reports active with both pause flags false, so microphone permission is not the cause and the Orbit response remains unexplained. The endpoint is private and version-sensitive; Clovy voice call creation is not yet verified.

## Checks

```sh
node --check inbox.js
node --check grok_voice.js
node --check grok_voice_worklet.js
node --check grok_voice.mjs
node --check dot_voice.js
node --check orb.js
node --test test_orb.cjs
node --test test_grok_voice.cjs
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest -v test_inbox_server
```
