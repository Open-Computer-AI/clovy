# Grok port contract (stage 4: Grok into the Rust core, Node out of the app)

Read-only survey, 2026-12-14, tree at `af269cae` (v0.2.5). Paths are repo-relative unless they
start with `~` or `$GB` = `~/Library/Application Support/Mossline/runtime/grokbot/node_modules`
(the installed grokbot runtime; its code was read, no credentials or chat data were read).
"In-repo" = stated by repo code/docs; "SDK" = read from grokbot-core 0.5.1 (MIT) source; "inferred"
= not verified live, check with a recorded fixture before relying on it.

## 0. Shape of today's path

window `fetch /api/*` -> Rust core (`desktop/src/core.rs:140-178`, forwards anything Dot does not
claim) -> Agent Hub `inbox_server.py` (Python) -> `grok_nuncio.Nuncio` ->
(a) the warm Node worker `bridge_worker.mjs` (JSON-RPC over stdin/stdout NDJSON, started by
`bridge_core.NodeBridgeWorker`, `bridge_core.py:486-660`) which imports grokbot-core from the
grokbot runtime, or (b) when the worker is missing, a cold `node grok_<x>.mjs <cli>` per call, or
(c) the `grokbot` CLI itself (a Node script) for `agents`, `send`, `answer`, `approve`, `deny`,
`vnc`, `login`, `logout`, `tail`. Everything ends at `https://api2.cursor.sh/aiserver.v1.GrokBotService/<Method>`
(SDK `server-transport.js:6,15`).

Routes are only live when Agent Hub was started with `MOSS_DOT_NATIVE_KEY` and a grokbot
executable exists (`inbox_server.py:1388-1398`). Gate on every route (`inbox_server.py:852-919`):
Host must be the window origin or the internal host (403 "Open the inbox using its loopback
URL."); cookie `inbox_session` must match (403 "Open Clovy to start a local session.", 400 on a
bad cookie header); every POST needs `Origin` in write origins (403 "Send requests must come from
Clovy."). The Dot core already reimplements this gate; reuse it.

JSON bodies (`read_body`, `inbox_server.py:1313-1326`): `Content-Type: application/json`,
`0 < Content-Length <= 70000` (16 MiB for `/api/transcribe`), else 400 "Send a small JSON
object."; bad JSON 400 "The JSON request is invalid."; non-object 400 "Send a JSON object.".

Error mapping (`inbox_server.py:1266-1277`): `InboxError(msg, status)` -> `{error}` with status
(default 409); every `GrokError` -> 409 `{error}`; `URLError/TimeoutError/OSError/KeyError/
ValueError` -> 502 "The connector could not complete this request. Check the conversation before
retrying a send."; unknown path 404 "This inbox route does not exist.". The window shows
`data.error` (`src/mossline/useInbox.ts:168-189`), and treats a non-JSON reply as "The local inbox
service is unavailable.".

## 1. HTTP routes the window calls that Grok code serves

Route ids: `grok` = the primary bot, `grok-<uuid>` = every other bot (lowercase hex UUID, regex
`grok-[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}`, `inbox_server.py:68`; Rust copy
`desktop/src/dot/routes.rs:820`). Not numbered by index: the id is the bot's `agentId`.
`Nuncio.route` / `resolve` (`grok_nuncio.py:596-607`): `grok` <-> `self.agent`; an unknown bot ->
409 "This bot is no longer available in Nuncio." (for `grok`: the current state detail, e.g.
"Select an exact bot name or ID for Nuncio.").

### 1.1 `GET /api/status` (shared; Grok part)
Consumer `useInbox.ts:481-512`. Fields Grok adds (`inbox_server.py:588-599,647-652`):
- `statuses.grok = {label, detail, ready}` from `Nuncio.connection()` (states below).
- per bot route: `statuses[route] = {label:"Connected", detail:"Using your existing local Nuncio
  sign-in.", ready:true, feed:<node available>, attachmentLimit:20971520}` (attachmentLimit
  only when Node exists). For the primary this overwrites `statuses.grok`.
- `grokBots: [{id: route, name}]` (`grok_nuncio.py:599-601`), name default "Grok Bot".
- `grokAccounts: accounts_summary()` (1.12).
The window starts the long poll (1.3) only when a Grok status is `ready && feed`
(`useInbox.ts:509-511`) and only while not hidden.

Connection states `(label, detail, ready)` (`grok_nuncio.py:219,492-550,477-485`):
`Checking`/"Checking the local Nuncio sign-in." (start); `Connected`/"Using your existing local
Nuncio sign-in." (exactly one bot matches the selector by id or name; selector =
`AGENT_HUB_GROK_AGENT` env or "Grok Bot"); `Connected`/"Using your connected Grok account." (primary
failed but an extra account has bots: first bot becomes `grok`); `Choose Grok Bot`/"Select an exact
bot name or ID for Nuncio." (0 or >1 matches; bots still listed as `grok-<id>`); `Sign in`/"Sign in
to Nuncio to reconnect Grok Bot." (CLI stderr has `grokbot login`, `unauthenticated` or
`unauthorized`); `Connection unavailable` with "Nuncio could not reach your Grok Bot account." /
"Nuncio could not identify the Grok Bot." / "Nuncio did not return a transcript. Check the
connection and try again.". Re-probe at most every 90 s, forced by `?refresh=1`; never
automatically while `Sign in` (only `check()`), because a signed-out grokbot falls back to the Grok
Bot app's Keychain item and can raise a macOS prompt (`grok_nuncio.py:577-594`). Pinned by
`test_signed_out_grok_waits_to_be_asked_before_running_grokbot_again`.

### 1.2 `GET /api/messages/<route>` and `POST /api/messages/<route>`
Consumers: read `useInbox.ts:436-441` (`syncThread`, skipped while the long poll streams that bot);
send `useInbox.ts:1100-1105`.
- GET -> `Message[]` = `grok_messages(live_entries)` (1.13). With no live feed yet it ran
  `grokbot tail -n 50` (`inbox_server.py:684-687`); the port reads `ListGrokBotTranscriptEntries`
  limit 50 instead.
- POST JSON `{text}`: text stripped, 1..10000 chars, else 400 "Enter a message between 1 and
  10,000 characters." (`inbox_server.py:712-713`). Reply `{queued: bool, sentMessageId?}`.
  Primary-account send ran `grokbot send --json --agent <id> -- <text>` (`grok_nuncio.py:1199-1215`);
  extra account sent directly (`bridge_worker.mjs:641-655`: `SendGrokBotUserMessage`, returns
  `{queued: delivery=="QUEUED", dispatched}` with no `sentMessageId`). Errors: "Nuncio did not
  confirm the send. Check Grok Bot before retrying." (409), sign-in text above, extra account
  "Grok did not confirm the send.".
- POST `multipart/form-data` fields `file` (exactly one) and optional `text`
  (`inbox_server.py:1328-1363`): total `<= 20 MiB + 64 KiB` else 413 "Attachments must be 20 MiB or
  smaller."; payload `<= 20 MiB` (`ATTACHMENT_LIMIT`, line 54); filename 1..255 chars, no `/ \`
  or control chars, not `.`/`..`, non-empty -> else 400 "Select a non-empty file with a valid
  name."; bad parts 400 "Attach one file with an optional caption."; caption must be UTF-8 (400
  "The attachment caption must be valid UTF-8."); bad size 400 "Invalid attachment size." / "Invalid
  attachment upload."; no attachment support 415 "This connection does not support sending
  attachments.". Reply `{queued:false, sentMessageId:<uuid nonce>}`. The nonce is remembered
  (max 100) so the echoed `user-message` with that `clientNonce` gets `attachmentName`
  (`grok_nuncio.py:857-904,442-444`). Upload protocol in 3.6; error texts there.

### 1.3 `GET /api/grok/updates?after=<int>` (long poll, 20 s)
Consumer `useInbox.ts:381-421` (starts with `after=-1`). Non-integer -> 400 "Invalid Grok update
cursor.". `Nuncio.updates` (`grok_nuncio.py:842-851`): waits until `revision != after`; on timeout
replies `{revision}` only; else `{revision, reset, bots}` where `reset = after > revision || after <
reset_revision` and `bots` holds every bot changed after `after` (all bots on reset), keyed by
route: `{messages?: Message[] (from entries), profile?: {shape, color}, activity?:
"idle"|"working"|"waiting"|null, streaming?: bool}` (`inbox_server.py:1146-1158`). `publish()`
bumps revision only when a field changes. Window: a bot with `messages` is "streaming"; a bot update
without messages ends streaming and triggers `/api/messages` (useInbox.ts:400-405).
Pinned by `test_grok_feed_exposes_current_activity_and_preserves_history_on_reconnect`.

### 1.4 `GET /api/<route>/history?before=<seq>`
Consumer `useInbox.ts:1014-1031` (before = oldest `seq` it has). `before` must be ASCII digits else
409 "Choose a point in the conversation to load before.". Reads 50 rows before seq
(`grok_reader.mjs:142-151`), reply `{messages: grok_messages(rows), more: rawCount >= 50}`.
Rows kept in `older_rows[agent]` (cap 2000, oldest dropped) so cards/files on old pages resolve.
Bad page 409 "Grok sent older messages Clovy could not read.". Timeout 60 s -> "Grok did not answer
in time. Try again.".

### 1.5 `POST /api/<route>/card` `{entryId, action, value?}`
Consumer `useInbox.ts:1034-1037`. Body keys subset of `{entryId, action, value}`, `entryId` string,
`action` in `answer|dismiss|approve|session|always|deny`, `value` string, else 400 "That answer is
not one Clovy can send." (`inbox_server.py:1201-1208`). `resolve_card` (`grok_nuncio.py:1017-1048`):
row must be a known open card with an `ask`, else 409 "That card is no longer waiting for you.";
- ask `question` + `answer` + non-empty value (<= 4000 chars stripped, else "That answer is too
  long. Shorten it and send it again.") -> CLI `answer --agent A --card E -- <value>`
  -> RPC `RespondGrokBotWidget {agentId, entryId, value}`; reply `{accepted, refusal?}`.
- ask `question` + `dismiss` -> `DismissGrokBotWidget {agentId, entryId}`.
- ask `approval` + `approve|always|deny` -> CLI `approve|deny --agent A --card E --yes [--always]`.
  `session` is refused ("Answer this one in Grok's app.") because Grok has no per-chat approval
  (pinned by `test_a_session_approval_is_refused_not_turned_into_a_single_approval`).
- anything else (owner cards) -> "Answer this one in Grok's app.".
CLI failure -> "Grok did not take that answer. The card may have closed; check the chat."; timeout
30 s -> "Grok did not confirm the answer. Check the chat before trying again.". Reply `{ok:true}`.
What the CLI does for approve/deny (SDK `governance-card-handlers.js:72-111`,
`governance-resolutions.js:14-44`, `governance-cards.js:31-50`): re-reads the last 50 rows,
finds the open card by entryId (positional cards dropped), refuses to approve an owner-only
auto-review card (phone call, bot share), then
`ResolveGrokBotAutoReviewApproval {agentId, requestId: message.approval.requestId, resolution:
"GROK_BOT_AUTO_REVIEW_APPROVAL_RESOLUTION_APPROVED|_ALWAYS|_DENIED", approvalPlatform:"desktop"}`
or `ResolveGrokBotLocalToolPermission {agentId, entryId, requestId: message.ask.requestId,
resolution: 1 once|3 always|2 deny}`; reply `{dispatched, refusal?{message, failureCode}}`.
For an allowed local-tool permission the CLI first writes `~/.grokbot/local-tool-approvals.json`
(the Grok Bot Mac daemon reads it) and removes it if the server refuses. Both resolve methods are
tagged "sensitive" (client-side safety table; CLI passes `confirmed` via `--yes`). Cached open-card
rows keep only `ask`, not `requestId`, so the port must re-read the row from upstream as the CLI
does. Extra-account bots: refused with `EXTRA_ACCOUNT_ONLY` (1.14).
Pinned by `test_grok_open_cards_are_answered_through_the_cli_and_only_when_clovy_may`.

### 1.6 `POST /api/<route>/file` `{entryId}`
Consumer `useInbox.ts:1039-1041`. Body must be exactly `{entryId: str}` else 400 "Choose one file to
open.". Row (live or older) must be a bot reply attachment (`reply.path`, `reply.fileName`) or a
user attachment (`raw.file_path`, `raw.file_name`) whose path matches
`/home/box/agent-data/agents/<this agent>/(assets|attachments)/<name>` (no `.`/`..`), else 409
"Clovy cannot open this file. Open it in Grok's app." (`grok_nuncio.py:1050-1062`). Read via 3.5
(timeout 180 s), written by `local_files.open_private_file` to
`SUPPORT/grok/files/<sha256("<agent>/<entryId>")[:24]>/<safe name>` (0700 dirs, 0600 file),
quarantined with `xattr -w com.apple.quarantine 0081;<hex time>;Clovy;`, then `open` (OPENABLE
suffix) or `open -R`. Reply `{name: safeName, opened: bool}`. The Dot core already has this opener
(`desktop/src/dot/service.rs:1237,1734-1745`). Pinned by
`test_grok_files_download_only_the_bots_own_files_and_never_run_them`.

### 1.7 `GET|POST /api/<route>/profile`
Consumers `AgentEditor.tsx:88,117` (GET), `AgentEditor.tsx:198` (POST). Path regex
`/api/(grok(?:-[0-9a-f-]{36})?)/profile` (`inbox_server.py:1185`). GET reply cached 120 s per bot.
POST body: any of `name`, `avatarShape`, `avatarColor` (strings; other keys ignored); none or a
non-string -> 409 "Send a name or an avatar." (`grok_nuncio.py:916-921`). Validation
(`grok_profile.mjs:204-222`): name trimmed, whitespace runs collapsed, 1..40 code points, no control
chars -> "Use a name of 1 to 40 characters."; shape in `blob pebble squircle tablet wedge hex cloud
teardrop` -> "Unknown Grok avatar shape."; color in `brown red orange yellow green cyan blue violet
magenta gray black` -> "Unknown Grok avatar color.". No change -> no write. Write via the Box
gateway (3.7): `listAgents`, `updateAgent {id, profile: {...current, ...change}}`, re-`listAgents`;
mismatch -> "Grok accepted the change but does not show it yet. Try again in a moment.". Other
failure "Grok could not update this bot." / "Grok did not answer. Try again in a moment.". Reply
`{name, avatarShape|null, avatarColor|null, profile: grokAvatar(...)}`; also renames the roster
entry and publishes `profile` on the feed; POST also clears the status cache. Pinned by
`test_grok_profile_edits_the_exact_bot_and_updates_the_roster`, `test_grok_profile.mjs`.

### 1.8 Voice: `/api/grok/voice/session|tool|end|set`
Consumers `grokVoice.ts:601` (session), `:268` (tool), `:436,443` (end, also via `fetch` keepalive),
`CallPanel.tsx:174` and `AgentInspector.tsx:276` (set). The audio itself runs in the window: it
opens `wss://api.x.ai` with subprotocol `xai-client-secret.<clientSecret>` (`grokVoice.ts:448-520`)
and the worklet `public/grok-voice-worklet.js`. No Node in the call path except setup.
- `POST /api/grok/voice/session` `{agent, voice?, language?}` (keys subset, `agent` string, else 400
  "Choose one Grok Bot for voice."). `Inbox.start_grok_voice` (`inbox_server.py:336-392`): bumps an
  attempt counter (newest start wins), calls `MintSandVoiceCallSecret {}` and
  `VoiceCallHarnessSession {agentId, agentName, spokenLanguage: language||"en"}` in parallel
  (`grok_voice.mjs:55-67`). Credential checks: `clientSecret` non-empty, `websocketUrl` is `wss:`,
  host exactly `api.x.ai`, port empty or 443, no userinfo/hash -> else "Grok returned an unsupported
  voice endpoint."; `model` string; `expiresAtUnixSeconds` finite and `> now+5` -> else 502 "Grok
  did not return a usable voice session.". Session: `instructions` string, `tools` array. Reply
  `{callId: uuid4, credential: {clientSecret, expiresAtUnixSeconds, model, websocketUrl},
  session: {instructions + "\n\nUse only tools included in this voice session. Other native tools
  are unavailable.", tools: only {end_the_call, search_conversations} declarations, voice? (the
  request's `voice` overrides), greeting? (from `greeting.direction`, <= 8000 chars),
  userFirstGraceMs? (int clamped 0..10000)}}`. Bot changed meanwhile 409 "This bot changed while Grok
  voice was starting."; replaced 409 "A newer Grok voice call replaced this one.". Worker failure
  "Grok voice could not reach the selected bot."; cold path "Nuncio could not start Grok voice.
  Check its sign-in and try again."; incomplete "Grok did not return a complete voice session.".
- `POST /api/grok/voice/tool` body exactly `{callId, toolCallId, name, input}` (`callId` 36 of
  `[0-9a-f-]`, `toolCallId` `[A-Za-z0-9_-]{1,200}`, `name` `[A-Za-z0-9_-]{1,64}`, `input` object
  <= 60000 bytes JSON) else 400 "The Grok voice tool request is invalid.". 409 "This Grok voice call
  has expired." / "This Grok voice call is no longer active."; 403 "Grok requested a tool that this
  bot did not declare."; 409 "This Grok voice tool call was already handled."; 429 "This Grok voice
  call has reached its tool limit." (512). Only `search_conversations` (`VOICE_TOOLS`) else
  "This Grok voice tool is not supported in Clovy yet.". RPC `VoiceCallHarnessTool {agentId, callId
  (Clovy's callId), name, input, line: {theyJustTalked:true, newsOwed:false, receiptOwed:false,
  alreadySpokeThisTurn:false}}` -> `{kind, output}`; kind `1|"served"|"VOICE_CALL_HARNESS_TOOL_
  OUTCOME_KIND_SERVED"` returns `{output}`, `2/3` (unknown_tool/invalid_input) return `{output: {ok:
  false, error: "Voice search failed."}}`; null output "Grok returned an empty voice tool result.";
  > 65000 bytes "Grok returned an oversized voice tool result." (`grok_nuncio.py:1162-1197`).
- `POST /api/grok/voice/end` body exactly `{callId}` -> `{ended:true}`; clears the call when it
  matches (constant-time compare).
- `POST /api/grok/voice/set` `{agent, voice}` (voice non-empty string, agent `grok|grok-<uuid>`,
  else 400 "Choose a valid Grok voice."): `SetGrokBotAgentVoice {agentId, voice}` -> `{ok:true,
  voice}`; on any failure or no worker `{ok:true, voice, localOnly:true}` (never an error).
Pinned by `test_grok_voice_pins_tools_to_the_started_bot_and_rejects_replays`,
`test_grok_voice_new_call_replaces_a_stale_one`, `test_nuncio_voice_tool_normalizes_harness_outcomes`,
`test_grok_voice_session_endpoint_requires_the_local_write_origin`, `test_grok_voice.cjs`.

### 1.9 `POST /api/transcribe` (Grok half)
Consumer `useDictation.ts:281`. The core answers it (`desktop/src/dot/routes.rs:605-690`): Dot first
unless the agent is Grok, then forwards the same body to Agent Hub; it matches the 503 text
`NO_TRANSCRIBER` = "Connect a Dot (ChatGPT) or Grok account to transcribe speech." Agent Hub
(`inbox_server.py:734-764`): body `{agent?, language?="en", wavBase64?, pcmBase64?}`; 400 "Send an
audio recording to transcribe." / "The audio payload could not be decoded." / "No audio was
recorded."; 413 "The recording is too long. Try a shorter clip." (wav > 12 MiB or pcm b64 > 16 MiB).
Grok uses only `pcmBase64` (24 kHz mono PCM16): route = agent if Grok else the primary (else first
bot); no bot -> "Connect a Grok account to use Grok transcription."; any Grok error -> 503 with its
text. Reply `{text: trimmed, provider:"grok"}`. Protocol in 3.8.

### 1.10 `POST /api/grok/computer` and `/grok-viewer/...`
Consumer `GrokComputer.tsx:16`. Reply `{url}` = `http://localhost:<public port>/grok-viewer/<key>/
index.html`, key = 32 urlsafe chars, 300 s life, at most 8 kept (`inbox_server.py:430-441`). Viewer
URL from `EnsureSandBoxWindow {windowIndex:1}` -> `{vncUrl, networkToken}` (SDK
`governance-vnc.js:11-34`; primary account fell back to `grokbot vnc --window 1 --print-url`).
Accepted only if https, port 443/none, no userinfo, host `(?:[a-z0-9-]+\.)+cursorvm\.com`, path ends
`/vnc.html`, websocket `path` same origin, else "Nuncio did not return a Grok computer viewer."; the
stored URL is rebuilt with `network_token, path, autoconnect=true, view_only=true, shared=true,
resize=scale` (`grok_nuncio.py:1301-1336`). Requests with `Host: localhost:<port>`
(`inbox_server.py:821-851`): only GET/HEAD of
`/grok-viewer/([A-Za-z0-9_-]{32})/(index\.html|(?:core|vendor)/(?:[\w-]+/)*[\w.-]+\.(?:js|wasm))`,
else 404 "Open the Grok viewer from Clovy."; expired 404 "This Grok viewer has expired.";
`index.html` is generated locally (noVNC RFB, viewOnly, scaleViewport, socket `wss://<viewer
host>/<path>` with the token, strings "Connecting to Grok's computer...", "Loading Grok's
viewer...", "Grok's computer disconnected. Go back to chat to reopen it.", "Could not load Grok's
viewer. Go back to chat to reopen it."); other assets are fetched from the viewer host with only
`?network_token=`, no redirects, 8 s, <= 4 MiB (502 "Grok viewer asset is too large."), failures
502 "Grok viewer asset unavailable."; unknown host 404 "Unknown Grok viewer asset.". Response CSP
`default-src 'none'; script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'; style-src 'self'
'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self' wss://*.cursorvm.com; worker-src
'self' blob:; frame-ancestors 'self' <write origins>; base-uri 'none'; form-action 'none'` plus
COOP same-origin, COEP require-corp, CORP same-origin. The core today forwards these; the port must
answer `Host: localhost:<port>` itself. Pinned by `test_grok_computer_uses_the_shared_viewer_and_
rejects_external_sockets`, `test_grok_viewer_keeps_the_upstream_credential_out_of_the_chat_url`,
`test_grok_viewer_allows_framing_only_by_the_clovy_origins`.

### 1.11 Inspector, routines, files, interrupt
Consumer `AgentInspector.tsx:245,285,338,363,389`. `agent` must be `grok|grok-<uuid>` (400 "Unknown
Grok bot.", or the route-specific 400 below); non-string agents never reach upstream (pinned by
`test_non_string_or_unknown_agents_are_refused`, `test_a_known_agent_still_works`,
`test_grok_inspector_route_reads_the_bot_from_the_query`).
- `GET /api/grok/inspector?agent=` -> `{routines, files, computers, tasks<=25, todos<=25,
  skills<=30, plugins<=30, memories<=25, meetings<=15, subagents<=15, emails<=10, settings{},
  analytics{}}`; no worker -> `{routines:[], files:[], computers:[], settings:{}, analytics:{}}`;
  error "Could not load Grok Bot details.". 15 parallel reads, each failure -> null
  (`bridge_worker.mjs:709-853`): `ListGrokBotAgentAutomations {agentId}` (12 s),
  `ListGrokBotAgentFiles {agentId}`, `ListGrokBotUserStoreFiles {agentId}` (12 s, or SDK helpers
  `listTeamFiles`/`listOnlyYouFiles` when present), `ListGrokBotLibraryDocs {agentId}`,
  `ListGrokBotUserComputers {}`, `GetGrokBotUserRuntimeSettings {}`, `GetGrokBotAgentAnalytics`,
  `ListGrokBotAgentTasks`, `ListGrokBotAgentTodos`, `ListGrokBotAgentSkills`,
  `GetGrokBotAgentPlugins`, `ListGrokBotUserBotMemories`, `ListGrokBotAgentMeetings`,
  `ListGrokBotSubagents`, `ListGrokBotEmailInboxes` (10 s, all `{agentId}`). Routine row:
  `{automationId, id, name|"Untitled routine", prompt, trigger, schedule, enabled, nextRunAt}` from
  `automations[].recordJson` (or SDK `parseRoutines`). File row `{section:"team"|"only-you", name,
  path, sizeBytes, mimeType, updatedAt}`; library docs join `team` with mime default
  `text/markdown`. Lists picked from `computers|sandboxes`, `tasks|items`, `todos|items`,
  `skills|workflows|items`, `plugins|items`, `memories|items`, `meetings|items`,
  `subagents|agents|items`, `inboxes|emailInboxes|items`.
- `POST /api/grok/routines/toggle {agent, automationId, enabled}` (400 "Choose a valid routine to
  toggle.") -> `SetGrokBotAgentAutomationEnabled {agentId, automationId, isEnabled}` -> `{ok:true,
  enabled, routines}`; error "Could not update that routine."; no worker "Grok routines require the
  unified bridge worker.".
- `POST /api/grok/routines/delete {agent, automationId}` (400 "Choose a valid routine to delete.")
  -> `DeleteGrokBotAgentAutomation` (destructive, confirmed) -> `{deleted:true}`; "Could not delete
  that routine.".
- `POST /api/grok/files/delete {agent, section: team|only-you, name, path?}` (400 "Choose a valid
  file to delete.") -> team: `DeleteGrokBotAgentFile {agentId, name}`, only-you:
  `DeleteGrokBotUserStoreFile {agentId, path: path||name}` (destructive) -> `{deleted:true}`;
  "Could not delete that file.".
- `POST /api/grok/interrupt {agent}` -> `InterruptGrokBotAgentRun {agentId, reason:
  "user_interrupt"}` -> `{interrupted:true}`; "Could not interrupt Grok Bot."; no worker "Interrupt
  requires the unified bridge worker.".

### 1.12 Sign-in and accounts
Consumers `GrokSignIn.tsx:30,66,95,141,155,173,245,342,352,374,388,401,421`,
`onboarding/AgentsStep.tsx:48`, `Settings.tsx:351`. State object `{state: idle|pending|linked|
failed, canReopen, detail?, removed?, accountId?}`. POSTs read and ignore a JSON body.
Primary (`grok_signin.py`, routes `inbox_server.py:61-67,989-997`):
- `POST /api/grok/signin/start`: if pending, returns it; else runs `grokbot login --json` (cwd =
  its dir), scrapes the first `https://` link from stderr (ANSI stripped, trailing `.,;:]` cut) for
  reopen; exit 0 -> `linked` + re-probe; else `failed` "Grok sign-in did not finish. Try again.";
  spawn error "Grok sign-in could not start. Restart Clovy and try again."; pending > 15 min ->
  `failed` "The Grok sign-in page timed out. Start again.".
- `GET .../status`, `POST .../open` (reopens the scraped link with `open`/`xdg-open`), `POST
  .../cancel` (kills login, `idle`).
- `POST .../signout`: `grokbot logout --json` -> `{removed: bool}` (removes only `grokbot-cli`
  Keychain item; the Grok Bot app login stays, `removed:false`), reply `{...state, removed}`;
  failure `{state:"failed", canReopen:false, detail:"Could not sign out of Grok. Try again."}`.
- `GET .../account` -> `{source: cli|app|none|unknown}` by names only: `security
  find-generic-password -s grokbot-cli` (no `-w`) else `app` if `~/Library/Application Support/Grok
  Bot/sand-secrets.json` exists (Linux: `~/.grokbot/credentials.json`, `~/.config/Grok
  Bot/sand-secrets.json`); with no Nuncio `{source:"none"}`.
- `POST .../check` -> `{ok:true}` and re-probe. `linked`, `signout`, `check` clear the status cache.
Extra accounts (`grok_nuncio.py:246-399`, `inbox_server.py:958-988`):
- `GET /api/grok/accounts` -> `{accounts: [...]}`; rows: `{id:"default", label:"Primary Grok
  account", ready:true, botsCount, canRemove:false}` (only when primary ready or has bots), then
  each extra `{id:"acct-<12 hex>", label, ready, botsCount, canRemove:true}`.
- `POST /api/grok/accounts/add/start`: new id `acct-` + 12 hex; worker `loginWithBrowser` with the
  per-account store (2.2), returns within 4 s `{state:"pending", accountId, canReopen}` (URL kept
  only if `https://`); no worker -> "Adding another Grok account needs the local Node bridge
  worker.". On success appends `{id, label:"Account <n+2>"}` to `accounts.json`, re-probes.
  Failure detail = the SDK message or "Grok sign-in did not finish. Try again.".
- `GET .../add/status` (clears status cache when linked), `POST .../add/open`, `POST
  .../add/cancel` (-> `{state:"idle", canReopen:false}`).
- `POST /api/grok/accounts/acct-<12hex>/remove` -> `{removed:true, id}`; unknown 409 "That Grok
  account is not linked."; deletes the Keychain item, stops its feed, re-probes.
Pinned by `test_grok_signin.py` (17 tests), `test_grok_sign_in_routes_need_clovys_session_and_origin`,
`test_grok_nuncio_unlimited_multi_account`, frontend `src/test/grok-sign-in.test.tsx`.

### 1.13 Transcript rows -> `Message` (the mapper to port byte-for-byte)
Two stages. `cached_entry` (`grok_nuncio.py:163-188`, idempotent) reduces a parsed SDK entry (3.4)
to what is shown and persisted; `grok_messages` (`inbox_server.py:137-244`) builds `Message`s.
`cached_entry` keeps `seq, entryId, kind, timestampMs` plus:
- `user-message`/`assistant-message` with non-blank `content`: `content`, `fromAgent`/`toAgent`
  (`{id,name}` both <= 100 chars), `clientNonce`, `attachmentName`.
- `reply` with content: `{reply:{content}}`; attachment reply with `fileName`: `{reply:{type:
  "attachment", fileName(<=255), path?}}` (path only if it is the bot's own file, `file://` cut).
- open `card`: `{open:true, cardType(<=60), ask}` where `ask` (`cached_ask`, lines 115-141) is
  `{type:"question", prompt(<=1000)|"Question", options[<=12]{label<=200, value<=1000|label},
  multiSelect, allowCustom, steps?[<=8]}` for widgets (`ruleChange` -> owner "It proposes a change
  to your approval rules"); `{type:"owner", text:"Place a phone call"|"Share this bot as a
  template"}`; `{type:"approval", title(cardDescription|summary|reason|"Approval needed"), target}`
  for auto-review; `{type:"approval", title: ask.action|"Mac permission", target}` for
  local-tool-permission; otherwise `{type:"owner", text: OWNER_CARDS[type] | "It needs you in its
  app"}` (table lines 87-99, e.g. connector -> "Connect <connector|an app>").
- closed card: widget `{cardType, message:{type, widget:{prompt, options[{label}]}}}`; approval
  `{cardType, message:{type, approval:{cardDescription, cardTarget, status}}}`; others dropped.
- `unknown` rows: only `voice-call` (`durationMs>=0`, `ending<=40`, user/assistant turns <= 80 of
  <= 2000 chars), `event` automation-changed (`action`, `automationName`), `notice` text,
  `user-attachment` (`file_name`, `clientNonce`, own `file_path`). Everything else is dropped (never
  stored: scripts, commands, raw requests).
`grok_messages`: files from `user-attachment` rows group by `clientNonce` (or entryId); a group
whose nonce matches a user-message is attached to it, else shown once as its own outgoing bubble
`{attachment, attachmentName, attachmentNames, attachmentIds}`. Positional cards (`connector`,
`scm-connect`) still open but followed by a `reply|card|assistant-message` row are hidden. Message
= `{text, id: entryId, self, timestamp: ISO UTC from timestampMs|null, seq?, event?, from?/to?
{id: route(agentId), name}, displayText?, clientNonce?, attachment...}`; `self` = user-message
without `fromAgent`. Text = content, reply content, or the event's text: open card -> prompt|title|
text with `event {...ask, type:"ask", ask: askType}`; file -> `{type:"file", name}`; closed widget
-> `{type:"choice", prompt, options[labels]}`; closed approval -> `{type:"approval", title, target,
status}`; call -> "Voice call" `{type:"call", durationMs, ending, turns}`; automation ->
"<Created|Updated|Deleted|Paused|Resumed|Changed> automation <name>" `{type:"automation", action,
name}`; notice -> text `{type:"notice"}`. Blank text rows are skipped. Outgoing text starting with
the grokbot tag `^\[(?:Project: … · )?Runtime: … (?: · Session: …)? · Job: [0-9a-fA-F]{8}\][ \t]`
(`inbox_server.py:75-78`) gets `displayText` without it.
Pinned by `test_grok_transcript_and_queued_send`, `test_grok_formats_only_leading_nuncio_headers_
on_outgoing_messages`, `test_grok_shows_calls_events_cards_files_and_bot_links_without_private_data`,
`test_grok_attachment_uses_the_exact_bot_and_retains_the_file_name_in_history`.

### 1.14 Extra-account rule
A bot whose account is not `default` must never act through the primary sign-in. Every primary-only
fallback raises `EXTRA_ACCOUNT_ONLY` = "Clovy can't do this for a bot on another Grok account yet.
Open this in Grok for that account." (`grok_nuncio.py:195,609-615`): today cards (always), computer
viewer fallback, and the cold Node paths. Pinned by
`test_main_account_fallbacks_are_refused_for_an_extra_account`,
`test_the_main_account_still_uses_its_own_sign_in`. In the port every call takes the bot's own
account's token, so cards can work for extra accounts too (a behavior gain, not a contract break).

### 1.15 Events
`Nuncio.on_change` publishes topic `grok` `{agent: route}` on Agent Hub `/api/events`
(`inbox_server.py:301-307`); the window ignores that topic (`useInbox.ts:828-845`). Replies with the
window hidden arrive through the core's `tick` (every 10 s) -> `/api/status` + `/api/messages/<id>`
from Agent Hub's in-memory feed, which keeps running while hidden. The port must keep the feed
running in the core with the window hidden and closed, and should publish on `/api/core/events`
(stage-0 rule) so a hidden window refreshes at once.

## 2. State on disk and in Keychain (what an upgrading user has)

`SUPPORT` = `~/Library/Application Support/Mossline` (Linux `$XDG_DATA_HOME/mossline` or
`~/.local/share/mossline`); `RUNTIME` = `$MOSS_RUNTIME_DIR` or `SUPPORT/runtime`
(`bridge_core.py:78-94`). Files written with `write_private_json`: temp file 0600 + rename, dir 0700.

2.1 Clovy files
- `SUPPORT/grok/accounts.json`: JSON list `[{"id":"acct-<12 hex>","label":"Account 2"}]`, indent
  2. Read leniently: invalid ids dropped, missing label -> `Account <index+2>`.
- `SUPPORT/grok/history-cache.json`: compact `{"version":4,"transcripts":{"<agentId>":{"cursor":
  {"agentId","generation","afterUpdatedSeq","sessionId":""},"entries":[cached rows by seq]}}}`.
  Restored only when version == 4, the bot is in the roster, and `generation`/`afterUpdatedSeq`
  are ASCII-digit strings (`grok_nuncio.py:401-415`). Saved cursors feed the live stream resume
  (`saved` in `feedStart`). Pinned by `test_grok_restores_verified_bots_and_merges_transcript_
  updates` (file mode 0600, no private tool data). (The comment says "Version 3"; the value is 4.)
- `SUPPORT/grok/files/<24 hex>/<name>`: downloaded bot files (1.6).
- Linux extra accounts: `~/.config/mossline/grok-accounts/<acct>.json` = `{"accessToken",
  "refreshToken"}` 0600 (`bridge_worker.mjs:74-101`).

2.2 Keychain (macOS, generic passwords, all via `/usr/bin/security`)
- Primary (grokbot's own, written by `grokbot login`, from Clovy or the user's own CLI): service
  `grokbot-cli`, account `default`, value = base64url (no padding) of JSON `{"accessToken",
  "refreshToken"}`, comment attr `grokbot-cli-access=silent|prompt`; `prompt` items have `-T ""`
  so every read raises a macOS dialog; items without the comment count as `silent` (SDK
  `auth-credential-store.js:16-147`, `keychain-items.js`). Access mode default in
  `~/.grokbot/grokbot-cli.json` `keychainAccess`. Saves use `security -i` with `add-generic-
  password -U ... -w <value>` lines < 4000 bytes. Read attributes first (no prompt), value only if
  present; a denied/locked read is an error, not "signed out".
- Extra accounts (Clovy's): service `clovy-grok-account`, account `acct-<12 hex>`, value = standard
  base64 (with padding) of JSON `{"accessToken","refreshToken"}`; saved with `security -i
  add-generic-password -U -a <acct> -s clovy-grok-account -w <b64>`; line must be < 4096 bytes
  ("These Grok credentials are too large to save in Keychain.", `keychain_line.mjs`); save is
  read back and compared ("Could not verify the saved Grok credentials in Keychain."). Note the two
  encodings differ (base64url vs base64).
- Grok Bot desktop app (not Clovy's; fallback when `grokbot-cli` is absent): file
  `~/Library/Application Support/Grok Bot/sand-secrets.json` key `cursor-accounts` (a JSON string)
  -> `accounts[active]["cursor-access-token"]` = Electron safeStorage v10 blob; key from Keychain
  service `Grok Bot Safe Storage`, account `Grok Bot Key` (SDK `keychain-token.js`). Access token
  only, no refresh token. See stop point S1.
- Port reuse: the Dot core's `Keychain`/`Vault` over `/usr/bin/security`
  (`desktop/src/dot/accounts.rs:383-600`) already does `security -i` with stdin values.

2.3 grokbot's own `~/.grokbot/` (written by the CLI on Clovy's behalf)
`jobs/` (one record per CLI send; queued sends wait here, see 3.3), `grokbot-cli.json`,
`local-tool-approvals.json` + `settings.json` (1.5), `grokbot-cli-project-routes.json`,
`grokbot-cli-protected-bots.json`, `grokbot-cli-bots-version.json`, `grokbot-cli-inbox-state.json`,
`cache/box-store/`, `usage/`. The port need not write these; it should not delete them (the user's
own grokbot CLI uses them).

2.4 Env knobs read today: `AGENT_HUB_GROK_AGENT` (primary bot selector), `AGENT_HUB_GROKBOT`
(CLI path), `MOSS_RUNTIME_DIR`, SDK `GROKBOT_API_BASE_URL`, `GROKBOT_WEBSITE_URL`,
`GROKBOT_AUTH_CLIENT_ID`, `GROKBOT_TIMEZONE`, proxy variables (SDK `proxy-config.js`).

## 3. Upstream protocol

Nothing here is documented by the vendor in-repo. The architecture doc states only "Connect-JSON
over HTTPS to api2.cursor.sh + streams" and "the SDK is MIT" (`docs/architecture/2026-12-13-
unified-agent-core.md:25-26,56,107,314`), and asks to pin the SDK version and port with recorded
fixtures. Everything below is from grokbot-core 0.5.1 source (MIT, Nuncio), itself partly
reverse-engineered from the Grok Bot Electron app (its comments say so, e.g. `auth-refresh.js:3-8`,
`auth-poll.js:3`).

3.1 Transport (SDK `server-transport.js`, `connect-frames.js`, `network-fetch.js`)
- Unary: `POST https://api2.cursor.sh/aiserver.v1.GrokBotService/<Method>`, JSON body, headers
  `authorization: Bearer <access token>`, `origin: https://cursor.com`, `user-agent: grokbot-core`,
  `content-type: application/json`. Any 2xx is success; empty body = `{}`; non-JSON is a protocol
  error. 401/403 = auth error ("...If the login is stale, run grokbot login or open the Grok Bot app
  once to refresh it."), else HTTP error with <= 300 chars of the body (tokens redacted).
- Server stream: same URL, `content-type: application/connect+json`, `connect-protocol-version: 1`,
  body = one Connect envelope (1 flag byte 0, 4-byte big-endian length, JSON). Response frames: same
  envelope; flag `0x01` compressed -> unsupported error; flag `0x02` = end-of-stream trailer whose
  optional `error {code, message}` is an error; a stream that ends without the trailer is an error.
- SDK opens one HTTP/2 connection to the backend, and falls back to HTTP/1.1 behind proxies that
  refuse h2 (`network-fetch.js:70-80`), so HTTP/1.1 is accepted by the backend (inferred from that
  fallback). The desktop's `reqwest` has no `http2` feature (`desktop/Cargo.toml:20`): HTTP/1.1
  should work; verify the live stream over HTTP/1.1 first (slice G3).
- Proxy: HTTPS_PROXY-style env honored by the SDK; decide whether the port keeps that.
- Client-side method safety table (`method-safety-table.js`, `method-safety.js:4-10`): methods
  tagged sensitive/destructive/staff-only need `confirmed:true`; this is only a local guard, never
  sent upstream. Keep the same allowlist idea: the port should call only the methods listed here.

3.2 Auth (SDK `auth-*.js`, `keychain-token.js`)
- Token source order: grokbot's Keychain pair (2.2), refreshed when the JWT `exp` (base64url
  payload) is < 5 min away or unreadable; else the Grok Bot app's decrypted access token. A resolved
  token is reused for 60 s. Extra accounts use only their own pair (app fallback disabled:
  "Secondary Grok account is not signed in.").
- Refresh: `POST https://api2.cursor.sh/oauth/token` JSON `{client_id:"KbZUR41cY7W6zRSdpSUJ7I7mLYBKOCmB",
  grant_type:"refresh_token", refresh_token}`, 15 s. 401, `error:"invalid_grant"` or
  `shouldLogout:true` = sign-in ended: re-read the store (another process may have rotated the
  pair), retry once with the newer pair, else delete the item and fail ("The saved GrokBot sign-in
  has ended..."). 403 `{error:"sign_in_policy_violation"}` = "Sign-in on this device is blocked by
  your organization's device policy.". Other failures keep the pair and use the old access token
  while valid. Success `{access_token, refresh_token?}` (old refresh token kept if not rotated);
  save failures are ignored. Refresh tokens rotate: Clovy and the user's own grokbot CLI share the
  `grokbot-cli` item, so the port must re-read before deleting, exactly as the SDK does.
- Browser sign-in (PKCE S256): verifier = base64url(32 random bytes), challenge =
  base64url(sha256(verifier)), uuid v4. Open `https://cursor.com/loginDeepControl?challenge=…&uuid=…
  &mode=login&redirectTarget=cli`. Poll `GET https://api2.cursor.sh/auth/poll?uuid=…&verifier=…`:
  404 = not yet; 200 `{accessToken, refreshToken}` = done; 403 policy as above; any other status or
  network error counts, 3 in a row fails; up to 150 attempts, delay `min(1000*1.2^n, 10000)` ms, each
  request 15 s. Then save the pair. (macOS only in the SDK.)
- API-key exchange (`/auth/exchange_user_api_key`) exists in the SDK; Clovy never uses it.

3.3 Calls Clovy uses (bodies as sent; replies as parsed)
- `ListGrokBotAgents {}` -> `{agents:[{id:"<digits>", agentId:<uuid>, kind:"GROK_BOT_AGENT_KIND_AGENT"
  |"…_ROOM", name, title?, description?, harness?, avatarShape?, avatarColor?, suggestions?,
  memberAgentIds? (rooms)}]}` (SDK `agents.js:2-84`). Only `kind` agent is a bot. agentId is
  lower-cased. Inferred bug: the extra-account probe filters raw rows with `kind == "agent"`
  (`grok_nuncio.py:522`) but the raw wire value is the enum string, so extra accounts may list 0
  bots today; the CLI path (`grokbot agents --json`) returns parsed short kinds. Verify live.
- `ListGrokBotAgentStatuses {agentIds}` -> `{statuses:[{agentId, isRunning?, live:{isRunning,
  isComposingMessage, isRetrying, awaiting (string|{reason}), hasRunningSubagents, activity{tool},
  boxHandoffRequestId, boxHandoffInstruction, lastTurnSettlement}}]}` (SDK `agent-status.js`).
  Activity = `waiting` if awaiting or box hand-off, `working` if running/composing/retrying/
  subagents, else `idle`.
- `ListGrokBotTranscriptEntries {agentId, sessionId:"", limit:50, beforeSeq?: "<digits>"}` ->
  `{generation, entries:[{seq, updatedSeq?, entryId, entryKind, body?: base64(JSON), blobHash?}]}`.
- `WatchGrokBotTranscripts` (stream) `{cursors:[{agentId, generation, afterUpdatedSeq,
  sessionId:""}], includeUnlistedAgents:true}`; frames are single-key objects: `connected
  {streamId, absoluteLifetimeMs}`, `rows {agentId, replay, entries}`, `agentState {snapshot,
  live: [status]|status}`, `heartbeat {serverTimeMs}`, `cursorTooOld {agentId}`, `cleared
  {agentId, newGeneration}`, `turnFailed {...}` (SDK `transcript-stream.js:47-102`). Server ends it
  after about 20 min; the client timeout is 20 min.
- `SendGrokBotUserMessage {agentId, sessionId:"", messageId:<uuid>, text, sentAtMs:"<ms>",
  attachmentPaths?, attachmentNames?, replyToId?, replyQuote?, language?}` + optional header
  `x-cursor-timezone: <IANA>` -> `{dispatched, delivery ("…QUEUED", "…REFUSED"), refusal?
  {message, failureCode}}`. Success = `dispatched && !delivery.endsWith("REFUSED")`. The CLI path
  (primary) also: macOS locale -> `language` (`send-locale.js:88-110`); no message tag for Clovy
  (no runtime caller, `message-tag.js:26-34`); and a local job queue: if the bot is busy (status
  plus open delegations, `job-send-snapshot.js`) the message is NOT sent, the job stays `queued` in
  `~/.grokbot/jobs`, and the reply is `queued:true`; it goes out only when a later grokbot send
  advances that bot's queue (`job-queue.js:140-170`, `command-runner-jobs.js:13-33`). Extra
  accounts send at once. See decision D2.
- `RespondGrokBotWidget`, `DismissGrokBotWidget`, `ResolveGrokBotAutoReviewApproval`,
  `ResolveGrokBotLocalToolPermission`: 1.5.
- `InterruptGrokBotAgentRun`, `SetGrokBotAgentVoice`, `SetGrokBotAgentAutomationEnabled`,
  `DeleteGrokBotAgentAutomation`, `DeleteGrokBotAgentFile`, `DeleteGrokBotUserStoreFile`, the 15
  inspector reads: 1.8, 1.11.
- `EnsureSandBoxWindow {windowIndex:1}` -> `{vncUrl, networkToken}`: 1.10.

3.4 Transcript entry parsing (SDK `transcript.js`, port exactly)
seq/updatedSeq/generation are int64 as digit strings (missing = "0"; compare as big integers;
`updatedSeq` defaults to `seq`). `body` base64 -> JSON; no body but `blobHash` -> `kind:"blob"`
(Clovy drops it). By `body.kind`: `message` with `role:"user"` -> `user-message {content,
clientNonce, fromAgent, requestId, timestampMs, isStreaming?}`; `role:"assistant"` ->
`assistant-message {content, toAgent, toAgentKind?}`; `send-message` with `message.type` `text` ->
`reply {type, content, cards?}`, `attachment` -> `reply {type, url, fileName (from file_name)}`,
`visualization` -> `reply {type, title, documentSha256}` (Clovy shows nothing for it); card types
`widget secret-request auto-review-approval local-tool-permission connector scm-connect
connector-grant user-form credential-request virtual-card-approval cookie-origin-approval
meeting-join-consent mobile-tool-permission appearance-picker email-offer` -> `card {cardType,
message, open}`. Open unless closed by the body (`respondedValue`, `widgetDismissed`,
`widgetSkipped`, `secretProvided`, `formResolution`, `credentialResolution` in
approved/denied/failed, email-offer `message.replaced`) or a `status` other than `pending` on the
message or any of its direct child objects. Anything else -> `unknown {raw: body}` (or the raw row
if the body does not decode). Agent refs: `{id,name}` object or a bare name string
(`agent-ref.js`). Entries sorted by seq.

3.5 Files (SDK-less, `grok_reader.mjs:153-168`)
`ReadGrokBotAgentAttachmentChunk {agentId, path}` -> `{totalSize}`; size must be a safe
non-negative integer ("Grok did not say how big the file is."), <= 50 MiB ("This file is larger
than 50 MiB. Open it in Grok's app."); then 1 MiB chunks `{agentId, path, offset, length}` ->
`{data: base64}`, each exactly `length` bytes ("Grok sent an incomplete file. Try again."). 20 s per
call. Non-ReaderError -> "Grok could not be reached.". Only `/home/box/agent-data/agents/<agentId>/
(assets|attachments)/<one segment>` paths (pinned by `test_grok_reader.mjs`).

3.6 Upload (`grok_attachment.mjs`, pinned by `test_grok_attachment.mjs`)
Busy check first (`ListGrokBotAgentStatuses`, 5 s): no status, active, awaiting or box hand-off ->
"Wait for Grok to finish its current turn before sending a file.". `BeginGrokBotAttachmentUpload
{agentId, sessionId:"", fileName, sizeBytes:"<n>", sha256Hex, supportsStoreAttachmentRefs:true,
supportsMultipart:false}` -> `{uploadToken, mode, useBoxReason?, put?{url, headers}}`; mode string
with prefix `GROK_BOT_ATTACHMENT_UPLOAD_MODE_` stripped, or number: `USE_BOX`=1, `SINGLE_PUT`=2,
`REFUSED`=4.
- USE_BOX: `useBoxReason` in `too_many_uploads|room_pending|team_unavailable` -> "Grok's attachment
  storage is unavailable for this chat."; else `UploadGrokBotAgentAttachmentChunk {agentId,
  sessionId, uploadId:<uuid>, fileName, totalSize, offset:"<n>", data:b64, sha256Hex}` per 1 MiB;
  each reply `receivedBytes` must equal the end offset; the last returns `path` -> else "Grok did
  not commit the complete attachment."; busy check again.
- SINGLE_PUT: `PUT put.url` with `put.headers`, body = bytes, no redirects, 45 s; URL must be
  https, no userinfo, not an IP, dotted host, not `.localhost|.local|.internal` ("Grok returned an
  unsupported attachment upload URL."); non-2xx "Grok's file store rejected the upload."; busy
  check; `CompleteGrokBotAttachmentUpload {uploadToken}` -> `{alias}` ("Grok did not confirm the
  attachment upload."); any failure after Begin -> `AbortGrokBotAttachmentUpload {uploadToken}`
  (errors ignored).
- REFUSED -> "Grok declined this attachment. Check the file type, size, and storage quota.";
  other modes -> "Open this bot in Grok to send files that require a different upload mode.".
- Then `SendGrokBotUserMessage {..., messageId: nonce, text: text||fileName, attachmentPaths:[path
  or alias], attachmentNames:[name], sentAtMs}`: throw -> "Grok did not confirm the send. Check the
  chat before retrying."; REFUSED -> "Grok refused the attachment message."; `dispatched != true`
  -> same as throw. Unary timeouts 10 s; whole call 210 s ("Grok timed out. Check the chat before
  retrying the attachment."). Generic: "Grok could not upload this file." / "Grok did not confirm
  the attachment send. Check the chat before retrying.".

3.7 Box gateway (SDK `gateway-transport.js`, `workforce-profile.js`)
`EnsureSandBox {}` (tagged writes; may start the user's cloud box, inferred) -> `{gatewayUrl
(https), gatewayToken, networkToken, gatewayPortToken}`. Headers: with a network token
`authorization: Bearer <gatewayToken>` + `x-anyrun-network-token`; else optional bearer +
`x-anyrun-port-token`. Calls `POST <gatewayUrl>/api/<method>` JSON: `listAgents {}` -> list or
`{agents}` of `{id|agentId, name, description, title?, avatarShape?, avatarColor?}`; `updateAgent
{id, profile:{name, description, title?, avatarShape?, avatarColor?}}`. On an auth error, re-run
`EnsureSandBox` once and retry. Session cached per process.

3.8 Transcription (`bridge_worker.mjs:522-626`)
Mint a credential exactly as voice (both `MintSandVoiceCallSecret` and `VoiceCallHarnessSession`).
Connect `wss://api.x.ai/...?model=<model>` with subprotocol `xai-client-secret.<clientSecret>`;
send `session.update {session:{turn_detection:null, audio:{input:{format:{type:"audio/pcm",
rate:24000}, transcription:{model:"grok-transcribe", language_hint:<lang, <=12 chars>}}}}}`; on
`session.updated` send `input_audio_buffer.append {audio: b64}` per 48000 bytes, then
`input_audio_buffer.commit`; collect `conversation.item.input_audio_transcription.delta`; finish
on `.completed` (`transcript` or the joined deltas); `.failed` or `error` -> its message or "Grok
could not transcribe that audio."; 18 s -> "Grok transcription timed out."; socket error "Grok
transcription connection failed."; early close returns the partial text or "Grok transcription
closed before finishing.". Empty PCM "No audio was recorded.". The Dot core already carries
`tokio-tungstenite` + rustls (`desktop/Cargo.toml:25-30`).

3.9 Avatar (`grok_avatar.mjs:1-29`, the documented Grok sidebar defaults, link in the file)
32-bit FNV-1a over UTF-16 code units of agentId (`hash = imul(hash ^ unit, 16777619)`, start
2166136261); `mixed = imul(hash ^ (hash>>>16), 73244475)`; `shapeSeed = imul(mixed ^ (mixed>>>13),
3266489909)`; default shape = `shapes[((shapeSeed ^ (shapeSeed>>>16))>>>0) % 8]`; `seed = (hash +
1831565813)|0`; `step = imul(seed ^ (seed>>>15), 1|seed)`; `colorSeed = (step + imul(step ^
(step>>>7), 61|step)) ^ step`; default color = colors[floor(((colorSeed ^ (colorSeed>>>14))>>>0) /
2^32 * 10)]. A set shape/color wins; `black` -> `#000`. Colors: brown #936439, red #ff263c, orange
#ff6700, yellow #ff9800, green #00c972, cyan #00bca6, blue #1084fe, violet #9159fe, magenta
#ff309b, gray #777777. Use wrapping i32/u32 arithmetic; add golden tests against the JS for many ids.

3.10 Anti-abuse / identity review (stop points)
No attestation, captcha, device-check or anti-bot header is sent by this code; there is no
Sentinel-like flow. Three things still need a decision before the port copies them:
- S1 (stop): reading the Grok Bot desktop app's token by decrypting its Electron safeStorage blob
  with the "Grok Bot Safe Storage" Keychain password (`keychain-token.js:18-57`). That is taking
  another app's secret, can raise a Keychain dialog, and yields a non-refreshable token. Users whose
  only Grok sign-in is the app (`/api/grok/signin/account` says `app`) would need one new sign-in
  if the port drops it, which conflicts with gate 4 "no new sign-in". User decides.
- S2 (review): the refresh `client_id` is the Grok Bot app's production id copied from its
  `app.asar` (`auth-refresh.js:3-8`), and every call sends `origin: https://cursor.com`. These are
  what grokbot (an MIT third-party CLI) does today and are not anti-abuse checks, but they present
  the request as the vendor's client. Port only with the user's OK; if upstream starts requiring
  anything attestation-like, stop that feature (same rule as Dot).
- S3 (review): `ResolveGrokBotLocalToolPermission` approvals also write
  `~/.grokbot/local-tool-approvals.json` for the Grok Bot Mac daemon. Either replicate exactly or
  refuse local-tool approvals in Clovy ("Answer this one in Grok's app.").

## 4. What the grokbot runtime is

- Not a binary: an npm install tree at `RUNTIME/grokbot/node_modules` (3.9 MB): `grokbot-core`
  0.5.1 (MIT, "TypeScript SDK, RPC client, live stream, and Done Rule for GrokBot workforce
  orchestration", repo github.com/Nuncio-hq/grokbot-cli), `grokbotagent-cli` 0.5.1 (MIT, the
  `grokbot` CLI, `bin: dist/cli.js`), `uqr` 0.1.3 (MIT, terminal QR codes). Needs Node >= 20.3.
- Where it comes from: not built by this repo. `scripts/package-desktop.mjs:238-282` copies it from
  `MOSS_RUNTIME_SOURCE`, `~/Library/Application Support/Mossline/runtime` or
  `/Applications/Clovy.app/Contents/Resources/runtime` on the build host, and replaces
  `.bin/grokbot` with `#!/bin/sh exec node "$(dirname "$0")/../grokbotagent-cli/dist/cli.js" "$@"`;
  `scripts/package-linux-docker.mjs:70-97` does the same for Linux. Optional: absent runtime = no
  Grok. Agent Hub finds it at `RUNTIME/grokbot/node_modules/.bin/grokbot` or
  `SUPPORT/runtime/...` (`grok_nuncio.py:21-25`).
- What the port must cover from it: transport + Connect framing (3.1), token source/refresh/PKCE
  login/Keychain store (3.2, 2.2), the agent and status parsers, the transcript parser and stream
  cursor logic (3.3-3.4), the gateway (3.7), the VNC URL builder, and, from the CLI, `agents`,
  `send` (without the job queue, see D2), `answer`, `approve`, `deny`, `vnc`, `login`, `logout`.
  Not needed: Done Rule, jobs, waits, inbox, routines editing, delegations, usage logs, MCP.
- Licence: MIT; porting the logic is fine with attribution in THIRD_PARTY_NOTICES (check
  `agent-hub/THIRD_PARTY_NOTICES.md` for an existing entry).

## 5. Existing tests to port (file: test -> what it pins)

Run today by `pnpm test:agent-hub` (`package.json:16`).
- `agent-hub/test_grok_reader.mjs`: only a bot's own assets and attachments are readable (3.5);
  a file is read in chunks and checked for size; older history pages before a seq (limit 50, more).
- `agent-hub/test_grok_attachment.mjs`: completed store alias used as the file on the selected bot's
  message (SINGLE_PUT); aborts an unfinished upload if Grok becomes busy and does not send; sends a
  Box-directed file only after all chunks reach the same bot (USE_BOX).
- `agent-hub/test_grok_profile.mjs`: keeps the rest of the gateway profile and normalizes the name;
  sends nothing when the edit matches; rejects names/avatars the sidebar cannot show.
- `agent-hub/test_grok_voice.cjs`: voice setup mints a credential and gets the bot session (both
  calls, `confirmed`); credentials reject endpoints outside xAI; tools pinned to
  `VoiceCallHarnessTool`.
- `agent-hub/test_keychain_line.mjs`: one `add-generic-password` line; refuses a >= 4096-byte line.
- `agent-hub/test_grok_signin.py` (17): login runs `grokbot login --json`; success reconnects;
  failure says so without the link; reopen uses the printed link only while waiting; no second login
  while waiting; cancel stops it and a late end changes nothing; a new start after cancel is not
  ended by the old one; 15-min expiry; sign-out runs logout and re-checks; sign-out says when the
  app's sign-in remains; sign-out stops a waiting sign-in; failed sign-out text; `account` looks only
  at names; check re-probes; missing CLI fails plainly.
- `agent-hub/test_inbox_server.py` Grok tests (lines 67-380, 684-1000): inspector route reads the
  bot from the query; attachment uses the exact bot and keeps the file name; profile edits the exact
  bot and updates the roster; transcript and queued send; leading-header `displayText`; calls,
  events, cards, files, bot links without private data; open cards answered only when Clovy may
  (argv shape, 4000 limit, refusals); files only the bot's own, never run; older history before a
  seq keeps rows for files; feed exposes activity and keeps history on reconnect; restores verified
  bots and merges transcript updates (cache 0600, version, cursor); routes only to the exact
  resolved bot; voice pins tools and rejects replays; new call replaces a stale one; voice tool
  normalizes outcomes; voice session needs the write origin; computer viewer shape and rejects
  external sockets; viewer keeps the credential out of the chat URL; viewer framing only by Clovy
  origins; signed-out Grok waits to be asked; sign-in routes need session and origin. Also
  `test_every_dot_route_and_status_is_left_to_clovys_core` (shape of the hand-off).
- `agent-hub/test_live_feeds.py`: feed that fails at once backs off; a failing account does not
  restart a healthy one; feed restarts after the worker dies; a replaced watcher stops only dropped
  accounts without the lock; Slack watch restarts after the worker dies; stream handlers hear a
  worker exit; a deliberate stop is not an exit; non-string/unknown agents refused on the five POST
  routes; session approval refused; extra-account fallbacks refused; primary uses its own sign-in.
- `agent-hub/test_bridge_core.py`: `test_node_bridge_worker_warm_rpc_multiplexing` (worker
  protocol, deleted with Node), `test_grok_nuncio_unlimited_multi_account` (accounts summary order,
  bot->account map, extra send goes to its account, removal keeps primary),
  `test_microphone_access_and_unified_transcribe_router` (transcribe routing).
- Rust already: `desktop/src/dot/routes.rs` transcribe tests (~1308-1470, 3079-3115) that fake
  Agent Hub's Grok reply; rewrite them when Grok moves in.
- Frontend (unchanged, must stay green): `src/test/grok-sign-in.test.tsx`,
  `onboarding-agents.test.tsx`, `onboarding-connected.test.ts`, `onboarding-gate.test.ts`,
  `mossline.test.ts`, `mossline-groups.test.ts`, `reply-alerts.test.ts`, `provider-logo.test.tsx`,
  `report-bug.test.tsx`.

## 6. Every other reason Node is shipped or started (goal: no Node at all)

1. Bundled `node` binary: `scripts/package-desktop.mjs:314-335` copies `runtimeSource/bin/node`
   (~108 MB arch-specific) or the build host's `process.execPath` (~233 MB universal) into
   `Resources/runtime/bin/node`, "so Grok Bot & Slack live socket work on fresh Macs". Delete this
   block. `desktop/src/main.rs:204-235,282` builds Agent Hub's PATH with `~/.nvm/versions/node/*/bin`,
   `/opt/homebrew/bin`, `/usr/local/bin` and the bundled `runtime/bin` last: remove the runtime/bin
   and nvm parts once nothing needs Node (Python still needs PATH for `open`, `security`, etc.).
2. The grokbot runtime (section 4): Node package + `#!/bin/sh exec node` launcher.
3. `agent-hub/bridge_worker.mjs`: started by `inbox_server.py:1389-1394` when `node` is on PATH;
   hosts Grok (`grok.*`, 19 methods) AND Slack Socket Mode (`slack.watchStart`, `slack.watchStop`,
   `bridge_worker.mjs:352-471,954-961`), plus `ping`. Also `bridge_core.BridgeHub.attach_worker`
   and `/api/bridges` report `nodeWorker` stats (`bridge_core.py:405-448`).
4. Cold fallbacks run with `node`: `grok_feed.mjs`, `grok_reader.mjs`, `grok_attachment.mjs`,
   `grok_profile.mjs`, `grok_voice.mjs` (`grok_nuncio.py:788,890,935,983,1082`), and
   `slack_socket.mjs` (`slack_direct.py:32,171,184-185,282,333`; error "Clovy needs its local Node
   runtime for Slack live updates."). **Slack is not Grok but needs Node today for its live
   socket**: removing Node at the Grok stage requires either moving Slack Socket Mode into the core
   in the same stage (small: `POST https://slack.com/api/apps.connections.open` with the app token,
   then a `wss://*.slack.com` socket, ack `envelope_id`, filter `events_api` by team and channel,
   emit `{thread, ts, incoming}`, 2 s..60 s backoff, 10-min silence restart, auth errors
   `invalid_auth|token_revoked|not_authed|account_inactive` stop it), or accepting Slack without
   live updates until stage 2 (a product decision, D3).
5. Linux: `package-linux-docker.mjs` bundles grokbot but no node; deb/rpm depend only on python3
   (`package-desktop.mjs:383-388`), so Grok on Linux works only with a user-installed node.
6. Not Node at runtime (no action): `agent-hub/grok_voice.js`, `grok_voice_worklet.js`,
   `inbox.js`, `orb.js`, `vendor/thinking-orbs/engine.js` are browser scripts served by Agent Hub's
   legacy page (`inbox_server.py:38-46`); `public/grok-voice-worklet.js` and the Dot character
   `runtime/app.mjs` are webview ES modules; `desktop/src/dot-login.js`, `slack-send.js` are webview
   injections; `scripts/*.mjs` are build/dev tools; `agent-runtime/` (OpenAI Agents SDK sidecar)
   belongs to the `src-tauri` notes app, not to this desktop bundle (`package-desktop.mjs:207-236`
   ships only `desktop/`, `agent-hub`, `dist`, `runtime`).
7. Deletions at the end of the stage: `grok_*.mjs`, `grok_voice.mjs`, `bridge_worker.mjs`,
   `keychain_line.mjs`, `slack_socket.mjs` (if D3 ports Slack's socket), their `test_*.mjs/.cjs`
   and the `node --test` part of `test:agent-hub`, `grok_nuncio.py`, `grok_signin.py`, the Grok parts
   of `inbox_server.py` and `bridge_core.NodeBridgeWorker`, the runtime and node blocks in both
   package scripts, the `CLOVY`-side PATH entries; keep `agent-hub/grok_voice.js` only if the legacy
   page still matters.

## 7. Decisions to record before coding

- D1 = S1 above (Grok Bot app token).
- D2: primary sends via the CLI queue locally when the bot is busy (and the window shows
  "queued"), while extra accounts send at once; nothing in Clovy drains `~/.grokbot/jobs` later.
  Suggest: the core sends at once for every account (the server itself answers `delivery: QUEUED`)
  and maps `delivery == QUEUED` to `queued:true`. This changes when a busy bot sees the message.
- D3: Slack's live socket moves with Grok (so Node really goes) or Slack loses live updates until
  stage 2.
- D4: keep `AGENT_HUB_GROK_AGENT` selection and the "Grok Bot" name rule for the primary route, so
  existing `grok` threads, read markers and caches keep their ids.

## 8. Suggested slices (smallest first, each testable offline with fakes/fixtures)

Model on `desktop/src/dot/` (accounts, chatgpt client, live, service, routes, history). Put the
switch behind `CLOVY_GROK_CORE` as Dot did; forward Grok paths to Agent Hub when off.
- G1 `grok/wire.rs`: Connect unary + envelope encoder/decoder (partial frames, end trailer, error
  trailer, compressed flag), auth/HTTP error mapping, token redaction. Tests: byte fixtures.
- G2 `grok/transcript.rs`: entry parser (3.4), seq/generation big-int strings, agent refs,
  open/closed cards, `cached_entry` + `grok_messages` + header strip, avatar (3.9). Port the Python
  mapper tests and golden avatar values from the JS. No network.
- G3 `grok/accounts.rs`: Keychain read of `grokbot-cli` (base64url, prompt-mode attribute check
  without `-w`) and `clovy-grok-account/<acct>` (base64), `accounts.json`, JWT `exp`, refresh with
  rotation re-read, 60 s reuse, sign-in-ended deletion, policy error; Linux file store. Tests: fake
  `security` (reuse Dot's `FakeSecurity`) and a fake token endpoint. Then one live read-only call
  (`ListGrokBotAgents`) over HTTP/1.1 to confirm transport.
- G4 roster + status: probe (primary by selector, extra accounts), states/texts, `/api/status`
  merge (like Dot's `with_statuses`), `/api/grok/accounts`, `/api/grok/signin/account`, signed-out
  no-auto-probe rule. Port `test_grok_nuncio_unlimited_multi_account`, status tests.
- G5 read path: `/api/messages/<route>` GET from `ListGrokBotTranscriptEntries`, history cache file
  v4 (read existing, write same shape 0600), `/api/<route>/history`. Port reader + restore tests.
- G6 live feed in the core: per-account `WatchGrokBotTranscripts` with saved cursors, rows merge,
  cleared/cursor-too-old handling, activity, profiles, 2..30 s backoff with 60 s healthy reset, one
  failing account isolated; `/api/grok/updates` long poll with revision/reset semantics; publish on
  `/api/core/events`. Tests: scripted fake stream; port `test_live_feeds.py` feed tests.
- G7 send text: `SendGrokBotUserMessage` per account (D2), nonce, receipt shape, error texts.
- G8 files: `/api/<route>/file` chunked read + Dot's opener; attachments: multipart parsing limits,
  upload state machine (USE_BOX, SINGLE_PUT with URL checks, REFUSED, abort), nonce -> name. Port
  `test_grok_attachment.mjs`, file tests.
- G9 cards: re-read row, widget respond/dismiss, approvals (S3 decision), owner-only refusals, 4000
  limit, `session` refusal. Port the card tests.
- G10 profile: gateway (`EnsureSandBox` session + retry), validation texts, 120 s cache. Port
  `test_grok_profile.mjs`.
- G11 inspector, routines toggle/delete, file delete, interrupt, voice set. Port the 400 tests.
- G12 voice session/tool/end + transcription websocket (3.8), and replace the hub hop in
  `routes.rs::transcribe`. Port voice tests; fake xAI socket.
- G13 computer: `EnsureSandBoxWindow`, viewer URL checks, `localhost` host handling, asset proxy,
  CSP/COOP/COEP headers. Port the three viewer tests.
- G14 sign-in: PKCE browser login for primary (writes `grokbot-cli` item in the same format, or a
  Clovy item; decide) and extra accounts, reopen/cancel/15-min expiry, sign-out. Port
  `test_grok_signin.py` semantics with a fake poll endpoint.
- G15 (if D3) Slack Socket Mode in the core; then delete Node: worker, `.mjs` files, runtime and
  node bundling, PATH entries; gate 3-6; measure bundle (baseline dmg 99 MiB after Dot).

## Rulings (main session, 2026-12-14)
- D1 / S1: keep reading the Grok Bot app's own sign-in (Electron safeStorage via the "Grok Bot Safe Storage" key) exactly as grokbot does today. This is parity with shipped behaviour on the user's own Mac, not an anti-abuse workaround, and it keeps gate 4 (no new sign-in). Clean-room: grokbot-core is MIT, so porting from it is allowed with attribution in THIRD_PARTY_NOTICES.md.
- S2: keep the same client_id and origin for refresh as today (parity). If the vendor ever answers with an attestation or anti-bot challenge, stop that feature and report; never imitate one.
- D2: send at once and surface the server's own QUEUED state; drop the local queue (today's local queue is never drained: a bug).
- S3: write ~/.grokbot/local-tool-approvals.json in the same format, so the Grok Bot Mac daemon keeps honouring approvals.
- D3: Slack Socket Mode moves into the core in this stage (slice G15), so Node can be deleted.
- D4: keep the `grok` primary selector and `grok-<uuid>` ids unchanged.
- Fix the suspected `kind` bug (accept GROK_BOT_AGENT_KIND_AGENT and "agent") with a test.
