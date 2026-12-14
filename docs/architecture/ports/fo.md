# Fo port contract (stage 1: Fo's Wajo service into the Rust core)

Read-only survey, 2026-12-14, tree at `8ea23482` (v0.2.6). Paths are repo-relative. No user data,
tokens or chat content were read; only code, tests and in-repo design docs.
Tags: "in-repo" = stated by repo code; "doc-checked" = the design doc says it was checked against the
live API (`docs/superpowers/specs/2026-12-06-fo-chat-history-design.md`, "What the real API
returned"); "inferred" = only what the Python sends/expects, never verified here. Wajo publishes no
API docs that the repo cites, so **nothing upstream is documented**; everything is in-repo or inferred.

## 0. Scope: which "fo" is which

There are two different things called Fo, chosen by `route.json` (2.2):

| Id / route | Backed by | Stage |
|---|---|---|
| `fo` (the built-in agent id) | **iMessage**: `MacMessages` reading `chat.db` (macOS, Agent Hub always gets `--mac-messages`, `desktop/src/main.rs:347-348`) or Beeper on other platforms (`inbox_server.py:256-324`). Status texts like "Allow Full Disk Access for the app that launched Clovy..." come from `messages_mac.py:195-203`. Routes `/api/messages/fo`, `/api/messages/fo/attachments/<n>[/open]`, `/api/target/fo` (contact link, `inbox_server.py:668-682`), `/api/system/full-disk-access`. | 3 (out of scope) |
| `fo-<sessionId>` (one per Wajo chat) and `/api/fo/*` | **Wajo** (`agent-hub/wajo_fo.py`), HTTPS to `*.wajo.ai` | **1 (this contract)** |

The task text says `fo-<hash>`: the suffix is Wajo's own `sessionId`, regex `[A-Za-z0-9_-]{1,200}`
(`wajo_fo.py:29-30`), not a hash. Ids are not numbered.

Shared seam (the port owns the Wajo half, Agent Hub keeps the iMessage half):
- `route.json` and `POST /api/fo/route` belong to `WajoFo` today but select between the two.
- `statuses.fo` is always the iMessage check, except `Inbox.connections()` overwrites it with
  "Sign in to Fo" when route is `account` and no Wajo account is signed in (`inbox_server.py:244-254`).
- The window hides the iMessage `fo` row and shows the Fo group only when
  `fo.route == "account" && fo.signedIn` (`src/mossline/model.ts:89-92`, `Settings.tsx:191,321`,
  `App.tsx:1493`, `onboarding/connected.ts:43-47`).
- iMessage-only memory: `Inbox.fo_contact` (Beeper search of Fo's iMessage chat, `inbox_server.py:136,222-242,679`). Not Wajo; leave it.

## 0.1 Shape of today's path

window `fetch /api/*` -> Rust core (`desktop/src/core.rs:161-237`, forwards what Dot/Grok/Slack do
not claim) -> Agent Hub `inbox_server.py` -> `WajoFo` (`wajo_fo.py:214`) -> `https://login.wajo.ai`,
`https://agent.api.wajo.ai`, `https://user.api.wajo.ai` (`wajo_fo.py:26-28`).
Short JSON calls go through the shared keep-alive pool (`bridge_core.py:115-258`, no redirects
followed, 16 MiB cap, one retry on a reused idempotent connection); `:run` streams through urllib with
`NoRedirect` (`wajo_fo.py:197-211`, `bridge_core.py:35-39`).

`WajoFo` exists only when Agent Hub has `MOSS_DOT_NATIVE_KEY` (`inbox_server.py:771`), which the app
always sets. Without it: no `fo` key in `/api/status`, no `/api/fo/*` routes (they fall to 404), and
`fo-*` ids are not message routes.

Gate on every Fo route (same as Grok; the Dot core already reimplements it, reuse it):
Host must be a known host (403 "Open the inbox using its loopback URL.", `inbox_server.py:443-445`);
`/api/fo/native/*` then needs only the process secret (2.0); everything else needs cookie
`inbox_session` (400/403 "Open Clovy to start a local session.") and every POST an allowed `Origin`
(403 "Send requests must come from Clovy.") (`inbox_server.py:502-510`).
JSON bodies (`read_body`, `inbox_server.py:735-748`): `Content-Type: application/json`,
`0 < Content-Length <= 70000`, else 400 "Send a small JSON object."; bad JSON 400 "The JSON request is
invalid."; non-object 400 "Send a JSON object.".
Errors: `FoError(msg, status)` -> `{error: msg}` with that status, default 409
(`wajo_fo.py:57-60`, `inbox_server.py:690-691`); `URLError/TimeoutError/OSError/KeyError/ValueError`
-> 502 "The connector could not complete this request. Check the conversation before retrying a
send."; unknown path 404 "This inbox route does not exist.". The window shows `data.error`
(`src/mossline/useInbox.ts:168-190`).

## 1. HTTP routes the window calls that Fo code serves

All upstream error texts used below (`WajoFo.call`, `wajo_fo.py:479-504`), referred to as **CALL-ERR**:
- signed out: 409 "Sign in to Fo in Settings." (`token()`, 426-440)
- upstream 401: forget this account (2.1 clear + caches) then 409 "Your Fo sign-in expired. Sign in again in Settings."
- upstream 403: 403 "Fo declined access to that request."
- other upstream HTTP >= 400 (and any 3xx): 502 "Fo could not complete that (HTTP <code>)." (3xx from the pool surfaces as URLError -> next line)
- network/timeout: 502 "Could not reach Fo. Check your connection."
- body > 16 MiB: 502 "Fo sent an unexpectedly large reply."
- non-JSON body: 502 "Fo sent a reply Clovy could not read."; empty body = `{}`
- refresh (see 3.2) failing with upstream 400/401: forget, 409 "Your Fo sign-in expired. Sign in again in Settings."; any other refresh failure: 502 "Could not refresh Fo sign-in. Check your connection."

### 1.1 `GET /api/status` (shared; Fo part)
Consumer `useInbox.ts:481-505` (`setFo(state.fo)`, Fo chat ids join the sync set only when
`usingFoAccount`), `:524` (an unready Fo chat stays connected while it is the open one), `:534` (only
the open Fo chat syncs: "Each Fo chat is a call to Fo's servers"), `:492-493` (while any status has
`responding`, re-check status every 1 s, `linkingCheckMs`). `?refresh=1` forces nothing for Fo
(Fo's state is computed on every status call, `inbox_server.py:248-250`).

`connections()` adds (`inbox_server.py:244-254`, `wajo_fo.py:633-695`):
- `statuses["fo-<s>"] = {label:"Connected", detail:"Using <account name>.", ready:true, responding:<run open>}`
  for every chat in every signed-in account's `chats()` list (1.3); detail falls back to
  "Using your Fo account." when the profile name is empty. First account to list an id wins.
- `statuses.fo = {label:"Sign in to Fo", detail:"Open Connections and sign in with your Fo account.", ready:false}`
  only when `route == "account"` and not `signedIn`; else `statuses.fo` is whatever iMessage said.
- `fo = {route, signedIn, account, accounts, chats, error?}`:
  - `route`: `"imessage"|"account"` (2.2).
  - `accounts`: one row per signed-in account whose session survived this check, order
    `[primary, ...extras in accounts.json order]`: `{id:"primary"|"acct-<12hex>", account:<profile name> or "Account <i+1>" (i = index in the full list incl. a signed-out primary), signedIn:true, chatCount:len(chats()), canRemove:true, error?:<CALL-ERR text>}`.
  - `signedIn`: at least one account row.
  - `account`: first non-empty profile name, else `""`.
  - `chats`: every account's `chats()` rows, each tagged `accountId` and `accountName` (when non-empty).
  - `error`: first account error, when any.
  - An account whose `chats()` raises still gets a row (chatCount 0, `error`) unless that error
    signed it out (401), in which case it is dropped (`wajo_fo.py:652-661`).
The window's optimistic status for a chat it opens is `{label:"Connected", detail:"Using your Fo account.", ready:true}` (`useInbox.ts:240-258`).

### 1.2 `GET /api/messages/fo-<s>` and `POST /api/messages/fo-<s>`
Path regex `/api/messages/([A-Za-z0-9_-]+)` then `fo-([A-Za-z0-9_-]{1,200})` fullmatch
(`inbox_server.py:659-667`). Consumers: read `useInbox.ts:437-441` (open chat only, plus
`refreshThread` `:575`), send `useInbox.ts:1101-1104`.
- GET -> `Message[]` = `[{text, id, self, timestamp}]` from `history()` (1.8).
- POST JSON `{text}`: must be a string, stripped length 1..10000, else 400 "Enter a message between
  1 and 10,000 characters." (`inbox_server.py:348-350`). Starts a run (1.9) with the stripped text.
  Reply `{queued:false}` (no `sentMessageId`).
- POST `multipart/form-data` -> 415 "This connection does not support sending attachments."
  (`inbox_server.py:663-664`). The window never tries: `fo-*` statuses carry no `attachmentLimit`
  (`useInbox.ts:1046`).

### 1.3 Chat list rules (`chats()`, `wajo_fo.py:506-535`), used by status
Cached 20 s per account (`RECENTS_FOR`); `force` ignores the cache.
1. `GET agent /v1/sessions:recent?page_size=30&self_only=true`; take `pinnedSessions` as pinned rows
   (its `sessions` are ignored).
2. Page `GET agent /v1/sessions?page_size=50[&page_token=<t>]`, at most 5 pages (`RECENT_PAGES`),
   adding unseen rows, stopping when no `nextPageToken` or once there are >= 3 unpinned rows
   (`RECENT_CHATS`).
3. Drop from `fresh` (new chats, 1.6) and `viewed` (1.8) any id now listed.
4. Return `[...fresh, ...recents, ...viewed]` (all of them, up to ~250; the window trims with
   `foSidebarChats`, `model.ts:48-54`).

Row mapper `chat_row(row, pinned)` (`wajo_fo.py:71-78`), port exactly: skip unless
`sessionId` matches `[A-Za-z0-9_-]{1,200}`; skip `system` truthy or `parentSessionId` truthy (call
parts); `name` = stripped `sessionName` or "Untitled chat", first 120 chars; `pinned` = arg or
`row.pinned`; `kind` = `SESSION_CHANNEL_SMS`->`sms`, `_EMAIL`->`email`, `_VOICE`->`call`, anything
else `chat`; `at` = `lastActivityAt` or `""`. Output `{id:"fo-<s>", name, pinned, kind, at}`.

### 1.4 `GET /api/fo/history[?refresh=1]`
Consumer `FoHistory.tsx:51-52`. Reply `{chats: FoChat[]}` (`inbox_server.py:616-618`).
`all_chats(force)` (`wajo_fo.py:550-601`): per account, cached 60 s (`HISTORY_FOR`): page
`GET agent /v1/sessions?page_size=200[&page_token]`, at most 20 pages, `chat_row` each, dedupe;
then pins come from `chats(force)` (recents are the only pin source); sort by `at` string,
descending. Return `[...fresh not in list, ...list]`. With extra accounts: every signed-in account,
each row tagged `accountId` and `accountName` (only when the profile name is non-empty), dedupe by
id, a failing account skipped silently, then the merged list sorted by `at` descending. With only the
primary: rows are not tagged. Errors: CALL-ERR (single account).

### 1.5 `POST /api/fo/chats/fo-<s>/pin` `{pinned: bool}`
Consumers `App.tsx:1544`, `FoHistory.tsx:71`. Regex `/api/fo/chats/fo-([A-Za-z0-9_-]{1,200})/pin`
(`inbox_server.py:47,619-628`). Non-bool -> 400 "Say whether to pin the chat.". Owner account (1.10)
calls `POST agent /v1/sessions/<s>:pin|:unpin` body `{}`; on success sets `pinned` in every cached
list, zeroes the recents cache time, publishes a change. A refusal changes nothing (CALL-ERR). Reply
`{pinned}`.

### 1.6 `POST /api/fo/chats` `{accountId?}`
Consumer `App.tsx:1531` (sends `{}`; nothing in the window sends `accountId`). `inbox_server.py:611-615`,
`new_chat` (`wajo_fo.py:697-729`). Target: `accountId` string other than `primary` -> that extra, else
404 "That Fo account is not linked."; none/`primary` -> primary, or the first extra when the primary
is signed out. Then (agent id cached per account in memory) `GET agent /v1/agentHandles/fo` -> `id`
(must match the session regex, else 502 "Fo did not say which agent to talk to."), then
`POST agent /v1/agents/<agent>/sessions:generateId` body `{agentId:<agent>}` -> `sessionId` (regex,
else 502 "Fo did not start a new chat."). Reply
`{id:"fo-<s>", name:"New chat", pinned:false, kind:"chat", at:<now UTC ISO, "Z">, accountId}`; the row is
put first in `fresh`, its history cached as `[]` (nothing exists upstream until the first message),
change published. It stays "New chat" until a later `chats()` lists it.

### 1.7 Settings: route, sign-out, remove
Consumers `FoAccount.tsx:67-92`.
- `POST /api/fo/route` `{route}`: `imessage|account` else 400 "Choose iMessage or your Fo account.";
  writes `route.json`; publishes a change; reply `{route}` (`inbox_server.py:595-598`, `wajo_fo.py:317-322`).
  The window shows its own fallbacks "Fo sign-in did not finish." / "Clovy could not switch Fo to iMessage.".
- `POST /api/fo/signout` `{}`: primary only: best-effort `POST login /auth/native-signout`
  `{refreshToken}` (errors ignored, 10 s), then forget (2.1 delete, caches cleared, change published).
  Reply `{signedIn:false}` (`inbox_server.py:599-603`, `wajo_fo.py:454-475`). Used when the only
  account is `primary`. Does not promote an extra.
- `POST /api/fo/accounts/<primary|acct-[a-f0-9]{12}>/remove` `{}`: `primary` = signout above, reply
  `{removed:true, id:"primary"}`; an extra: removed from `accounts.json` first, then its signout;
  unknown -> 404 "That Fo account is not linked."; reply `{removed:true, id}` (`inbox_server.py:48,604-610`,
  `wajo_fo.py:537-548`). Window fallback "Clovy could not remove that Fo account.".

### 1.8 History of one chat (`history(s)`, `wajo_fo.py:733-763`)
Owner account (1.10). If the chat is not in fresh/recents/viewed but is in the history-page list, it
is appended to `viewed` (cap 20, oldest dropped) so it keeps a name and a ready status until recents
list it (pinned by `test_a_chat_opened_from_history_stays_in_status_until_recents_list_it`).
Fetch `GET agent /v1/sessions/<s>/events` (no paging params; inferred to return the whole chat) on
**every** call, except: while a run is open (use the cache unless none yet), or for a fresh chat
(cache `[]`). Mapper `history_messages(events)` (`wajo_fo.py:81-107`), port exactly:
- keep `author` in `user|assistant`, with an `id`, without `error`;
- user text: drop the event if `text.strip()` starts with any `INJECTED` prefix (list at
  `wajo_fo.py:45-53`, 12 strings, copy verbatim); else remove a trailing
  `\s*\[Attachments uploaded in this turn\.[\s\S]*?\]\s*$`;
- if `fileRefs[].filename` exist: text = lines of `[text.strip() if non-empty, "Attached: <name>"...]` joined by `\n`;
- drop if text is blank; else `{text, id, self: author=="user", timestamp: createdAt or null}` (text not otherwise stripped).
While a run is open, return `cache + [sent row if no self row in cache[before:] has the same
stripped text] + [live reply row if reply non-blank]`: sent `{text, id:"fo-sent-<12hex>", self:true, timestamp:<send time UTC ISO, "+00:00">}`,
reply `{text:<reply so far>, id:"fo-live-<12hex>", self:false, timestamp:<send time>}`.
The window sees the reply grow because status polls every 1 s while `responding` and each poll syncs
the open chat; there is no Fo push feed.

### 1.9 Send = one run per chat (`send`, `follow`, `wajo_fo.py:765-855`)
- A second send while that chat's run is open: 409 "Fo is still replying. Wait for it to finish, then send again.".
- Record the run (`before` = cached history length) before calling, then
  `POST agent /v1/sessions/<s>:run`, headers `Accept: application/x-ndjson, application/json`,
  `Content-Type: application/json`, `Authorization: Bearer <token>`, body `{chatMessage:<text>}`,
  read timeout 600 s, no redirects.
- Opening errors (run removed): 401 -> forget + 409 "Your Fo sign-in expired. Sign in again in
  Settings."; 403 -> 403 "Fo declined access to that chat."; 429 -> 429 "Fo is receiving too many
  messages. Try again in a moment."; other HTTP -> 502 "Fo did not accept the message. Check the chat
  before retrying."; network -> 502 "Could not reach Fo. Check the chat before retrying.". Token
  errors as CALL-ERR.
- Once the stream is open: publish a change, reply to the window, follow in the background:
  per non-blank line, parse JSON (bad line skipped), unwrap `{"result": {...}}`; stop on a frame with
  key `error` or `steered`; `reset` -> reply = ""; `textDelta.text` (non-empty string) appended;
  `textFinal.text` (non-empty) replaces; stop on `runDone` when it is not an object or its
  `status` lowercased minus `agent_run_status_` is not `running`. Stream/read errors end quietly.
- Always after: re-read events (success -> cache; failure -> drop cache so the next GET refetches),
  close the run, zero the recents cache time, publish a change.
- `responding` in status = a run is open for that chat.
Pinned by `test_a_reply_shows_while_it_streams_then_history_takes_over`,
`test_a_refused_send_raises_and_leaves_no_run`.

### 1.10 Which account owns a chat (`_owner`, `wajo_fo.py:282-305`)
For history, send and pin: the first of `[primary, ...extras]` whose memory knows the id (history
cache, open runs, fresh, recents, viewed, history list); else the primary when signed in; else the
first extra with a session; else the primary (which then says "Sign in to Fo in Settings.").

### 1.11 Sign-in (shell <-> service), `POST /api/fo/native/start|finish`
Consumer: the Tauri command `open_fo_login` (`desktop/src/main.rs:798-925`), called from
`FoAccount.tsx:67,73`. The shell posts to the core's public port with `X-Mossline-Native: <key>`
(`main.rs:405-446`); the core forwards to Agent Hub today. Gate: native key configured, `WajoFo`
present and header equal (constant-time) else 403 "Start Fo sign-in from the desktop app."
(`inbox_server.py:490-501`). Checked before the cookie gate, after the Host check.
- `start` -> `{url}` (`begin_login`, `wajo_fo.py:336-341`): new verifier = base64url(32 random bytes),
  no padding; challenge = base64url(SHA-256(verifier)), no padding; URL
  `https://login.wajo.ai/?return_to=wajo%3A%2F%2Fauth&code_challenge=<c>&code_challenge_method=S256`.
  One pending verifier (in the primary's memory); a new start replaces it; no expiry.
  The shell requires `https` and host `login.wajo.ai` (`main.rs:836-839`) and opens an incognito
  480x720 window titled "Sign in to Fo" that stops at any `wajo:` navigation and allows Google's
  popup (`main.rs:843-925`). Shell-side texts stay in Rust already: "Start Fo sign-in from Clovy
  Settings.", "Finish signing in to Fo in the open window.", "Fo sign-in could not start.",
  "Could not open the Fo sign-in window.", "Fo sign-in was closed before it finished.",
  "Clovy could not finish Fo sign-in." (fallback), "The local Fo service is unavailable." etc.
- `finish` `{callback}` -> `{ok:true}` (`finish_login`, `wajo_fo.py:352-392`): callback must be a
  string URL with scheme `wajo`, host `auth`, empty path, no fragment, no `error` param, exactly one
  `code` matching `\S{1,4096}`, else 400 "Fo did not return a usable sign-in. Try again."; no pending
  verifier -> 409 "Start Fo sign-in again from Clovy." (verifier consumed either way). Redeem (3.2).
  Account rule: same `user_id` as the primary -> replace primary; primary signed out and no extra has
  that user -> becomes primary; an extra has that user -> replace that extra (it stays an extra even
  while the primary is signed out); otherwise a new extra `acct-<12 hex>` is created and
  `accounts.json` rewritten. Then the route is set to `account`. (Internal result `{added, userId}`
  is not sent; the route replies `{ok:true}`.)
  Pinned by `test_signing_back_in_to_an_extra_account_does_not_copy_it_to_the_main_slot`,
  `test_an_extra_account_survives_a_failed_keychain_read`, `test_wajo_fo_unlimited_multi_account`.

### 1.12 Dead or unused Fo routes
- `GET /api/fo/inspector` -> `{route, accounts, pinnedChats, totalChats}` (`inbox_server.py:584-593`):
  no consumer in `src/`, `agent-hub/inbox.js` or tests.
- `/api/bridges` `fo` entry (`inbox_server.py:143-148`): its health function calls `fo.status()`,
  which `WajoFo` does not have, so it always reports `{"ready":false,"error":"'WajoFo' object has no attribute 'status'"}` (`bridge_core.py:390-401`). No window consumer. A bug; drop it.

### 1.13 Events
Every `on_change` (route change, forget/sign-out, pin, new chat, run open, run end, account removed;
extras chain to the primary, `wajo_fo.py:265,385`) clears Agent Hub's status cache and publishes
`status` and `fo` on Agent Hub's `/api/events` (`inbox_server.py:162-169`). The window refreshes status
on `status|fo|resync` there (`useInbox.ts:835`) and on `status` from `/api/core/events`
(`useInbox.ts:866-875`). Port: publish `status` on the core's events. Nothing in the window needs `fo`.

## 2. State an upgrading user already has (keep reading it)

`SUPPORT` = `~/Library/Application Support/Mossline` on macOS, else `$XDG_DATA_HOME/mossline` or
`~/.local/share/mossline` (`bridge_core.py:73-81`; the Rust `dot_dir()` parent is the same folder,
`main.rs:71-83`). Fo folder `SUPPORT/fo/`. JSON files are written atomically, 0600, folder 0700,
`indent=2` (`bridge_core.py:84-100`). Names have been stable since Fo was added (`1dc87492`, v0.1.0).

### 2.0 Process secret
`MOSS_DOT_NATIVE_KEY`, 64 hex chars, generated by the shell each launch (`main.rs:30-45,331`); the
core already holds it (`dot_core(Some(key))`).

### 2.1 Sessions (credentials)
- macOS: login Keychain generic password, service `com.clovy.fo.wajo`, account `clovy` for the
  primary, `clovy-acct-<12 hex>` for each extra (`wajo_fo.py:43,118-129`). Value =
  standard base64 (with padding) of compact JSON (`separators=(',',':')`)
  `{"wajo_token","refresh_token","user_id","session_expires_at"}` (exactly these four, all strings;
  expiry ISO 8601 with a zone). Written via `security -i` on stdin
  (`add-generic-password -U -a <acct> -s com.clovy.fo.wajo -w <b64>`), refused when that line is
  >= 4000 bytes, then read back and compared (`wajo_fo.py:145-164`); read with
  `find-generic-password -a <acct> -s com.clovy.fo.wajo -w`, base64-decoded leniently
  (`validate=False`) then JSON (`wajo_fo.py:131-143`); delete with `delete-generic-password`.
  `dot::accounts::Keychain::new(run, "com.clovy.fo.wajo")` already does stdin writes, trimmed reads
  and deletes with `safe_key` accepting these account names (`desktop/src/dot/accounts.rs:395-540`);
  a value that fits one line is stored as one item, which the old reader can read.
- Linux/other: `SUPPORT/fo/session.json` (primary) and `SUPPORT/fo/session-acct-<12hex>.json`
  (extras), plain JSON of the same dict, 0600 (`wajo_fo.py:121-152`).
- Saved fields are never shown; only `user_id` is compared (1.11).

### 2.2 `SUPPORT/fo/route.json`
`{"route": "imessage"|"account"}`. Missing/unreadable/other value -> `imessage`. Read on every use
(`wajo_fo.py:309-322`). Written by `/api/fo/route` and by every finished sign-in (`account`).

### 2.3 `SUPPORT/fo/accounts.json`
`[{"id":"acct-<12 hex>"}, ...]`, extras only, no tokens (pinned by
`test_wajo_fo_unlimited_multi_account`). Load: skip entries whose id does not match
`acct-[a-f0-9]{12}`; an entry whose Keychain read fails stays in the file (kept in an "unreadable"
list and rewritten on the next save) but is not active (`wajo_fo.py:240-275`, commit `2fcac3cc`).
Order of rows = extras order in status. Ids made with `secrets.token_hex(6)`.

### 2.4 Memory only (no disk cache to migrate)
Agent handle id, profile name (until sign-in changes), recents (20 s), history list (60 s),
`fresh`, `viewed` (20), history cache per chat, open runs, pending PKCE verifier. Lost on restart
today; fine to lose in the port.

## 3. Upstream protocol (all inferred unless tagged)

Style: Google API / grpc-gateway REST (`:run`, `:pin`, `sessions:recent`, `page_size`/`page_token`/
`nextPageToken`, server-streaming frames wrapped as `{"result": ...}` with `{"error": ...}` frames)
(inferred from paths and `frame_of`, `wajo_fo.py:110-115`, whose comment says the `result` wrapper was
seen from Fo's Android app).

### 3.1 Transport
HTTPS only, no redirects (a 3xx is an error), replies capped at 16 MiB, `Accept: application/json`,
`Authorization: Bearer <wajo_token>` on agent/user hosts; no User-Agent or client headers are set
(urllib's default UA on `:run`, none on pooled calls). Timeouts: calls 30 s, profile 10 s,
sign-in exchanges 25 s, sign-out 10 s, `:run` 600 s per read. Use `reqwest` with
`redirect::Policy::none()` like `grok::wire::http_client` (`desktop/src/grok/wire.rs:174-190`) and
`response.chunk()` for the stream (no `stream` feature needed, as `grok/wire.rs:358`).

### 3.2 Auth (`login.wajo.ai`)
- Sign-in page (1.11), PKCE S256, `return_to=wajo://auth`, result `wajo://auth?code=<code>` (in-repo; the redirect reaching the handler was to be checked live per the 2026-12-05 doc).
- `POST /auth/native-redeem` `{code, codeVerifier}` -> JSON with at least the four session fields.
- `POST /auth/native-refresh` `{refreshToken}` -> the same shape; the whole result replaces the
  session (so a rotated refresh token is kept; whether Wajo rotates is unknown).
- `POST /auth/native-signout` `{refreshToken}`, reply ignored.
- Exchange validation (`wajo_fo.py:394-414`): HTTP error -> `FoError("Fo could not finish sign-in (HTTP <code>).", status=<code>)`
  (so a failed finish answers the shell with the upstream status); network/JSON -> 502 "Could not
  reach Fo. Check your connection."; > 16 MiB -> 502 "Fo returned an unexpectedly large response.";
  not an object, expiry missing/zone-less/past, or any of `wajo_token`, `refresh_token`, `user_id` not
  a non-empty whitespace-free string -> 502 "Fo did not return a usable session. Try again.".
- Renewal (`token()`, `wajo_fo.py:426-452`): refresh when fewer than 60 s remain (an unparsable
  expiry refreshes every time); one refresh at a time per account, re-checking after the lock.
  Save to Keychain then memory; a failed save raises "Could not save the Fo sign-in in Keychain."
  (or "Could not verify the saved Fo sign-in in Keychain." / "Fo sign-in payload is too large for
  Keychain.", 409) and memory keeps the old session (see D6).
- Any 401 from agent/user hosts signs that account out locally (no upstream sign-out).

### 3.3 Agent API (`agent.api.wajo.ai`)
| Call | Request | Response fields read |
|---|---|---|
| `GET /v1/sessions:recent?page_size=30&self_only=true` | | `pinnedSessions[]` (doc-checked: rows carry `channel`, `lastActivityAt`) |
| `GET /v1/sessions?page_size=50\|200[&page_token=]` | | `sessions[]{sessionId, sessionName, system, parentSessionId, pinned, channel, lastActivityAt}`, `nextPageToken` (doc-checked: pages every session by last activity, ~490 of ~530 are call parts, ~200 per page) |
| `POST /v1/sessions/{s}:pin` / `:unpin` | `{}` | ignored (doc-checked) |
| `GET /v1/agentHandles/fo` | | `id` |
| `POST /v1/agents/{a}/sessions:generateId` | `{agentId}` | `sessionId` |
| `GET /v1/sessions/{s}/events` | | `events[]{id, author, text, error, fileRefs[]{filename}, createdAt}` |
| `POST /v1/sessions/{s}:run` | `{chatMessage}`, NDJSON | frames `started`, `textDelta{text}`, `textFinal{text}`, `reset`, `steered`, `error`, `runDone{status}` (statuses `AGENT_RUN_STATUS_RUNNING`, `..._COMPLETED`), optionally wrapped in `result` |
Not used (doc): `/v1/sessions:search` answered 501. Attachments, voice, archive, rename, delete,
input requests exist upstream but Clovy does not use them (2026-12-05 doc non-goals). **No files,
cards or live feed** for Fo today.

### 3.4 User API (`user.api.wajo.ai`)
`GET /v1/users/me/profile` -> `profile{displayName, firstName, lastName}` or the same fields flat;
name = `displayName` or "first last" or `""`; any error -> `""`, not cached (`wajo_fo.py:618-631`).

### 3.5 Stop points
- The client acts as Fo's own native app (PKCE + `native-*` endpoints, bearer token), with no client
  id, attestation or signing. If Wajo ever answers with App Attest / DeviceCheck / Play Integrity,
  a captcha or bot challenge, or requires app-identity headers or a client secret, stop that feature
  and report; never imitate one. Same rule as the Dot protocol rule in the architecture doc.
- Google sign-in in an embedded webview (the popup) is the shell's, unchanged by this port; if Google
  blocks it, that is a product decision, not something to work around.

## 4. Existing tests (what each pins)

`agent-hub/test_wajo_fo.py` (run by `pnpm test:agent-hub` via `python3 -m unittest`, so the
`ExtraAccountTests` class after the `__main__` guard still runs):
- `test_a_callback_is_redeemed_with_the_verifier_behind_its_challenge`: URL host/`return_to`, S256 challenge of the redeemed verifier, code passed, session saved, route `account`.
- `test_only_a_wajo_auth_callback_with_one_code_is_accepted`: six bad callbacks refused with no upstream call.
- `test_a_callback_without_a_started_sign_in_is_refused`.
- `test_an_expiring_session_is_refreshed_before_use`: < 60 s left -> refresh body `{refreshToken}`, new bearer used, saved.
- `test_a_refused_token_signs_out_here`: 401 on recents -> error, vault cleared, not active.
- `test_pinned_chats_come_first_and_system_or_child_sessions_are_left_out`: exact rows, "Untitled chat", query params, 20 s cache (2 calls).
- `test_a_new_chat_shows_until_fo_lists_it`: generateId flow, empty history, fresh row until listed with its real name.
- `test_each_chat_says_how_it_reached_fo_and_when`: channel -> kind, `at`.
- `test_recent_chats_read_on_until_three_when_call_parts_fill_a_page`: 3 pages read, order.
- `test_recent_chats_stop_after_five_pages`.
- `test_history_reads_every_page_newest_first_without_call_parts`: 200-page size, token, pins from recents, sort, 60 s cache.
- `test_history_stops_after_twenty_pages`.
- `test_a_chat_opened_from_history_stays_in_status_until_recents_list_it`: `viewed` and its status.
- `test_pinning_goes_through_fo_and_shows_at_once` / `test_a_refused_pin_changes_nothing`.
- `test_history_keeps_conversation_text_only`: the event mapper (injected, tool, error, attachment note + `Attached:`).
- `test_frames_may_be_wrapped_in_result`.
- `test_a_reply_shows_while_it_streams_then_history_takes_over`: run body, busy refusal, live merge, history replaces live.
- `test_a_refused_send_raises_and_leaves_no_run`: 429 status kept.
- `AgentHubTests`: `test_fo_sign_in_needs_the_desktop_secret` (403, then `{url}`), `test_status_lists_fo_chats_and_asks_to_sign_in_when_signed_out` (`responding` passes through, "Sign in to Fo" override), `test_fo_history_and_pin_routes` (`refresh=1`, pin regex `fo-Ab_c-1`, 400 on non-bool, cache cleared), `test_fo_chat_messages_go_through_the_fo_account` (strip, `{queued:false}`).
- `ExtraAccountTests`: `test_an_extra_account_survives_a_failed_keychain_read`, `test_signing_back_in_to_an_extra_account_does_not_copy_it_to_the_main_slot`.
`agent-hub/test_bridge_core.py:289` `test_wajo_fo_unlimited_multi_account`: two sign-ins -> one primary + one extra, `accounts.json` has no tokens, "Account 1/2" fallback names, history routed to the owning account's token, removing the extra leaves the primary.
Rust: `desktop/src/main.rs:1293` `reads_and_writes_the_strings_agent_hub_trades` (shell's `json_text` of the start URL and `json_string` of the callback; unchanged). `desktop/src/core.rs:420` passes `/api/messages/fo` through (iMessage; must keep forwarding). `desktop/src/dot/routes.rs:1449,1858` expect a hub status with `"fo": null` to pass through Dot's merge.
Frontend (unchanged by the port, must stay green): `src/test/fo-history.test.tsx`, `src/test/onboarding-connected.test.ts` (Fo account vs iMessage routes), `src/test/mossline.test.ts:1153-1180` (Fo group, `agentInfo`, `usingFoAccount`, `foReplying`).

## 5. What else depends on Fo code, and what can go

Depends on `wajo_fo.py` today (all in `agent-hub/inbox_server.py`): import (25); `FO_PIN`,
`FO_REMOVE_ACCOUNT` (47-48); `Inbox(fo=...)`, `self.fo`, `_on_fo_change`, the `fo` bridge registration
(118-148, 162-164); `connections()` Fo merge (244-254); `conversation`/`send` Fo branches (326-329,
351-354); native routes (490-501); `/api/fo/*` routes (584-628); the `FO_CHAT` check in the messages
route (660); `FoError` in the error handler (690); `fo = WajoFo() if native_key` (771). Also
`bug_report.agent_summary` lists "Fo" when any `fo`/`fo-*` status is ready (`bug_report.py:54-56,96-105`):
once `fo-*` statuses come from the core, Agent Hub only sees the iMessage `fo` status.
`package.json:16` lists `test_wajo_fo`; `test_bridge_core.py:289-377` imports `wajo_fo`.
Not Fo-only, keep: `bridge_core.NoRedirect` (only `wajo_fo` uses it; delete it with Fo if nothing else
does), `SUPPORT`, `write_private_json`, `SHARED_HTTP_POOL` (Beeper, Slack).
Keep for stage 3: `NAMES['fo']`, `fo_contact`, `search_imessage`, `/api/target/fo`, MacMessages `fo`.

Delete after the port passes its gate: `agent-hub/wajo_fo.py` (855 lines), `agent-hub/test_wajo_fo.py`,
`test_wajo_fo_unlimited_multi_account`, every Fo line above in `inbox_server.py` except the iMessage
ones, `test_wajo_fo` in `package.json`, and `NoRedirect` if unused. `main.rs` sign-in window code stays
(it is already Rust); only its two `hub_request("fo", ...)` calls start hitting the core instead of the
hub (same URL, so no shell change if the core claims `/api/fo/native/*`).

## 6. Open decisions (recommendation in bold)

- D1 Credentials: **keep service `com.clovy.fo.wajo`, accounts `clovy` / `clovy-acct-<id>`, value
  base64(JSON of the four fields), Linux `session*.json`; reuse `dot::accounts::Keychain`.** Gate 4 (no
  new sign-in) depends on it. A chunked write (only when > ~2.9 KB) is unreadable by an older app;
  acceptable once Python is gone.
- D2 Ownership of `route.json` and `/api/fo/route`: **the core owns them and applies the "Sign in to
  Fo" override to `statuses.fo` after merging the hub's iMessage status.** Agent Hub keeps serving the
  iMessage `fo` id untouched until stage 3.
- D3 Switch: **`CLOVY_FO_CORE` in the core plus an Agent Hub `--no-fo` flag (don't build `WajoFo`),
  as Dot and Grok did; when off, forward `/api/fo/*` and `fo-*` as today.** Remove both once deleted.
- D4 Live reply delivery: **keep today's model (status poll every 1 s while `responding`, open chat
  re-reads history) and publish `status` on run open/close; no new feed.** Optional later: throttled
  publish on deltas.
- D5 Background sync of non-open Fo chats / notifications for Fo replies you did not ask for: today
  none (only the open chat syncs). **Keep; the hidden window's 10 s tick still syncs the open chat, so
  a reply to your own send arrives with the window closed (gate 4).** Polling all chats with backoff
  (architecture doc §4) is a later product choice.
- D6 Renewal when Keychain refuses the save: today memory keeps the old session, so a rotated refresh
  token can be lost and the user signed out. **Keep the fresh session in memory and retry the save
  (as Dot's `a_renewal_keychain_will_not_take_is_kept_in_memory_with_attention`), still answering the
  call.** No visible change.
- D7 Bug report: **the core adds `X-Clovy-Fo-Ready: <n>` and Agent Hub adds `fo-core-<i>` ready
  entries, exactly like Dot/Grok (`inbox_server.py:413-430`, `core.rs:184-200`).** Otherwise a report
  says "Fo" only when iMessage Fo is ready.
- D8 `/api/fo/inspector` (no consumer) and the broken `fo` entry in `/api/bridges`: **port the
  inspector (4 lines from state) to keep the route, drop the bridges entry.**
- D9 Timestamps: sent row today uses `+00:00`, new chat `Z`, both with microseconds. **Emit RFC 3339
  UTC; the window parses with `Date` and matches sends by text, so the suffix does not matter.**
- D10 Keep `accountId` on `POST /api/fo/chats` and the "primary sign-out does not promote an extra" rule: **keep both.**

## 7. Suggested slices (each offline with a fake Wajo and fake `security`)

Model on `desktop/src/grok/` (wire, accounts, service, routes). Fake Wajo = a closure or local hyper
server answering by (method, path) and recording calls, like the Python `Wajo` helper.

**Batch A: pure logic and accounts**
- F1 `fo/wire.rs`: `chat_row`, `history_messages` (12 `INJECTED` prefixes verbatim, attachment-note
  regex), NDJSON line splitter across chunks, `frame_of`, run-frame reducer (delta/final/reset/stop
  rules), expiry parse, session validation, CALL-ERR mapping. Port the mapper, frame and validation tests.
- F2 `fo/accounts.rs`: Keychain/Linux-file session store (D1), `accounts.json` with unreadable-slot
  retention, `route.json`, PKCE start/finish with the account rule, redeem/refresh/signout with
  single-flight refresh and D6, 401 forget. Port `SignInTests`, `ExtraAccountTests`,
  `test_wajo_fo_unlimited_multi_account` (sign-in half). Then one live read-only check: the core reads
  the existing Keychain item and lists chats.

**Batch B: service and routes**
- F3 `fo/service.rs` list side: `chats()` (20 s, 5 pages, 3 unpinned), `all_chats()` (60 s, 20 pages,
  merge), profile, `viewed`, owner resolution, `state()` -> `/api/status` merge (`with_statuses`, D2
  override), `/api/fo/history`, `/pin`, `/chats`, `/route`, `/signout`, `/accounts/<id>/remove`,
  `/api/fo/inspector`, `/api/fo/native/start|finish` (process secret, loopback Host), `status` events.
  Port `ChatTests`, `HistoryTests`, `AgentHubTests`.
- F4 messages: `GET/POST /api/messages/fo-<s>` (10,000 limit, 415 for multipart), events fetch,
  run spawn on the tokio runtime with the open-run guard, live merge, `responding`, open/stream error
  texts, post-run reload. Port `SendTests` with a scripted chunked stream.

**Batch C: switch-over and delete**
- F5 `CLOVY_FO_CORE` + Agent Hub `--no-fo`, D7 header, live check in the dev app (status, chats, older
  history page, pin/unpin round trip, a short test message to Fo, sign-in carries over), packaged
  build, then delete per §5, re-run the full gate, measure the bundle, commit.

## Rulings (main session, 2026-12-14)
- Take every recommendation in section 6 as written (they keep today's behaviour), including the CLOVY_FO_CORE switch with Agent Hub --no-fo, 1 s polling while Fo replies, X-Clovy-Fo-Ready for bug reports, and the core owning fo/route.json and the "Sign in to Fo" override while Agent Hub keeps the iMessage `fo` status.
- D6: keep a refreshed session in memory and retry the Keychain save (as Dot's accounts.rs does); never drop a rotated refresh token.
- Fix /api/bridges' broken fo entry by removing it (nothing reads it).
- If Wajo ever asks for attestation or app-identity headers, stop that feature and report; never imitate one.
