# Dot contract for the Rust port

Repo: `/Users/saksham/Documents/ChatGPT/Mossline Desktop`. All paths below are relative to it unless absolute.
Python files are in `agent-hub/`. Line numbers were read on 2026-12-14 from the working tree (HEAD `dfec545b`).
No secret values appear here; only names, paths and shapes.

Abbreviations: `IS` = `agent-hub/inbox_server.py`, `DM` = `agent-hub/dot_matrix.py`, `DC` = `agent-hub/dot_chatgpt.py`,
`DS` = `agent-hub/dot_signin.py`, `CH` = `agent-hub/dot_characters.py`, `UI` = `src/mossline/`.

---------------------------------------------------------------------------
## 0. Cross-cutting request rules (every Dot route is subject to these)

Order inside `Handler.route` (IS:894-1496). The Rust core currently only claims `GET /api/core` and `GET /api/core/events`
(`desktop/src/core.rs:159-176`) and streams everything else to Agent Hub unchanged (`core.rs:178-204`), keeping the window's Host header.

| # | Check | Where | Failure |
|---|---|---|---|
| 1 | `Host` must be in `inbox.hosts` = {public origin netloc, private hub netloc} | IS:930 | 403 `{"error":"Open the inbox using its loopback URL."}` |
| 2 | `GET/HEAD /api/session` -> 200 `{"service":"agent-hub"}` + `Set-Cookie: inbox_session=<token>; HttpOnly; SameSite=Lax; Path=/` | IS:934-940 | - |
| 3 | `POST /api/dot/native/*` need header `X-Mossline-Native` == process secret (constant-time compare). Checked BEFORE the cookie, so no cookie/Origin needed | IS:977-1004 | 403 `{"error":"Start Dot sign-in from the desktop app."}` |
| 4 | `GET /api/dot-character/entry` and `GET /api/dot-character/<rel>` need no cookie (they are before the cookie check) | IS:1016-1043 | - |
| 5 | Everything else needs cookie `inbox_session` == the session token | IS:1045-1050 | 400 `Open Clovy to start a local session.` (unparseable cookie) / 403 same text |
| 6 | Every `POST` needs `Origin` in `write_origins` ({public origin, optional frontend origin}) | IS:1051-1052 | 403 `{"error":"Send requests must come from Clovy."}` |
| 7 | No route matched | IS:1495 | 404 `{"error":"This inbox route does not exist."}` |

JSON body rules (`read_body`, IS:1547-1560): `Content-Length` must be 1..70000 (16 MiB for `/api/transcribe`) and content type exactly JSON, else 400 `Send a small JSON object.`; invalid JSON 400 `The JSON request is invalid.`; non-object 400 `Send a JSON object.`. Routes that take no body still call `read_body()` (so the window posts `{}`): `/api/dot/accounts/<id>/remove`, `/api/<route>/computer/wake`.

Error mapping (IS:1497-1511). Every error body is `{"error": "<text>"}`:

| Exception | Status |
|---|---|
| `InboxError` (`.status`, default 409) | its status |
| `SignInError` | 400 |
| `DotError`, `GrokError`, `MessagesError` | 409 |
| `HTTPError` | 502 `Beeper returned HTTP <n>. Check the connection before trying again.` (Beeper legacy text; Dot code paths seldom reach it) |
| `URLError/TimeoutError/OSError/KeyError/ValueError` | 502 `The connector could not complete this request. Check the conversation before retrying a send.` |

Response headers (`Handler.respond`, IS:864-880): `Cache-Control: no-store` default, `Referrer-Policy: no-referrer`, `X-Content-Type-Options: nosniff`, strict CSP. JSON is `application/json; charset=utf-8` (IS:882).

Dot route ids: `DOT_ROUTE = dot(?:-[a-f0-9]{24})?` (DM:76). `dot` = primary account, `dot-<24 hex>` = other accounts. Unknown/removed route on any `/api/<route>/...` Dot route -> `DotError('This Dot account is no longer linked.')` -> 409 (DM:1085-1090).
A Dot route whose regex matches but whose method/action pair has no `if` falls through to the 404 above.

---------------------------------------------------------------------------
## 1. Routes touching Dot (method, path, params, body, handler, Python function)

### 1a. Shared routes (also serve other agents)

| Method + path | Query / body | IS line | Python that does the Dot work |
|---|---|---|---|
| `GET /api/session` | - | 934 | none (cookie + identity). The window and Tauri shell (`desktop/src/main.rs` `wait_for_hub`) call it |
| `GET /api/status` | `?refresh=1` forces a re-check (skips the 12s/4s cache) | 1291 -> `Inbox.connections` IS:585 -> `local_connections` IS:597 (Dot block IS:620-649) | `DotMatrix.connections()` DM:972, `refresh_accounts()` DM:984, `account_numbers()` DM:1066, `DotConversation.profile()` DM:280 |
| `GET /api/messages/<id>` (`<id>` = `dot` or `dot-<24hex>`) | - | 1462-1471 -> `Inbox.conversation` IS:738 (Dot branch IS:744-748) | `DotConversation.history()` DM:730 |
| `POST /api/messages/<id>` JSON | `{"text": str}` | 1462, 1478-1479 -> `Inbox.send` IS:776 (Dot branch IS:788-796) | `DotConversation.send(text)` DM:853 |
| `POST /api/messages/<id>` multipart | fields `text` (optional caption, UTF-8) and `file` (one file, <= 20 MiB, filename 1..255 chars, no `/ \ NUL ctrl`); `Content-Type: multipart/form-data` | 1472-1477, `read_attachment` IS:1562-1596 | `DotConversation.send(text, (filename, mime, bytes))` DM:853-885 |
| `POST /api/transcribe` | `{agent: str, wavBase64?: str, pcmBase64?: str, language?: str}` | 1165 -> `Inbox.transcribe` IS:811 | `DotMatrix.transcribe` DM:1092 -> `DotChatGPT.transcribe` DC:436 |
| `GET /api/events` (SSE) | `?after=<seq>` | 1288 -> `stream_events` IS:1513 | `Inbox.forget_status()` IS:352 publishes `status` when a Dot links (`dot.on_linked`, IS:316) |
| `GET /api/health`, `GET /api/bridges` | - | 1278, 1285 | `hub.register('dot','matrix-synapse',...)` IS:317-321 |
| `GET /api/report-bug/details`, `POST /api/report-bug` | `?version&commit`; `{text, agent, details?, version?, commit?}` | 1139, 1144 | `bug_report.agent_summary` reads the `statuses` map, counts ready `dot*` routes (bug_report.py:97-104) |

No other shared routes: there is NO separate unread/read-marker API and NO `/api/send`. Read state is purely client side (localStorage `readMarkers`, `UI/useInbox.ts:200`). Sending is `POST /api/messages/<id>`.

### 1b. Dot-only routes

| Method + path | Query / body | IS line | Python |
|---|---|---|---|
| `GET /api/dot/updates` | `?since=<cursor>` (<= 512 chars, else 400 `The Dot live sync cursor is invalid.`) | 1302-1307 | `DotMatrix.updates(since)` DM:1110 |
| `GET /api/dot/activity` | `?key=<activityKey>&since=<cursor>` | 1368-1376 | `DotConversation.activity(key, since)` DM:414. `None` -> 409 `{"error":"The linked Dot changed."}` |
| `POST /api/dot/accounts/<route>/remove` | `{}` | 1294-1301 | `DotMatrix.remove_account(route)` DM:1034 |
| `POST /api/dot/native/start` | header secret; no body read | 977-993 | `DotMatrix.begin_login()` DM:1310 |
| `POST /api/dot/native/finish` | header secret; `{accessToken: str, sessionToken: str}` (each 1..23999 chars) | 977-993 | `DotMatrix.finish_login()` DM:1370 |
| `POST /api/dot/native/local` | header secret | 993-1004 (`DOT_SIGN_IN_ROUTES` IS:83-91) | `DotSignIn.local()` DS:454 |
| `POST /api/dot/native/import` | same | same | `DotSignIn.import_local()` DS:466 |
| `POST /api/dot/native/device/start` | same | same | `DotSignIn.device_start()` DS:475 |
| `POST /api/dot/native/device/status` | same | same | `DotSignIn.device_status()` DS:535 |
| `POST /api/dot/native/device/cancel` | same | same | `DotSignIn.device_cancel()` DS:552 |
| `POST /api/dot/native/device/open` | same | same | `DotSignIn.device_open()` DS:545 |
| `POST /api/dot/native/window/closed` | same | same | `DotSignIn.window_closed()` DS:540 -> `DotMatrix.end_window()` DM:1324 |
| `GET /api/<route>/inspector` | - | 1215-1221 | `DotConversation.inspector()` DM:477 -> `DotChatGPT.inspector` DC:543 |
| `POST /api/<route>/computer/wake` | `{}` | 1215, 1222-1224 | `environment_status(wake=True)` DM:465 -> DC:525 |
| `POST /api/<route>/pause` | `{paused: bool}` (`bool()` coerced) | 1215, 1225-1228 | `set_paused` DM:488 -> DC:614 |
| `GET /api/<route>/older` | `?before=<cursor>` (empty = newest page; > 512 chars -> DotError) | 1316-1324 | `older(before)` DM:910 -> `DotChatGPT.history` DC:742 |
| `GET /api/<route>/archive` | - | 1325-1327 | `cached_history()` DM:900 |
| `POST /api/<route>/computer` | `{offer: str}` SDP | 1328-1330 | `computer(offer)` DM:442 -> DC:486 |
| `POST /api/<route>/voice/start` | `{offer: str}` | 1331-1333 | `voice('start', body)` DM:498 -> DC:634 |
| `POST /api/<route>/voice/attach` | `{callId: str}` | same | same |
| `POST /api/<route>/voice/stop` | `{callId: str, durationMs?: int}` | same | same |
| `POST /api/<route>/card` | `{entryId: str, action: answer\|dismiss\|approve\|session\|always\|deny, value?: str}`; no other keys (else 400 `That answer is not one Clovy can send.`) | 1334-1341 | `answer_card` DM:793 |
| `POST /api/<route>/file` | `{entryId: str}` exactly (else 400 `Choose one file to open.`) | 1342-1347 | `open_file` DM:822 |
| `GET /api/<route>/profile` | - | 1348-1352 | `editable_profile(None, cached=True)` DM:545 |
| `POST /api/<route>/profile` | `{name?: str, character?: str}` (other keys ignored; at least one of the two) | same | `editable_profile(change)` |
| `GET /api/<route>/working-status` | - | 1353-1355 | `working_status()` DM:651 -> DC:466 |
| `GET /api/<route>/kept-character` | - | 1356-1363 | `kept_picture()` DM:717 |
| `GET /api/<route>/avatar/<64 hex>` | - | 1364-1371 | `avatar(key)` DM:377 |
| `GET /api/dot-character/entry` | - | 1016-1024 | `CHARACTERS.engine_entry/list/appearances` (CH:207-224) |
| `GET /api/dot-character/<rel>` | engine file inside ChatGPT.app webview.asar | 1025-1043 | `CHARACTERS.engine_file(rel)` CH:226-248 |
| `GET /api/dot-characters/<id>.png` | `<id>` = `[a-z0-9_]{1,40}` | 1308-1315 | `CHARACTERS.portrait(id)` CH:211 |

Notes
* `<route>` in the inspector/pause/wake routes is matched by `/api/(dot(?:-[a-f0-9]{24})?)/(inspector|computer/wake|pause)` (IS:1215); the rest by the regex at IS:1316.
* The Tauri shell, not the web view, calls `/api/dot/native/*`. `desktop/src/main.rs:286-345` `hub_request` posts raw HTTP to `127.0.0.1:<window port>` (i.e. the core), adds `X-Mossline-Native`, and treats only a literal `200` status line as success; on failure it surfaces the reply's `"error"` text (<= 300 chars) or a fixed fallback. Commands: `open_dot_login` (main.rs:569, calls `start`, opens a `chatgpt.com/auth/login` webview with `desktop/src/dot-login.js`), `finish_dot_login` (main.rs:668, posts `{accessToken,sessionToken}` to `finish`, max 50000 chars), `dot_local_account/import/device_start/status/open/cancel` (main.rs:638-665; body `{}`; the reply body is passed to the web view as a string).
* Side effects the Handler adds: `native/import` and any native reply with `state == 'linked'` set `inbox.status_cache = None` (IS:999-1003); `native/finish` clears it too (IS:988-989); `accounts/<id>/remove` clears it (IS:1298-1299).

---------------------------------------------------------------------------
## 2. Exact response shapes

Types: `str`, `int`, `bool`, `obj`, `T|null`. "always" = present on every success.

### 2.1 `GET /api/status` (shared) - Dot part

Top level: `{statuses: {<agentId>: Status}, beeper: "unauthorized"|"connected"|"unavailable", grokBots: [...], grokAccounts: [...], fo?: {...}}` (IS:728-741 builds it; `fo` only when Fo is set).

`statuses` contains one entry per Dot route (`dot` always, plus `dot-<24hex>`), made by `status(label, detail, ready)` = `{label: str, detail: str, ready: bool}` (IS:134) plus, for Dot (IS:623-649):

| Field | Type | When |
|---|---|---|
| `label`, `detail`, `ready` | str, str, bool | always |
| `dotNumber` | int (primary 1; others 2.. in first-seen order, DM:1066-1083) | always |
| `canRemove` | `true` | only if the route has a bridge login (`route in login_routes`) |
| `dotProfile` | obj | when `ready`; additionally ANY route with `dotNumber > 1` gets `dotProfile.accountLabel = "Account N"` even when not ready |
| `dotProfile.name` | str (trimmed ChatGPT name) | if non-empty |
| `dotProfile.avatar` | str `/api/<route>/avatar/<sha256 hex>` | if the Dot has a picture |
| `dotProfile.appearance` | obj (ChatGPT character appearance JSON, passed through) | once fetched (`profile_cache`) and only if a dict |
| `dotProfile.activityKey` | str sha256 hex | when exactly one Dot ghost is in the room (typing source). Used only by `/api/dot/activity` |
| `dotComputer` | bool (`computer_available`, true once the bridge is up) | when ready |
| `dotLive` | `true` | when ready |
| `attachmentLimit` | int `20971520` | when ready |
| `older` | `true` | when ready and `older_available` |
| `archiveKey` | str sha256 hex of `account\0room` | when `older` |

Label/detail/ready tuples (DM:972-1031):

| Condition | label | detail | ready |
|---|---|---|---|
| startup failed | `Service unavailable` | `self.failure` text | false (only `dot` entry) |
| stack not up yet (no token) | `Starting` | `Starting the local Matrix server and Dots bridge.` | false |
| bridge call failed | `Service unavailable` | `The local Dots bridge did not respond.` | false |
| no login for slot | `Sign in` | `Sign in with the ChatGPT account that owns your Dot.` | false |
| login state `BAD_CREDENTIALS` or `LOGGED_OUT` | `Sign in` | `The ChatGPT session needs to be renewed.` | false |
| login ok, no room yet | `Waiting for Dot` | `The bridge is creating your Dot conversation.` | false |
| login ok, room found | `Connected` | `Syncing through the local Dots bridge.` or the account's `attention` text `Sign in again soon. Clovy could not renew this ChatGPT sign-in.` | true |

Legacy (Agent Hub started WITHOUT `MOSS_DOT_NATIVE_KEY`, so `self.dot is None`): `dot` falls back to Beeper-driven labels `Connect Beeper` / `Connect Dot` / `Chat unresolved` / `Connected` / `Beeper unavailable` (IS:607, 674-696). Production always sets the key (`desktop/src/main.rs:227`). Only `UI/Settings.tsx:256` reads `Connect Beeper`.

Cache: 12 s, or 4 s while any label is `Checking`, `Starting` or `Waiting for Dot` (IS:608-615). `?refresh=1` bypasses.

### 2.2 `GET /api/messages/<dot id>` -> JSON array of `Message`, oldest first, at most the newest 100

Source: Matrix incremental `/sync` + `/messages` backfill of the last 100 (DM:730-756). Message fields:

| Field | Type | Notes |
|---|---|---|
| `id` | str | Matrix event id (`$...`) live; `dot-history:<chatgpt message id>` for older pages |
| `self` | bool | live: sender == owner `@mossline:mossline.localhost` or a `@dots_human=3a...:mossline.localhost` ghost (messages typed in ChatGPT are yours). Poll cards and bridge notices: `false` |
| `timestamp` | str\|null | live: `datetime(...,UTC).isoformat()` e.g. `2026-12-01T10:00:00+00:00`; history: Go-style RFC3339 as ChatGPT gave it, fractional zeros trimmed, e.g. `2026-12-01T10:00:01.12Z` |
| `text` | str | |
| `attachment` | `true` | only when the message carries a file (`url` or `file` in content) |
| `attachmentName` | str | file name (falls back to body for file/image/audio/video msgtypes) |
| `attachmentIds` | `[str]` | live only, `[event_id]`, only when content has `url`. History messages use `attachmentNames` instead (`attachmentName` first, `attachmentNames` when more than one) |
| `event` | obj | one of the cards below; absent for plain text |

`event` variants produced for Dot (DM:1445-1540, DC:922-960):
* `{type:'notice'}`: bridge notices, ChatGPT stand-ins (`Dot sent something that opens only in ChatGPT`, `A file from Dot is no longer available`, `Dot sent a card that opens only in ChatGPT`), task cards render text `<title> · <status>`.
* `{type:'voice'}`: your own call summary (text is the summary).
* `{type:'ask', ask:'question', prompt, options:[{label,value}], multiSelect:false, allowCustom:false, skip:bool}` (open poll with `choice-N` answers; `skip` true when a `decline` answer exists).
* `{type:'ask', ask:'approval', title, always:bool, session:bool}` (open poll with `accept`; `always` = has `accept-always`; `session` = has `accept-conversation`).
* `{type:'ask', ask:'owner', text}` (open poll that cannot be answered in Clovy).
* `{type:'choice', prompt, options:[str], answer?:str}` (closed/answered question; `answer` from `Answered: <label>`).
* `{type:'approval', title, status:str}` (closed confirmation; `status` = lowercase of `Confirmation status: <x>`, default `closed`; history rows: `pending`/`declined`/...).

Dropped: `[Message deleted in ChatGPT]`, edits (`m.replace`) are folded into the original message (only if same sender), redactions remove the message, empty bodies.
Errors: `DotError('Connect your existing Dot in Settings.')` when no room yet (409); any `OSError/ValueError/KeyError` -> `DotError('Could not refresh the Dot conversation.')` (409).

### 2.3 `POST /api/messages/<dot id>`

Success: `{"queued": false}` (always `false` for Dot).
Errors:
* 400 `Enter a message between 1 and 10,000 characters.` (text not a str, > 10000 after trim, or empty with no file).
* 415 `This connection does not support sending attachments.` (multipart but `attachment_limit` is 0; Dot always has `ATTACHMENT_LIMIT`).
* 413 `Attachments must be 20 MiB or smaller.`; 400 `Invalid attachment size.` / `Invalid attachment upload.` / `Attach one file with an optional caption.` / `Select a non-empty file with a valid name.` / `The attachment caption must be valid UTF-8.`
* 409 `Dot delivery is unconfirmed. Check the conversation before retrying.` (OSError/ValueError/KeyError during send) or a DotError text: `Connect your existing Dot in Settings.`, `The Dot account changed. Check the active chat before sending again.`, `The Matrix server rejected this file size. Try a smaller file.`, `Could not upload the attachment to the local Matrix server.`
Send semantics (DM:853-885): text sent as `m.text`; a file becomes `m.image|m.audio|m.video|m.file` with `body = caption or filename`, `filename`, `url`, `info{mimetype,size}`. Text is `.strip()`ped first. The Dot route does NOT publish an event on the hub bus.

### 2.4 `GET /api/dot/updates`

Success: `{cursor: str, changed: [<route>], typing: {<route>: bool}}`.
* With `since` empty: returns immediately (timeout 0); `changed` lists EVERY watched route; `typing[route] = false` for every route.
* With `since`: long-polls Matrix `/sync` for up to 15 s (HTTP timeout 20 s); `changed` has routes whose room had timeline events or `limited`; `typing[route]` set only for routes with an `m.typing` event (true iff Dot's ghost is in `user_ids`).
Errors (409): `Link a Dot before starting live sync.` (no room anywhere), `Dot live sync paused. Clovy will try again.` (Matrix error).
Filter: timeline types `m.room.message, m.room.redaction, org.matrix.msc3381.poll.start, org.matrix.msc3381.poll.end`, `set_presence=offline` (DM:1110-1150).

### 2.5 `GET /api/dot/activity` (Matrix typing for one Dot)

`{cursor: str, typing?: bool}`; `typing` present on first call (`false`) and whenever an `m.typing` event arrived. 409 `The linked Dot changed.` when `key` does not match. Never called by the window (see 3).

### 2.6 Accounts

* `POST /api/dot/accounts/<route>/remove` -> `{"removed": true}`; 409 `That ChatGPT account is not signed in here.` / `The local Dots bridge is still starting.` / `The local Dots bridge did not respond.` / `The Dots bridge could not sign out of that account.`. Side effects: bridge `POST /logout/<login>`, `DotSignIn.forget(login)` (adds to `removed`, deletes `links.json` entry and Keychain item, DS:685-694).

### 2.7 Native sign-in routes (all POST, header secret, JSON reply)

| Route | 200 reply | Errors |
|---|---|---|
| `start` | `{"ok":true}` | 409 `The local Dots bridge is still starting.` / `Could not start ChatGPT sign-in.` / `The Dots bridge returned an unexpected sign-in step.` |
| `finish` | `{"ok":true}` | 409 `ChatGPT did not return a renewable sign-in.`, `Start ChatGPT sign-in again in Clovy.`, or the bridge's own first sentence (<= 240 chars, `login_problem` DM:1430) e.g. `No Dot is selected in ChatGPT. Pick your Dot at chatgpt.com/dots, then connect again.`, fallback `The bridge could not link your Dot. Check the ChatGPT account and try again.` A failed finish re-opens a fresh login so the same window can retry |
| `local` | `{}` when no usable Mac sign-in, else `{email: str, linked: bool}` | - |
| `import` | `{loginId: str (64 hex), added: bool}` | 400 SignInError `ChatGPT on this Mac is not signed in. Use Sign in with ChatGPT instead.`; 409 DotError `Finish or close the ChatGPT sign-in window first.` |
| `device/start` | `{code: str, url: "https://auth.openai.com/codex/device"}` (also opens that URL with `open`) | 400 `Turn on device code sign-in for Codex in ChatGPT security settings, or sign in another way.` / `Could not reach ChatGPT. Check the connection and try again.`; 409 window-open |
| `device/status` | `{state:"idle"}` \| `{state:"pending", code}` \| `{state:"expired"}` \| `{state:"failed", detail}` \| `{state:"linked", added:bool}` | - |
| `device/open` | same as `device/status` (reopens the page only while `pending`) | - |
| `device/cancel` | `{"state":"idle"}` | - |
| `window/closed` | `{"ok":true}` | - |

Exact SignIn texts (DS:38-47): `NETWORK`, `REFUSED` = `ChatGPT did not accept this sign-in. Try Sign in another way.`, `ENDED` = `ChatGPT ended this sign-in. Sign in again.`, `KEYCHAIN` = `Could not save the ChatGPT sign-in in Keychain.`, `KEYCHAIN_READ` = `Could not read the ChatGPT sign-in from Keychain.`, `WINDOW` = `Finish or close the ChatGPT sign-in window first.`.

### 2.8 Inspector, computer wake, pause, working status

* `GET /api/<route>/inspector`: `{computerStatus: str, paused: bool, activityItems: [{id,title,status,detail,at}], devices: [{id,name,status}], profile: {name: str, instructions: str}}`. `computerStatus`: `unavailable` (no room or `computer_available` false), `unknown` (upstream failed), else ChatGPT's environment status string (`connected`, `offline`, `waking`, ...). Fallback bodies are `{computerStatus, activityItems: [], paused: false, devices: [], profile: {}}`. Activity rows: first of `/tbo/<id>/activity` or `/tbo/<id>/tasks` that yields a list (keys tried: list itself or `items|activities|tasks|runs|events`), max 25; devices max 10 (DC:543-612).
* `POST /api/<route>/computer/wake` -> `{status: str}` (`unavailable`, `unknown`, `waking`, or the environment status).
* `POST /api/<route>/pause` -> `{paused: bool}`; 409 `Connect Dot before pausing or resuming it.` / `Could not update Dot pause state.`
* `GET /api/<route>/working-status` -> `{}` or `{text?: str, shortText?: str, shimmer?: true, revision?: int}`; empty strings are dropped; `{}` on any failure or when `computer_available` is false (DM:651-674).

### 2.9 History

* `GET /api/<route>/archive` -> `{messages: [Message], before: str|null}` (`null` = never paged; `""` = reached the start). 409 `Connect Dot to load older messages.` / `The linked Dot changed. Reload the chat.`
* `GET /api/<route>/older?before=` -> `{messages: [Message], before: str}`. If the on-disk cache says `before` is not the cache's cursor (or the cache is exhausted) it returns `{messages: <ALL cached>, before: <cache cursor>}` instead of fetching; else fetches one page (32 items) from ChatGPT, merges into cache by id, writes `history-cache.json` and returns `{messages: <this page>, before: <next cursor or ''>}`. 409 `Could not load and cache older Dot messages. Try again.` and `The message history cursor is invalid. Reload the Dot chat.`
* History row rules (DC:874-920): keep only rows with `id`, a parseable `created_at`, created at or before the account's `linked` time, `deleted_at` null, `account_user_id` in {dot_member, human_member}; id `dot-history:<id>`; `self = account_user_id == human_member`; text = content.text, else card text, else first attachment name, else `Attachment in ChatGPT`.

### 2.10 Cards and files

* `POST /api/<route>/card` -> `{"sent": true}`. Answers are sent as Matrix poll responses: `answer` -> the `value` (must be one of the poll's answer ids, e.g. `choice-1`); `dismiss` on a question -> `decline`; on an approval `dismiss` is refused; `approve`->`accept`, `session`->`accept-conversation`, `always`->`accept-always`, `deny`->`decline`. 409 `That question is no longer waiting for you.`, `Answer this one in ChatGPT.`, `The Dot account changed. Check the active chat before answering again.`
* `POST /api/<route>/file` -> `{name: str, opened: bool}`. Downloads the Matrix media (limit 50 MiB), writes under `~/Library/Application Support/Mossline/dot/files/<route>/<entryId>/` and runs `open` (or reveals it). 409 `Clovy cannot open this file. Open it in ChatGPT.`, `This file is larger than 50 MiB. Open it in ChatGPT.`, `The local Matrix server did not send the file. Try again.`

### 2.11 Computer and voice (WebRTC signalling only)

* `POST /api/<route>/computer` `{offer}` -> `{answer: str}` (SDP starting `v=0`). Offer rules: starts with `v=0\r\n`, <= 64 KiB, audio `a=inactive`, video `a=recvonly`, no `sendonly/sendrecv` (DC:1536-1552). 409 `Connect your Dot to open its cloud browser.`, `A browser video offer is required.`, `ChatGPT rejected the Dot viewer request (HTTP <n>).`, `Could not connect to Dot’s cloud browser.` (curly apostrophe), `The linked Dot changed.`, `Dot returned an invalid video answer.`
* `POST /api/<route>/voice/start` `{offer}` -> `{answer: str, callId: "rtc_...", attachmentOwner: str (default "client")}`; `attach` and `stop` -> `{"ok": true}`. `callId` must match `rtc_[A-Za-z0-9_-]{8,180}`; `durationMs` int 0..86,399,999; offer must have exactly one `sendrecv` audio m-line (+ optional data channel). 409 texts: `Connect your Dot to call it.`, `A microphone offer is required to call Dot.`, `That Dot call is not valid.`, `That Dot call action is not supported.`, `ChatGPT could not connect the call (<detail>).`, `Could not connect the call to Dot.`, `Dot returned an invalid call answer.`

### 2.12 Profile and characters

* `GET/POST /api/<route>/profile` -> `{name: str, avatar: str|null, avatars: [str] (12 preset names), rendered: bool, character: str|null (preset id, or "kept"), characters: [{id,title}], kept: bool, appearance: obj|null, keptAppearance: obj|null, locked: bool}`.
  GET is served from a 120 s `profile_cache` when fresh. POST `{name}` renames (1..40 chars, trimmed, inner spaces collapsed, no control chars); POST `{character: "<preset id>"}` uploads that preset's portrait as the saved picture; `{character: "kept"}` restores the user's own design Clovy saved. 409: `Connect your Dot to edit it.`, `Send a name or a character.`, `That character is not available in your ChatGPT app.`, `Your own character is no longer available.`, `Clovy can't keep a copy of this character to switch back to, so change it in the ChatGPT app.`, `ChatGPT returned an unexpected Dot profile.`, `Could not reach ChatGPT to update Dot.`, `The linked Dot changed.`, or ChatGPT's own <120 char 400 detail.
* `GET /api/<route>/kept-character` and `/avatar/<key>`: raw image (`image/png|jpeg|gif`), 200; else 404 `{"error":"Your own character is not available."}` / `{"error":"The Dot avatar is unavailable."}`.
* `GET /api/dot-characters/<id>.png`: PNG, `Cache-Control: private, max-age=300`; else 404 `{"error":"That character is not available."}`.
* `GET /api/dot-character/entry` -> `{available: bool, frameUrl: str|null ("/api/dot-character/<rel>"), characters: [{id,title}], appearances: {<id>: obj}}`.
* `GET /api/dot-character/<rel>`: engine file bytes with `Cache-Control: private, max-age=300`, `Cross-Origin-Opener-Policy: same-origin`, `Cross-Origin-Embedder-Policy: require-corp`, `Cross-Origin-Resource-Policy: same-origin`, CSP `default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; connect-src 'self'; worker-src 'self'; img-src 'self' data: blob:; base-uri 'none'; frame-ancestors 'self'`; else 404 `{"error":"Character engine asset is not available."}`. MIME by extension (CH:46-55). Source: `ChatGPT.app/Contents/Resources/webview.asar` (or `CHATGPT_WEBVIEW_ASAR`, Linux paths CH:20-26), parsed by hand (CH:57-130).

### 2.13 `POST /api/transcribe` (Dot path)

Request: at least one of `wavBase64` (<= 12 MiB decoded) or `pcmBase64` (<= 16 MiB). Dot tries ChatGPT first for non-Grok agents, only when `wavBase64` is present. Success: `{"text": str (trimmed), "provider": "chatgpt"}`. Errors: 400 `Send an audio recording to transcribe.`, `The audio payload could not be decoded.`, `No audio was recorded.`; 413 `The recording is too long. Try a shorter clip.`; 503 first DotError text (e.g. `ChatGPT requires ...`) or `Connect a Dot (ChatGPT) or Grok account to transcribe speech.` Upstream details in 4.

---------------------------------------------------------------------------
## 3. What the frontend actually reads (file:line)

`inboxRequest` (`UI/useInbox.ts:91-110`): POSTs JSON (or FormData), requires response content type to include `application/json` else throws `The local inbox service is unavailable.`; non-2xx throws `data.error || "The connection could not finish that request."`. NOTE: image routes (`avatar`, `kept-character`, portraits, engine files) are loaded by `<img>`/iframe, not via `inboxRequest`.

### 3a. Routes the window uses

| Route | Consumer (file:line) | Fields read |
|---|---|---|
| `GET /api/session` | useInbox.ts:265 (mode switch), :478 (first status), useSlackInbox.ts:246 | `service === "agent-hub"` |
| `GET /api/status[?refresh=1]` | useInbox.ts:487 (poll every 5 s: :593; also on focus/visibility, SSE `status`, 1 s while a Dot is `Waiting for Dot`: :493) | `statuses`, `beeper`, `grokBots`, `grokAccounts`, `fo` (top level). Dot fields: `label`, `detail`, `ready`, `canRemove` (model.ts:365, DotAccounts.tsx:27,386, model.dotIds :381), `dotNumber` (model.ts:363,373; DotAccounts.tsx:297), `dotProfile.{name,avatar,accountLabel,appearance}` (App.tsx:253,1665,2290; Settings.tsx:237; DotAccounts.tsx:299,318; model.ts:105), `dotComputer` (App.tsx:1684,2102,2133; useInbox.ts typing gate :703), `dotLive` (useInbox.ts:626), `attachmentLimit` (App.tsx:3278 and composer 359-743), `older` (useInbox.ts:624), `archiveKey` (:625). Label strings compared literally: `Sign in` (model.ts:381, DotAccounts.tsx:27), `Waiting for Dot` (model.ts:387,462; onboarding/gate.ts:23), `Checking`, `Starting` (model.ts:462, gate.ts:23), `Connect Beeper` (Settings.tsx:256), `Connected` (DotAccounts.tsx:32 display text). `detail` prefix `Sign in again soon.` (dotSignIn.ts:19 `needsSignInSoon`) |
| `GET /api/messages/<id>` | useInbox.ts:437-439 (`Message[]`) | `id,text,self,timestamp,attachment,attachmentName,attachmentNames,attachmentIds,event` (model.ts:210-232 type, sameMessages useInbox.ts:68-110, isReply model.ts) |
| `POST /api/messages/<id>` | useInbox.ts:1099 | sends `{text}` or FormData(`text`,`file`); reads `queued` and `sentMessageId` (`sentMessageId` never returned for Dot) |
| `GET /api/dot/updates` | useInbox.ts:662 (loop :656-690; retry 2.5 s :676) | `cursor`, `changed`, `typing` |
| `GET /api/<id>/working-status` | useInbox.ts:735 (every 2 s while Dot typing, :748) | `text`, `shortText`, `shimmer`, `revision` (orbitState.ts:93-98) |
| `GET /api/<id>/archive` | useInbox.ts:777 | `messages`, `before` |
| `GET /api/<id>/older?before=` | useInbox.ts:906 (up to 5 pages per click, :45) | `messages`, `before` |
| `POST /api/<id>/card` | useInbox.ts:1032 via App.tsx:3253 | sends `{entryId, action, value?}`; ignores reply |
| `POST /api/<id>/file` | useInbox.ts:1037 via App.tsx:1229,3254,3389 | reply typed `{name, opened}`, not inspected |
| `GET /api/<id>/inspector` | AgentInspector.tsx:257 | `computerStatus` (:444,725), `paused` (:304,754,761), `activityItems[].{id,title,status,detail}` (:927-933), `devices[].{id,name,status}` (:735-740). Never read: `profile.*`, `activityItems[].at`. Failure is swallowed (`setDotData(null)`) |
| `POST /api/<id>/computer/wake` | AgentInspector.tsx:401 | `status` |
| `POST /api/<id>/pause` | AgentInspector.tsx:308 | `paused`. Only reachable when `DOT_PAUSE_CONFIRMED` (AgentInspector.tsx:171) is true, and it is `false`, so the toggle (:752) is hidden. Test `src/test/dot-pause.test.tsx` |
| `POST /api/<id>/computer` | DotComputer.tsx:96-103 | `answer` |
| `POST /api/<id>/voice/{start,attach,stop}` | dotVoice.ts:35-46 (start :182, attach :191, stop :218-225 incl. `keepalive` fetch at :44) | `answer`, `callId`, `attachmentOwner !== "voice-backend"` -> posts attach. `attach`/`stop` replies ignored |
| `GET/POST /api/<id>/profile` | AgentEditor.tsx:88,117 (GET), :198 (POST `{name?, character?}` for Dot) | `name`, `character`, `characters[].{id,title}`, `kept`, `locked`, `rendered`, `appearance`, `keptAppearance` (:147,165-183,317-368) |
| `GET /api/<id>/kept-character` | AgentEditor.tsx:170,336 (img src) | image |
| `GET /api/dot-characters/<id>.png` | AgentEditor.tsx:177,357 (img src) | image |
| `GET /api/dot-character/entry` | DotCharacter.tsx:29-43 (cached module-wide) | `available`, `frameUrl`, `characters`, `appearances`; iframe `src=frameUrl` (:344-347), `postMessage` to it |
| `GET /api/dot-character/<rel>` | iframe loads (DotCharacter.tsx:344) | assets |
| `GET /api/<id>/avatar/<key>` | via `dotProfile.avatar` as `<img src>` (App.tsx:253, DotAccounts.tsx:318 with `onError` fallback `/agent-icons/dot.png`) | image |
| `POST /api/dot/accounts/<id>/remove` | DotAccounts.tsx:207 | none (any 2xx) |
| `POST /api/transcribe` | useDictation.ts:281-296 | `text`, `provider` |
| `GET /api/events` (SSE) | useInbox.ts:824 | events `{topic, data?.agent}`: `status`/`fo`/`resync` -> status refresh; `messages` + `data.agent` -> sync that thread (:826-850). Dot publishes only `status` (Inbox.forget_status) |
| `GET /api/core/events` (SSE, Rust) | useInbox.ts:865 | topics `tick` (hidden window background sync) and `imessage` only. A Dot topic does not exist |
| Tauri `invoke` -> `/api/dot/native/*` | dotSignIn.ts:34-61, DotAccounts.tsx:208,... | `local` -> `{email?, linked?}` (dotSignIn.ts:38-43); `import` -> `added`; `device/start` -> `code`, `url` (only `code` used, DotAccounts.tsx:~190); `device/status` -> `state`, `detail`, `added`, (`code` implied); `device_open`/`cancel` replies ignored; `window/closed` and `start/finish` are driven from Rust (main.rs) |
| `POST /api/report-bug*` | ReportBug.tsx:62,73 | indirect |

Dot message ids are the join key for: unread markers (`readMarkers[id].latest/read`, useInbox.ts:200-260), optimistic-send de-dup (`removeConfirmed` useInbox.ts:117-172, matches by text/attachmentName/timestamp, not id), `attachmentIds` -> `/api/<id>/file`.

### 3b. Routes/fields the window NEVER reads (candidates to drop or keep thin)

* `GET /api/dot/activity` (no caller anywhere in `src/`, `desktop/`, `scripts/`); `dotProfile.activityKey` is typed (model.ts:68) but never read.
* `GET /api/health` and `GET /api/bridges` (no caller in `src/`, `desktop/`, `scripts/`; only `agent-hub/test_bridge_core.py:262,267`).
* `POST /api/dot/native/start|finish` are used only by the Rust shell; the web view never calls them.
* Profile reply fields `avatar` and `avatars` (12 preset names): not read by `AgentEditor.tsx`.
* Inspector reply `profile.name/instructions` and `activityItems[].at`.
* `POST /api/<id>/pause` and its UI are dead behind `DOT_PAUSE_CONFIRMED = false` (AgentInspector.tsx:171), though `src/test/dot-pause.test.tsx` covers it.
* `Message.attachmentNames` for Dot history is read (App.tsx:300), but `sentMessageId` is never produced for Dot.
* `/api/status` top-level `grokBots`, `grokAccounts`, `fo` are not Dot data.
* `typing` of `/api/dot/updates` is read; `/api/<id>/working-status` is read only while `typing` is true AND `dotComputer` is true (useInbox.ts:703-709).
* The legacy Beeper branch of `/api/status` (IS:607, 674-696) is unreachable in production.

---------------------------------------------------------------------------
## 4. Upstream calls and on-disk / Keychain state

### 4.1 ChatGPT calls made by Python (`dot_chatgpt.py`, `dot_signin.py`)

Every `backend-api` call carries headers `Authorization: Bearer <access token>`, `ChatGPT-Account-Id: <account>`, `X-OpenAI-Expected-Account-Id: <account>`, `Content-Type`, `User-Agent: BeeperDotsBridge/0.1` (DC:40-42, 370-410). No redirects; proxies from env only. Timeouts 30 s per request, whole-operation deadlines per call (8 to 60 s). One retry after 1 s for a GET that gets 502-504 (DC:337-347). On 401, or when the token has < 5 min left, the token is re-read from `bridge.db` and retried once only if the bridge renewed it; Python NEVER renews (DC:349-368).
Base `https://chatgpt.com/backend-api` (`REALTIME` = `https://chatgpt.com` for `/realtime/cua`).

Room verification before most calls (`session()` DC:282): read `portal`/`user_login` from `bridge.db`, then `GET /messaging/rooms/<messaging_room_id>` must be `type=DM`, `app_source=chatgpt:messaging`, `id == messaging_room_id`, `aeon_id == profile.id`, exactly two members: the Dot (`aeon_id == profile.id`, equals saved `dot_member`) and one human (`aeon_id == ''`) whose `account_user_id` equals saved `human_member` and the token's user id. Failure -> Refusal 502 `The Dot room could not be verified`.

| Feature | Call | Source |
|---|---|---|
| Working status | `GET /tbo/<dotId>/activity/header` -> `{text, short_text, revision, should_shimmer_dot_name}` | DC:466 |
| Cloud browser | `GET /tbo/<dotId>/environment/status`; if `offline` then `POST /tbo/<dotId>/environment/wake`; poll status every 0.4/0.7/1.0 s until `connected`; then `POST https://chatgpt.com/realtime/cua?aeon_id=&source=aeon&thread_id=<active_root_thread_id>` with `Content-Type: application/sdp`, answer `application/sdp` | DC:486-523 |
| Env status/wake | `GET /tbo/<dotId>/environment/status`, `POST .../environment/wake` | DC:525 |
| Inspector | `GET /tbo/<id>/environment/status`, `GET /tbo/<id>`, `GET /tbo/<id>/activity` then `GET /tbo/<id>/tasks` | DC:543 |
| Pause | `POST /tbo/<id>/pause` or `/resume` (body `{}`), fallback `PATCH /tbo/<id>` `{is_paused}` (both unconfirmed by capture) | DC:614 |
| Voice | `POST /tbo/<id>/voice/calls` `{sdp}` (answer SDP body; `Location: /v1/realtime/calls/<callId>`, header `OpenAI-Voice-Attachment-Owner`); `POST .../calls/<callId>/attach`; `POST .../calls/<callId>/stop` optional `{client_duration_ms}` | DC:634-685 |
| Profile read/edit | `GET /tbo/<id>`; `PATCH /tbo/<id>` ordered keys `display_name, avatar, only_if_default_avatar, avatar_type, avatar_manifest`; character picture upload `POST /cloud-aeons/avatar-snapshots` multipart (`file` = 512x512 PNG scaled by Clovy, `avatar_manifest` JSON) -> `{snapshot}` | DC:687-740 |
| Older history | `GET /messaging/rooms/<room>/messages?limit=32[&before=<id>|&after=<id>|&around=<id>]` -> `{items:[...], prev_cursor}`; items carry `id, created_at, account_user_id, deleted_at, content{text, attachments[], elicitation{...}}, message_metadata{option_picker}`. First page starts at the saved `baseline` message id | DC:742-806 |
| Name/picture | members list from the room GET; picture downloaded from `https://*.oaiusercontent.com`, `*.oaistatic.com` or `cdn.openai.com` only, <= 4 MiB, raster <= 4096 px | DC:807-838 |
| Transcription | `POST /transcribe` multipart: `file` (`speech.wav`, `audio/wav`), optional `language` (<= 16 chars) -> `{text}` | DC:436-464 |

Sign-in side (`dot_signin.py`): OAuth device flow against `https://auth.openai.com` with public client id `app_EMoamEEZ73f0CkXaXp7hrann` (DS:27): `POST /api/accounts/deviceauth/usercode` `{client_id}` -> `{device_auth_id, user_code|usercode, interval}`; `POST /api/accounts/deviceauth/token` `{device_auth_id, user_code}` (403/404 = still waiting; 200 gives `authorization_code`, `code_verifier`); `POST /oauth/token` form `grant_type=authorization_code|refresh_token`, `redirect_uri=https://auth.openai.com/deviceauth/callback`; page `https://auth.openai.com/codex/device`. Website session for the bridge (DS:162-185): `GET https://chatgpt.com/api/auth/session`, `POST https://chatgpt.com/api/auth/link-session` `{auth_token, expires_in}` with headers `Origin: https://chatgpt.com`, `x-i-am-a-browser: true`, Safari UA, then `GET /api/auth/session` -> `{accessToken, sessionToken}` (must be the same login id).

### 4.2 Bridge/Matrix calls made by Python (these go away; the Rust core replaces them)

* Provisioning API `http://127.0.0.1:8397/_matrix/provision/v3` with `?user_id=@mossline:mossline.localhost` and bearer = Matrix owner token: `GET /whoami` (`logins[].{id, state.state_event}`), `GET /login/flows`, `POST /login/start/cookies` -> `{step_id:"chatgpt-dots.cookies", login_id}`, `POST /login/step/<login>/chatgpt-dots.cookies/cookies` `{access_token, session_token}` -> `{type:"complete"}` (timeout 55 s), `POST /logout/<login>` (DM:211-214, 1034-1064, 1330-1403).
* Matrix client API `http://127.0.0.1:8396/_matrix/client/v3`: `/sync` (filters above), `/joined_rooms`, `/rooms/<r>/state`, `/rooms/<r>/messages?dir=b&limit=100`, `/join/<room>`, `PUT /rooms/<r>/send/m.room.message/<txn>`, `PUT /rooms/<r>/send/org.matrix.msc3381.poll.response/<txn>`, media `POST /_matrix/media/v3/upload?filename=`, `GET /_matrix/client/v1/media/download/mossline.localhost/<id>` (fallback `/_matrix/media/v3/download/...`). Server name `mossline.localhost`, owner `@mossline:mossline.localhost`, bot `@dotsbot:...`.

### 4.3 What the bridge (Go, `chatgpt-dots-clovy`, source NOT in this repo) does against ChatGPT

Not derivable from Python. Known from `docs/architecture/2026-12-13-unified-agent-core.md` section 6 and the spike `/Users/saksham/Documents/ChatGPT/clovy-spikes/dot-direct/src/main.rs` (Clovy's own code, MIT-safe; the bridge itself is AGPL, pinned `9da78ab5e6c4` per `agent-hub/README.md:26`; do not translate its code):

1. `GET /backend-api/tbo/primary` -> `profile.messaging_room_id`, `profile.display_name` (spike main.rs ask()).
2. `GET /backend-api/celsius/ws/user` -> `{websocket_url}` must start `wss://ws.chatgpt.com/`.
3. WebSocket text frames are JSON arrays. Client sends `[{id:1, command:{type:"connect", presence:{type:"presence", state:"background"}}}, {id:2, command:{type:"subscribe", topic_id:"calpico-chatgpt-messaging"}}]`; success is `{id:2, reply:{type:"subscribe", topic_id}}`; pushes are `{type:"message", topic_id, payload:{type:<signal>, payload:{room_id | room.id, message:{id, account_user_id}, source:{account_user_id}}}}`. Signals seen: `calpico-message-add`, read and read-receipt signals, `calpico-is-responding-heartbeat` (about 1/s while Dot works; the architecture doc says it can replace the 2 s working-status poll). Ping every 30 s. A signal says what changed; the message body comes from `GET /messaging/rooms/<room>/messages?limit=5`.
4. `POST /backend-api/messaging/rooms/<room>/messages` body `{content:{text}, request_id, idempotency_token}` -> `{id, request_id, account_user_id}`; confirmation is by matching `request_id`. Spike: send confirm took 8.2 s; reply 6.3 s later.
5. The architecture doc says these work with ONLY the device-code OAuth access token (no link-session, no web session token).

GAPS (not in the repo, must come from a written protocol description or live capture): attachment upload/download endpoints and `MaxUploadSize` 20 MiB behaviour; the call that answers a poll/elicitation (`accept`, `accept-conversation`, `accept-always`, `decline`, `choice-N`) and the option-picker selection; how the bridge maps ChatGPT `elicitation`/`option_picker` into poll cards for LIVE messages (history-side mapping is in DC:922-1150); how session_token renewal works; read receipts/typing posted back; how a live message of kind "task card"/"call summary"/"unsupported attachment" appears in `messaging` items (the Matrix stand-in strings in DM:81-94 are the bridge's wording).

### 4.4 State on disk (names and paths only)

Base `SUPPORT` = `~/Library/Application Support/Mossline` on macOS; `${XDG_DATA_HOME:-~/.local/share}/mossline` elsewhere (DM:32-37). Dot data dir `SUPPORT/dot/` (mode 0700, files 0600 via `write_private`, DM:139-154). Runtime `SUPPORT/runtime` or env `MOSS_RUNTIME_DIR` (set by the shell to the bundled runtime, main.rs:250).

| Path (under `SUPPORT/dot/` unless noted) | Content | Written by | Port notes |
|---|---|---|---|
| `bridge.db` (SQLite, WAL) | table `portal(bridge_id,id,receiver,mxid)`; table `user_login(bridge_id,user_mxid,id,metadata JSON)`. `metadata.credentials{access_token, session_token}`, `metadata.rooms{<chatgpt room id>:{profile{id,display_name,messaging_room_id,active_root_thread_id,status}, dot_member, human_member, linked (RFC3339), baseline (message id)}}` | Go bridge (renews tokens); Python opens it read-only (`?mode=ro`, DC:246-280, 412-434) | The ONLY place window-sign-in accounts keep credentials (see 4.6). `user_login.id` = bridge login id |
| `primary-account.json` | `{"id": <login id>}` | `DotMatrix.refresh_accounts` DM:984-1000 (first login seen) | Decides which login is route `dot`; never cleared on removal |
| `account-order.json` | JSON list of routes (excluding `dot`) in first-seen order | `account_numbers` DM:1066-1083 | numbers from 2 |
| `links.json` | `{<login id>: {source: "mac"|"device", linkedAt: int}}`; no tokens | `Links` DS:312-347 | window sign-ins are NOT recorded |
| `tokens.json` | non-macOS fallback for the Keychain vault, `{<login>:{refresh_token}}` | `Vault` DS:238-293 | |
| `history-cache.json` (primary) / `<route>-history.json` | `{key, version: 2, messages:[Message], before: str|null}`; `key` = sha256(`<bridge login id>\0<matrix room id>`) hex | DM:887-941 | key is tied to the Matrix room id; a port that changes the room identity invalidates it (it rebuilds) |
| `clovy-kept-characters.json` | `{<sha256(login\0room)>: {appearance, bundle, type, picture(base64 PNG)}}` | DM:690-715 | same key concern: a changed room id loses the "kept" design unless migrated |
| `files/<route>/<entryId>/<name>` | files opened from a Dot chat | `open_private_file` (local_files.py:36) | |
| `owner.json`, `bridge.json`, `registration.yaml`, `homeserver.json`, `homeserver.db`, `server.signing.key`, `media/`, `synapse.log`, `bridge.log` | Matrix/Synapse and bridge config, logs (5 MiB cap) | `DotMatrix.prepare` DM:1162-1238 | all removable once Synapse and the bridge are gone |
| `~/.codex/auth.json` | read-only: needs `auth_mode == "chatgpt"`, `tokens.access_token`, `tokens.id_token` (email claim), `tokens.oauth_provenance.client_id == CLIENT_ID`; access token must have > 24 h left | Codex CLI | Clovy never writes it (DS:195-215) |
| `~/Library/Logs/Clovy/agent-hub.log` | bug-report tail | | |
| `SUPPORT/imessage.json`, other agents | not Dot | | |

### 4.5 Keychain

Only one Dot item type, via `/usr/bin/security` (not Security.framework):
* service `com.clovy.dot.chatgpt`, account = bridge login id (matches `[A-Za-z0-9._-]{1,128}`; in practice 64 hex = sha256(`<chatgpt account id>\0<chatgpt user id>`), DC:188-191).
* value = base64(JSON `{"refresh_token": ...}`); only the refresh token is kept (DS:218-293).
* write: `security -i` with `add-generic-password -U -a <login> -s com.clovy.dot.chatgpt -w <b64>` on stdin (line must stay < 4000 bytes); read: `find-generic-password -a <login> -s com.clovy.dot.chatgpt -w` (exit 44 = not found); delete: `delete-generic-password`.
* Only `source == "device"` links have an item. Inference (verify before relying on it): an item created by `/usr/bin/security` may prompt for access when read by a different binary, so the port may need either to keep shelling out to `security` or to accept a one-time Keychain prompt.

### 4.6 Reusing existing sign-ins in the Rust port (what each account kind has)

| How the account was linked | Where its renewable credential lives | Reusable by Rust without re-login |
|---|---|---|
| `device/start` (Codex device code) | Keychain refresh token (4.5) + `links.json` `source=device` | Yes: `refresh_token` grant at `auth.openai.com/oauth/token`, client id above. OpenAI rotates the refresh token on use (spike notes), so Rust must be the only user and must write the rotated one back |
| `import` ("Use ChatGPT on this Mac") | `~/.codex/auth.json` access token only; `links.json` `source=mac` | Yes while Codex keeps it fresh; Clovy never refreshes it (DS:633-650); re-link when Codex writes a newer token for the same login |
| window sign-in (`open_dot_login` webview) | `bridge.db` `user_login.metadata.credentials` only (access + session token). Not in `links.json`, not in Keychain | Only by one-time import from `bridge.db`. Python never renews; the Go bridge does. The Rust port needs its own renewal (or asks the user to re-link): whether the `session_token` can renew via `chatgpt.com/api/auth/session` is an inference, not shown in this repo |

---------------------------------------------------------------------------
## 5. Background behaviour

Process model today: `desktop/src/main.rs:176-260` binds the window port (4391 if free), starts Python (`inbox_server.py --port <private> --public-port <window port> --static-dir dist --watch-stdin [--mac-messages]`, env `MOSS_DOT_NATIVE_KEY`, `MOSS_RUNTIME_DIR`), then `core::start` fronts it. At boot `DotMatrix.start()` spawns `bootstrap` (IS:1666-1668): starts Synapse (`python -m synapse.app.homeserver`, port 8396) then the bridge binary (`chatgpt-dots-clovy`, else `chatgpt-dots`, port 8397), each waiting up to 25 s (DM:1253-1266); `self.token` is set only when both are up, which is what flips `Starting` to `Sign in`/`Connected`. Synapse is forced to `sync_response_cache_duration: 0` (DM:157-166).

How a Dot reply reaches the window (today): ChatGPT -> bridge (WebSocket, inside Go) -> Matrix event -> window's long-poll `GET /api/dot/updates` (Matrix `/sync` timeout 15 s) returns `changed:[route]` -> `refreshThread` -> `GET /api/messages/<route>` (Matrix `/sync` with the saved cursor, timeout 0) -> state. There is NO server push for Dot to the window; the hub bus (`/api/events`) publishes only `status` for Dot.

Timers and intervals:

| What | Value | Where |
|---|---|---|
| Window status poll | every 5 s; also on focus and when visibility returns; forced `refresh=1`; 1 s while any Dot is `Waiting for Dot` | useInbox.ts:593, 493, 43 |
| Hidden window | status/sync only on the core's `tick` (every 10 s, `core.rs` heartbeat; core/webview policy in the architecture doc) | useInbox.ts:865-880 |
| Thread sync cadence | active thread: every status tick; other threads: >= 30 s; Dot threads are skipped on ticks while the `/api/dot/updates` loop is healthy (`watchingDots`), unless forced | useInbox.ts:40, 535-550 |
| Dot updates loop | stops when the window is hidden (`document.hidden`); on error waits 2.5 s and restarts; clears typing | useInbox.ts:656-700 |
| Working status poll | every 2 s, only while Dot `typing` and `dotComputer`, and window visible | useInbox.ts:703-762 |
| Server status cache | 12 s (4 s when waiting) | IS:608-615 |
| Name/picture refresh from ChatGPT | background thread, at most every `LOOK_REFRESH` = 20 s per Dot, triggered by a `profile()` read (each uncached status build) and only when `computer_available` | DM:75, 280-332 |
| Appearance read | once per (account, room) on the first `profile()` | DM:318-332 |
| Profile cache for `GET /profile` | 120 s | DM:600-604 |
| Invite watch after a sign-in | every 1 s for 30 s; stops after a look that finds nothing more once something was joined; calls `on_linked` (clears status cache + publishes `status`) | DM:1404-1428, `INVITE_WATCH` DM:70 |
| Sign-in window hold | 15 min (`WINDOW_HOLD`); a window left open longer is treated as abandoned | DM:72, 1317-1328 |
| Device sign-in | poll interval from OpenAI (min 1 s, default 5 s) in a daemon thread; expires after 15 min (`DEVICE_LIFE`); a new `device/start` or `device/cancel` bumps `device_turn` and orphans the old poll; the window polls `device/status` every 2 s (DotAccounts.tsx:~124) | DS:475-558 |
| Re-link timer (`DotSignIn.run`, thread started IS:1668) | waits for the stack (5 s polls), then `relink_due()` immediately and every `max(60, min(3600, soonest retry - now))` s | DS:666-683 |
| Re-link rules | re-link when the bridge's access token has < 3 days left (`RELINK_BEFORE`) or the login is `BAD_CREDENTIALS`/`LOGGED_OUT`; failure backoff 5 min doubling to 60 min; `Revoked`/`NeedsSignIn` stops retrying (retry at infinity) and sets `attention` text; `attention` also set on transient failure when < 1 day left (`WARN_WITHIN`) | DS:350-358, 600-664 |

Multi-account handling:
* Bridge login id = sha256(`<chatgpt_account_id>\0<chatgpt_user_id>`) hex, from the access token's `https://api.openai.com/auth` claims (DC:166-191).
* Route: primary login (from `primary-account.json`, else the first login seen) -> `dot`; any other -> `'dot-' + sha256(<login id string>).hexdigest()[:24]` (DM:169-171). So the suffix is the hash of the hash.
* A route's `DotConversation` keeps its own Matrix room, cursor, timeline, archive file (`history-cache.json` for `dot`, `<route>-history.json` otherwise), caches and a generation counter that invalidates in-flight reads when the account changes or the Dot is edited (DM:215-231, 368-375).
* Numbering: `account_numbers` (DM:1066) pins numbers in `account-order.json`; removing an account keeps its number reserved.
* Same-account re-sign-in re-uses its rooms (`sign_in` returns `added=false`); a different account is added (`added=true`).
* `remove_account` signs the bridge out of that login only; `DotSignIn.forget` prevents any later re-link until a deliberate sign-in.
* Concurrency: `login_lock` (sign-in steps), `accounts_lock` (accounts map), per-conversation `lock` and `archive_lock`.

---------------------------------------------------------------------------
## 6. Existing tests to port (Python), one line each

### `agent-hub/test_dot_characters.py`
* `test_reads_the_gallery_characters_that_have_portraits_in_order`: catalog read from an asar yields only gallery characters that have portraits, in gallery order, plus the unique resource bundle id; `list()` is `[{id,title}]`; `get`, `bundle`, `appearances`, and `portrait('../alfred')` -> None.
* `test_indexes_and_reads_orbit_character_engine_files_on_demand`: engine entry is the `<hex>/frame.html`; `engine_file` returns (mime, bytes) for html/wasm/mjs and None for `..`, absolute, and missing paths.
* `test_missing_or_broken_app_offers_nothing`: missing or corrupt asar -> empty list.
* `test_resolves_linux_or_env_override_asar_paths`: `CHATGPT_WEBVIEW_ASAR` and candidate paths resolve.

### `agent-hub/test_dot_chatgpt.py` (fake ChatGPT + a `bridge.db` like the bridge's)
* `test_only_a_dot_room_of_the_owners_signed_in_account_is_used`: unknown room or other owner -> Refusal 404 `Dot room not found` with zero upstream calls; changed room members -> 502 `The Dot room could not be verified`.
* `test_requests_carry_the_bridges_sign_in_and_never_renew_it`: working status maps to `{text,shortText,shimmer,revision}`; headers Authorization/ChatGPT-Account-Id/X-OpenAI-Expected-Account-Id/User-Agent; no `/auth` or `session` calls.
* `test_an_expired_sign_in_is_retried_only_with_the_bridges_renewal`: a 401 retries once only when `bridge.db` now holds a different token; otherwise one call.
* `test_a_read_that_meets_a_gateway_error_is_tried_once_more`: GET 503 then 200 succeeds.
* `test_voice_start_attach_and_stop`: start posts `{sdp}`, returns `{answer, callId, attachmentOwner}` from Location/headers; attach with no body -> `{attached:true}`; stop with `client_duration_ms` or no body -> `{stopped:true}`; request validation texts (400).
* `test_voice_refusals_read_as_the_bridge_wrote_them`: 403 detail sanitised into `ChatGPT rejected the Dot voice start request (HTTP 403: ...)`.
* `test_the_cloud_browser_wakes_the_computer_and_waits_for_it`: offline -> wake -> poll to connected -> `POST /realtime/cua` with SDP and query `aeon_id`, `source=aeon`, `thread_id`; microphone-sending offer -> 400.
* `test_profile_reads_and_renames`: GET shape incl. 12 avatars; rename trims/collapses; avatar patch adds `only_if_default_avatar:false`; invalid edits -> 400 texts.
* `test_a_character_uploads_its_picture_scaled_to_512`: multipart upload of a 512 px PNG + `avatar_manifest`, PATCH with `avatar_type:'rendered-interactive'`, default bundle id, preset avatar refused for rendered Dots.
* `test_scaling_matches_the_bridge`: premultiplied bilinear scaler gives exact pixel values; PNG round trip.
* `test_history_keeps_what_older_questions_asked`: filters (after-link, deleted, stranger), orders, Go-style timestamps, `dot-history:` ids, cards for choice/approval/option_picker, `Attachment in ChatGPT`.
* `test_history_cursor_rules`: missing baseline falls back to newest page; full page with no `prev_cursor` continues from oldest id; same cursor ends with `''`; cursor > 512 -> 400.
* `test_look_reads_dots_name_and_picture`: name, avatarUrl, avatarId (query stripped for oaiusercontent); picture only from allowed hosts.
* `ParsingTest.test_timestamps_are_written_as_go_writes_them` / `test_choices_follow_the_bridge` / `test_summaries_add_reasons_fields_and_tool_parameters`: RFC3339 handling, elicitation to choices, summary text assembly.
* `ReviewFixesTest`: dropped body mid-read -> Refusal 502; upstream error detail extraction; malformed PNG/appearance rejection and PNG decompression-bomb cap; long-fraction/bad timestamps; reads started before an edit are discarded (generation counter).

### `agent-hub/test_dot_signin.py`
* `LoginIdTest.test_login_id_matches_the_bridge`: sha256(`account\0user`) hex; junk -> None.
* `CodexOAuthTest`: device flow requests and exact form bodies; `DEVICE_OFF` on refused start; `NETWORK` on unreachable; `invalid_grant` -> `Revoked` vs 503 not Revoked; refresh keeps an unrotated refresh token.
* `WebsiteSessionTest`: GET session, POST link-session (headers, `expires_in`), GET session; refuses a different account, a 403, or a missing session token.
* `ReadLocalTest`: `auth.json` rules (mode, client id, > 24 h left, malformed), never writes, honours the clock.
* `VaultTest`: `security -i` stdin only, per-login item, base64 JSON with refresh token only, line < 4000 bytes, exit 44 = missing vs unreadable error, delete tolerated.
* `LinksTest`: round trip, mode 0600, unknown source rejected, tolerates missing/corrupt files.
* `DotSignInTest` (all with fakes): `local` offers only unlinked accounts; `import` signs in and records `mac`; device flow end to end, saves to Keychain before signing in, second start cancels first, cancel stops poll, open only while pending, 15 min expiry, refused start raised, failure detail shown; re-link refreshes then saves then signs in, skips fresh tokens, handles signed-out bridge, ignores accounts Clovy did not link, mac re-reads and never refreshes, waits then asks when no newer token, other-account/invalid_grant need sign-in, transient failure backs off, Keychain save failure still links, waits while the window is open, refuses a different account, new sign-in clears attention, unreadable Keychain retries, removal mid re-link does not resurrect, window-closed ends the hold, `forget` clears link + Keychain, `run` checks at start then hourly.
* `ZzNoTokenInErrorsTest`: no token text in any error.

### `agent-hub/test_inbox_server.py` (Dot-relevant; line = definition)
* :60 `test_routes_unique_chat_and_filters_history` (legacy Beeper `dot` branch; ignore).
* :72 `test_dot_multipart_upload_preserves_bytes_and_sends_file_with_caption_to_selected_account`: multipart POST to `/api/messages/dot-aaaa...` uploads raw bytes then sends `m.file` with caption body/filename/info; replies `{queued:false}`; `grok` multipart -> 415.
* :980 `test_dot_selects_the_conversation_and_ignores_the_bridge_space`: only the invited, bridge-channel, non-space room of the account is joined/chosen.
* :1015 `test_two_dot_logins_keep_the_primary_route_and_deliver_only_to_the_requested_room`: primary keeps `dot`, second gets `dot-<hash>`, separate archive files, sends go to the right room, `updates` ignores foreign rooms and returns `{cursor, changed:[route], typing:{}}`.
* :1067 `test_synapse_answers_every_sync_fresh` (Synapse-only; drop).
* :1077 `test_a_finished_sign_in_joins_the_new_dot_without_waiting_for_clovy` / `test_the_invite_watch_gives_up_quietly` / :1123 `test_a_linked_dot_drops_the_cached_status` (invite watch and cache invalidation; the Rust equivalent is "publish `status` when a new account's Dot room is ready").
* :1130 `test_failed_dot_sign_in_says_why_and_can_be_tried_again`: bridge reason shown (first sentence), a fresh login is started so retry works.
* :1164 `test_dot_profile_serves_only_the_linked_conversations_local_avatar`: `dotProfile` name trimmed, avatar URL `/api/dot/avatar/<64 hex>`, image served only for the current key/account, foreign `mxc` hosts refused.
* :1198 `test_dot_activity_tracks_only_its_own_typing_without_advancing_history`: `activity` returns `{cursor, typing}` only for Dot's ghost; wrong key after account change -> None; history cursor untouched.
* :1232 `test_dot_computer_signals_only_for_the_linked_room`; :1246 `test_dot_voice_calls_only_the_linked_room` (validation + error text mapping); :1277 `test_dot_profile_reads_and_patches_through_the_linked_room` (profile shape, only name/character forwarded, bad bodies rejected, avatar not in list -> null, `computer_available` false -> error); :1303 `test_dot_character_uploads_a_preset_and_restores_the_kept_one`; :1354 `test_dot_character_never_replaces_a_design_it_cannot_keep`.
* :1371 `test_dot_sync_uses_cursor_and_filters_unrelated_rooms`: history is incremental via cursor and ignores other rooms.
* :1393 `test_dot_polls_edits_and_notices_show_as_cards_rows_and_current_text`: the full event projection table in 2.2 (notices, voice, tasks, deleted, file, polls open/closed, edits, forged edit ignored) and `answer_card` mapping/refusals and `open_file`.
* :1479 `test_dot_accounts_keep_their_numbers_when_another_signs_in`; :1487 `test_removing_a_dot_account_signs_the_bridge_out_of_that_login_only` (`{removed:true}`; unknown route error); :1505 `test_sign_in_runs_its_own_bridge_steps` (`{loginId, added}`, does not touch the window's login); :1539 `test_sign_in_reports_the_bridges_reason`; :1557 `test_sign_in_refuses_while_the_window_is_open`; :1580 `test_closing_the_window_ends_its_hold`; :1595 `test_remove_account_calls_on_removed`; :1610 `test_attention_detail_is_shown_on_a_connected_account`.
* :1623 `test_dot_messages_typed_in_chatgpt_are_the_users_own`: `self` true for owner and `dots_human` ghost on our server only.
* :1635 `test_dot_older_messages_keep_the_cursor_and_matrix_owner_separate`; :1648 `test_dot_archive_survives_restart_and_is_scoped_to_the_linked_account` (cache file 0600, merge, per-account scope, returns `{messages:[], before:None}` for another account).
* :1674 `test_dot_native_route_requires_the_process_secret`; :1692 `test_dot_sign_in_native_routes_require_the_process_secret` (all seven routes: 403 without key, exact reply shapes with key, status cache cleared only for `import` and `state=='linked'`); :1724 `test_dot_sign_in_errors_are_shown` (SignInError -> 400 `{"error": text}`).

Frontend tests that pin the contract (vitest, `src/test/`): `dot-accounts.test.tsx`, `dot-sign-in.test.ts`, `dot-pause.test.tsx`, `inbox-status-state.test.ts`, `inbox-core-events.test.ts`, `onboarding-gate.test.ts`, `onboarding-connected.test.ts`, `orbit-state.test.ts`, `mossline.test.ts`, `report-bug.test.tsx`.

---------------------------------------------------------------------------
## 7. Pitfalls for the Rust port (things easy to miss)

1. Every cached/derived id is Matrix-based today: message ids (`$...`), `archiveKey` and `activityKey`/avatar keys (sha256 of `login\0room`), kept-character file keys. If live messages move to ChatGPT message ids, keep one id scheme across live and older pages: the window concatenates `[archive.messages..., live...]` (useInbox.ts:1069-1075) and de-dups only inside the archive; mixing `$...` ids with `dot-history:` ids is what keeps the two sources from colliding today.
2. The live window shows only messages since the Dot was linked; `/older` serves only rows at or before the saved `linked` time (DC:874-890). Keep that cut or the two lists duplicate.
3. `/api/status` for Dot calls `profile()` on every uncached build and spawns refreshes; keep `dotProfile` cheap (cache it in the core) since status is polled every 5 s per window.
4. `self` must be computed from `account_user_id == human_member` for ChatGPT-typed messages too (test :1623).
5. Edits fold into the original message; deletes drop it; the Python `message_from_event` rules in 2.2 are what the window already renders.
6. The window expects `status.label` exact strings (section 3a) and that `Waiting for Dot` clears itself; keep `Sign in` + `canRemove` semantics (signed-out vs never-signed-in).
7. `POST` routes require JSON content type and `Origin`; keep the 403 texts, as `desktop/src/main.rs` and the UI surface `error` text verbatim.
8. The native routes must keep answering on the core's port with the `X-Mossline-Native` check before cookie logic, and only a literal HTTP 200 is success for `hub_request`.
9. The core's `/api/core/events` carries topics `tick` and `imessage` only; the window ignores unknown topics, so a Dot push needs either a window change (`useInbox.ts:865-880`) or reuse of the existing `/api/events` shape (`status`, `messages`+`data.agent`).
10. Window-sign-in accounts have no refresh token anywhere outside `bridge.db`; migration for them is a one-time read of `bridge.db`, after which the port owns renewal.
11. `Vault` writes refresh tokens through `/usr/bin/security`; OpenAI rotates refresh tokens on use, so after the first refresh by Rust, Python (if still running) would hold a stale one.
12. Message `timestamp` formats differ between live (`+00:00` offset, microseconds possible) and history (`Z`, Go-trimmed fractions); the window only `Date.parse`s them.
