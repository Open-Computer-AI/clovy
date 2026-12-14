# Slack port contract (stage 2: the rest of Slack into the Rust core)

Read-only survey, 2026-12-14, tree at `24c6519c`. Paths are repo-relative. Only code, tests and
in-repo docs were read; no tokens, Keychain items or message content.
Tags: "in-repo" = what the code does; "inferred" = Slack's own behaviour, not checked here.

## 0. Shape of today's path

```
window fetch /api/slack/*  ->  core (desktop/src/core.rs:172-260, claims nothing under /api/slack/)
                           ->  Agent Hub inbox_server.py:470-506  ->  SlackDirect (slack_direct.py:209)
                                                                   ->  https://slack.com/api/<method>
Agent Hub SlackDirect.watch ->  POST /api/core/slack/watch (core, slack.rs:363-448)
                            <-  NDJSON lines from slack::run (Socket Mode, slack.rs:286-320)
window "send"               ->  GET /api/slack/threads/<root>/composer, then Tauri
                                invoke open_slack_composer (main.rs:1006-1073) + slack-send.js
```

- `SlackDirect` exists only when Agent Hub has `MOSS_DOT_NATIVE_KEY` (`inbox_server.py:681-684`),
  which the app always sets. Without it every `/api/slack/*` falls to 404 "This inbox route does
  not exist." (`inbox_server.py:601`).
- `SlackDirect.start()` runs once at launch (`inbox_server.py:709-710`): it loads the saved
  connection and starts the watch if `user, app, channel, actor, team` are all truthy
  (`slack_direct.py:225-228`).
- There is no disconnect/forget route; `connect` overwrites.

## 1. Routes the window calls

### 1.0 Gate and errors (shared, same as Fo; reuse `DotCore::admit`, `dot/routes.rs:436-474`)

Order (`inbox_server.py:413-470`): Host must be a known loopback host (403 "Open the inbox using its
loopback URL."); cookie `inbox_session` (400 on a bad cookie header, 403 missing/wrong: "Open Clovy
to start a local session."); every POST needs an allowed `Origin` (403 "Send requests must come
from Clovy."). Only then is `/api/slack/` matched.

Then, for **every** `/api/slack/*` path before the action is picked: query `cursor` (default `''`)
longer than 512 chars -> 400 "Invalid Slack history cursor." (`inbox_server.py:474-476`).

JSON bodies (`read_body`, `inbox_server.py:649-662`): `Content-Type: application/json`,
`0 < Content-Length <= 70000`, else 400 "Send a small JSON object."; bad JSON 400 "The JSON request
is invalid."; non-object 400 "Send a JSON object.".

Errors are `{"error": text}` with JSON content type. `SlackError(text, status)` defaults to **409**
(`slack_direct.py:42-47`, `inbox_server.py:604-605`). A `KeyError/ValueError/OSError/...` escaping
(e.g. `auth.test` without `user_id`, `slack_direct.py:246`) -> 502 "The connector could not complete
this request. Check the conversation before retrying a send." (`inbox_server.py:612-613`).
An unmatched `/api/slack/...` (wrong method, bad ts, unknown action, `POST .../composer`) falls
through to 404 "This inbox route does not exist.".

The window reads `data.error` on non-2xx and needs a JSON content type, else it shows "The local
inbox service is unavailable." (`src/mossline/useInbox.ts:168-190`).

**Slack Web API error texts (`slack_api`, `slack_direct.py:50-84`)**, referred to as **API-ERR**:

| Condition | Status | Text |
|---|---|---|
| transport failure (pool error, timeout, >16 MiB) | 502 | Clovy could not reach Slack. Check your connection. |
| HTTP 429 | 429 | Slack is limiting history requests. Try again shortly. |
| other HTTP >= 300 (redirects are not followed) | 502 | Slack could not complete this request. |
| body not JSON | 502 | Clovy could not reach Slack. Check your connection. |
| `ok` not true, `error` = `invalid_auth` | 409 | Slack rejected this token. Check which token you copied. |
| `not_authed` | 409 | Slack requires authorization. |
| `token_revoked` | 409 | The Slack token was revoked. Reconnect in Clovy. |
| `missing_scope` | 409 | Install Clovy Instinct with the user permissions in the manifest. |
| `channel_not_found` | 409 | This Slack account cannot open the specified direct message. |
| `thread_not_found` | 409 | Slack could not find that thread. |
| `not_in_channel` | 409 | This Slack account is not a member of the direct message. |
| any other `error` / non-object | 409 | Slack declined this request. Check the chat before retrying. |

"Connected" precondition (`selected`, `slack_direct.py:275-279`), referred to as **NOT-READY**:
409 "Connect the Instinct direct message to Slack first."

### 1.1 `GET /api/slack/status`

Response 200: `{"ready": bool, "live": bool, "workspace": string|null, "manifest": MANIFEST}`
(`inbox_server.py:477-479`, `slack_direct.py:281-284`). `workspace` is JSON `null` when not
connected. `MANIFEST` is the literal at `slack_direct.py:24-32`; keep it byte-for-byte in shape:

```json
{"display_information": {"name": "Clovy Instinct",
  "description": "Read and reply to your Instinct DM in Clovy."},
 "oauth_config": {"scopes": {"user": ["im:read", "im:history", "chat:write"]}},
 "settings": {"socket_mode_enabled": true,
  "event_subscriptions": {"user_events": ["message.im"]}}}
```

Consumers: `useSlackInbox.ts:239-266` (called right after `/api/session`, retried 2 s doubling to
15 s on error); `SlackInbox.tsx:15,33-47` (shows and copies the manifest), `SlackInbox.tsx:101-109`
("Retry connection" and the Connect button disabled until a status arrived), `SlackInbox.tsx:182,205-207`
(`ready` picks the connected view; `!live` shows "Connecting to Slack…"), `App.tsx:2377`
(`slackReady` for onboarding), `App.tsx:2386` + `onboarding/gate.ts:28-30` (onboarding waits until
Slack status or an error is known), `App.tsx:2935` (Retry now).

### 1.2 `POST /api/slack/connect` `{userToken, appToken, conversation}`

`slack_direct.py:230-250`. In order:
1. `userToken` must be a string matching `xoxp-[A-Za-z0-9-]+` after trim, else 400 "Enter the User
   OAuth Token from Slack OAuth & Permissions."
2. `appToken`: `xapp-[A-Za-z0-9-]+` after trim, else 400 "Enter the app-level token from Slack Basic
   Information."
3. `conversation` -> `dm_id` (`slack_direct.py:87-98`): trimmed string that is itself
   `D[A-Z0-9]{8,15}`, or an `https` URL whose hostname ends `.slack.com` with a path segment matching
   that regex (first one wins). Else 400 "Paste a link to your Instinct direct message or one of its
   threads."
4. `auth.test` (user token) -> `user_id`, `team_id`, `team` (API-ERR).
5. `conversations.info channel=<D>` (user token); `channel.is_im` must be true and `channel.id == D`,
   else 409 "Choose the exact one-to-one Slack DM with Instinct."
6. `conversations.history channel=<D> limit=1` (user token), a history-scope probe.
7. `apps.connections.open` (app token), a token probe; the returned URL is discarded.
8. Save `{user, app, channel, actor: user_id, team: team_id, workspace: team or "Slack"}` (section 2;
   failure 409 "Could not save the Slack connection in Keychain." / non-mac "Could not save the Slack
   connection."), then `use()` it (section 3.4).

Response 200: `status()` = `{ready, live, workspace}` **without** `manifest`. Consumer:
`useSlackInbox.ts:464-481` (resets list, history, marks, cursors, selection; `setStatus(result)`),
form at `SlackInbox.tsx:51-110` (labels "Instinct DM or thread link", "User OAuth token",
"App-level token"; button "Connect Slack"/"Connecting…").

### 1.3 `GET /api/slack/threads?cursor=<c>`

`slack_direct.py:355-375`. NOT-READY; `conversations.history channel=<D> limit=30 [cursor]` (user
token, API-ERR). For each object message whose row is valid (1.6) **and** whose `thread_ts` is
missing, `""`, or equal to its own `ts` (roots and standalone messages; replies broadcast to the
channel are skipped):
`{...row, "replies": message.reply_count ?? 0 (passed through as-is), "lastReply": latest_reply if
it matches TS else row.id, "title"?: assistant_app_thread.title trimmed, only when non-empty}`.
Response `{"threads": [...], "next": response_metadata.next_cursor or ""}`. One Slack call per list
(pinned, `test_slack_direct.py:50-51`).

Consumer: `useSlackInbox.ts:142-183` (merges by id, sorts by `lastReply` string desc, derives unread
marks from `lastReply`), `SlackInbox.tsx` list, `App.tsx:1438,1962-1976` (titles, search).

### 1.4 `GET /api/slack/threads/<root>?cursor=<c>&afterTs=<ts>`

`<root>` must fullmatch TS `[0-9]{1,12}\.[0-9]{6}` (`slack_direct.py:33`, `inbox_server.py:498`),
else 404. `afterTs` (note: **not** `after`), if non-empty, must match TS, else 400 "Invalid Slack
message timestamp." (`inbox_server.py:500-502`). NOT-READY; `conversations.replies channel=<D>
ts=<root> limit=50 [cursor] [oldest=afterTs]` (API-ERR). Response `{"messages": [row...], "next":
next_cursor or ""}`; invalid rows dropped (`slack_direct.py:377-388`).

Consumer: `useSlackInbox.ts:184-237` (merge by id, sort by id asc; `after` fetches keep the old
`next`; confirms a pending composer send by matching `self && !appSent && id > after && id >=
started` and text equality after entity decode or `slackPlain`), refetch with `afterTs` after
update events (`useSlackInbox.ts:323-329`), more replies (`:446-460`).

### 1.5 `POST /api/slack/threads/<root>` `{text}` (send through the API; the window does not call it)

`slack_direct.py:408-420`. `text` must be a string with `0 < len(text.strip()) <= 10000` (code
points), else 400 "Enter a reply between 1 and 10,000 characters."; NOT-READY; `chat.postMessage
channel=<D> thread_ts=<root> text=<stripped> unfurl_links=false unfurl_media=false` (API-ERR); the
returned `message` must give a valid row, else 409 "Slack did not return a message confirmation.
Check the thread before retrying."; if the connection is unchanged, publish
`{"thread": root, "incoming": false, "ts": id}`. Response: the row. No window caller (grep of
`src/`); pinned by `test_slack_direct.py:21-40,61-80`. Quirk not to copy: Python routes **HEAD**
`/api/slack/threads/<root>` to this send branch without the Origin check (`inbox_server.py:503-506`,
the Origin check is POST-only at `:468`); the port should take POST only.

### 1.6 Row (one message), `row()`, `slack_direct.py:138-156`

Dropped unless `ts` is a TS string. `{"id": ts, "text": text.strip() (non-string -> ""), "self":
message.user == actor, "timestamp": ISO-8601 UTC, "appSent": bool(app_id or bot_id),
"attachmentNames"?: [file.title or file.name, non-empty strings only], present only when non-empty}`.
Timestamp is Python `datetime.fromtimestamp(float(ts), utc).isoformat()`: `2026-11-30T10:00:00.846839+00:00`,
with `.ffffff` omitted when the microseconds are 0 and `+00:00` (not `Z`). Recommend formatting from
the ts digits (exact) rather than through `f64`; the window only parses it as a date.

### 1.7 `GET /api/slack/threads/<root>/composer`

`<root>` TS. `slack_direct.py:390-406`. NOT-READY; `chat.getPermalink` as **GET** with query
`channel=<D>&message_ts=<root>` (user token, API-ERR). Validate, else 409 "Slack did not return a
valid link to that thread.": permalink scheme `https`, hostname ends `.slack.com`, netloc equals
the lowercased hostname (no port, userinfo or upper case), path exactly
`/archives/<D>/p<root without the dot>`, query `thread_ts` absent or exactly `[root]`, `cid` absent
or exactly `[D]`, no fragment, and response `channel == D`. Response
`{"url": "https://<host>/messages/<D>/p<digits>?thread_ts=<root>", "team": team, "channel": D, "root": root}`.

Consumer: `useSlackInbox.ts:46-50` -> `invoke("open_slack_composer", {...target, text?})`. The shell
re-validates (`main.rs:969-1003`: channel `D` + 1..15 of `[A-Z0-9]`, team `T...`, url path and query
exactly as above), refuses a second window when sending ("Finish or close the Slack window, then
send again in Clovy."), opens `slack-composer` (title "Instinct · Slack", 1040x740, macOS data
store `ClovySlackData01`, Safari UA on macOS 26+), and injects `slack-send.js` with a 35 s deadline,
which types into the thread composer on `app.slack.com` and clicks send once (sessionStorage guard,
never over an existing draft, never with "also send to channel" checked). The window waits up to
42 s for the confirming reply (`useSlackInbox.ts:482-515`, error "Slack hasn’t confirmed the send.
Check the Slack window before trying again.") and closes the window via `close_slack_composer`.
Without Tauri: "Open the Clovy desktop app to send through Slack." (`useSlackInbox.ts:47`). The
inspector's "Open Instinct on Slack" and "Open in Slack" call this without text.

### 1.8 `GET /api/slack/updates?after=<revision>` (long poll)

`after` (default `"0"`) must match `[0-9]{1,16}`, else 400 "Invalid Slack update cursor."
(`inbox_server.py:487-491`). Works whether or not Slack is connected. `updates()`
(`slack_direct.py:296-301`): wait up to **20 s** until `revision != after` (or stopping), then
`missed = after > revision || (events non-empty && after != 0 && after < events[0].revision - 1)`;
response `{"revision": n, "live": bool, "missed": bool, "events": [...]}` where events are every
buffered event if `missed`, else those with revision > `after`. Buffer: last **120** events
(`deque(maxlen=120)`), revision starts at 0 and bumps by 1 per published event. A timeout returns the
same revision and `[]`.

Event kinds the window sees (`Update` type, `useSlackInbox.ts:26-31`):
- `{"reset": true}` from `use()` (startup with a saved connection, or connect);
- `{"live": true, "reset": true}` socket hello (from the core's `slack::run`);
- `{"live": false}` socket dropped / attempt failed / stream ended / app token rejected;
- `{"thread": root, "ts": ts, "incoming": bool}` per message in the DM (`slack.rs:136-168`) or after
  an API send (`incoming: false`).

Any event with a `live` key sets `status.live`. Consumer: `useSlackInbox.ts:273-344` (starts at
`after=0` once `status.ready`; uses `revision`; `live` updates the status; `thread`+`ts` drive unread
marks in localStorage `mossline:slackThreadMarks`; `reset`, `thread` or `missed` reload the list after
850 ms; the open thread refetches after 350 ms with `afterTs`; on a failed poll sets `live:false` and
retries after 3 s). Unread counts feed the sidebar row and badge (`App.tsx:2153,2263-2278`).

### 1.9 `/api/status`, `/api/events`, `/api/bridges`

- **`/api/status` has no Slack entries today.** `Inbox.connections()` builds `statuses` only for
  `instinct`, `fo`, `boardy` (`inbox_server.py:38-42,240-291`); `statuses.instinct` is the iMessage
  (or Beeper) route, not Slack. Slack readiness is only `/api/slack/status`. `bug_report.py:54-55`
  knows a `slack` kind and `test_bug_report.py:108` feeds one, but no producer emits it, so bug
  reports never list Slack today.
- `/api/events` (SSE): every Slack publish also emits topic `slack` `{thread}` on the hub bus
  (`inbox_server.py:139-140`); the window's listener ignores that topic
  (`useInbox.ts:833-841` reacts to `status`, `fo`, `resync`, `messages` only).
- `/api/bridges`: a `slack` entry (`slack-socket-mode`, status = `status()`) (`inbox_server.py:141-145`);
  nothing in `src/` reads `/api/bridges`.

## 2. State on disk and in Keychain (what upgrading users have)

- **macOS Keychain** (login keychain), generic password, service `com.clovy.instinct.slack`,
  account `clovy` (`slack_direct.py:38-39,126-135`). Value: **base64 of compact JSON**
  (`separators=(',',':')`) of `{"user","app","channel","actor","team","workspace"}` (key order as
  written in `slack_direct.py:246-247`). Written with `security -i` and the line
  `add-generic-password -U -a clovy -s com.clovy.instinct.slack -w <b64>\n` on stdin (never argv),
  then read back and compared; mismatch -> 409 "Could not save the Slack connection in Keychain."
  Read with `find-generic-password -a clovy -s com.clovy.instinct.slack -w` (8 s timeout), base64
  decoded leniently (trailing newline ignored), JSON. Any failure reads as "not connected". The
  value is a few hundred bytes, far under the 4000-byte `security -i` line limit, so
  `dot::accounts::Keychain` (`dot/accounts.rs:403-470`) can read and write it unchunked; never write
  the `chunks:` form for it (a downgrade could not read it).
- **Other platforms**: `SUPPORT/slack/connection.json`, plain JSON object, written atomically 0600
  in a 0700 dir (`bridge_core.write_private_json`, `bridge_core.py:84`); `SUPPORT` =
  `$XDG_DATA_HOME/mossline` or `~/.local/share/mossline` (`bridge_core.py:73-81`). Error
  "Could not save the Slack connection." 409.
- **Memory only**: revision, event buffer, `live`. Nothing else is cached.
- **Window localStorage** (unchanged by the port): `mossline:slackThreadMarks`, thread tabs.
- **WebKit data store `ClovySlackData01`**: the user's Slack web sign-in for the composer window
  (`main.rs:1052`). Keep the identifier, or every user signs in to Slack again.

## 3. Slack APIs, tokens and the socket hand-off

### 3.1 Web API calls (`https://slack.com/api/<method>`)

All via the shared pool (`bridge_core.py:189-256`): `Authorization: Bearer <token>`, form-encoded
POST (`application/x-www-form-urlencoded`) except `chat.getPermalink` (GET, query string); 12 s
timeout; TLS verified; redirects not followed; 16 MiB cap; one retry only for a reused idempotent
(GET) connection. **No Retry-After handling, no automatic retry, no pagination loops**: 429 is
surfaced (API-ERR) and the window's own timers retry.

| Method | Token | Scope (Slack's; inferred) | Used by | Fields |
|---|---|---|---|---|
| `auth.test` | user `xoxp-` | none | connect | reads `user_id`, `team_id`, `team` |
| `conversations.info` | user | `im:read` | connect | `channel`; reads `channel.is_im`, `channel.id` |
| `conversations.history` | user | `im:history` | connect (`limit=1`), threads (`limit=30`, `cursor`) | reads `messages`, `response_metadata.next_cursor` |
| `conversations.replies` | user | `im:history` | thread (`ts`, `limit=50`, `cursor`, `oldest`) | same |
| `chat.getPermalink` (GET) | user | none | composer (`channel`, `message_ts`) | reads `permalink`, `channel` |
| `chat.postMessage` | user | `chat:write` | send (unused by window) | `thread_ts`, `text`, `unfurl_links=false`, `unfurl_media=false`; reads `message` |
| `apps.connections.open` | app `xapp-` | `connections:write` | connect probe (Python), every socket open (core, `slack.rs:179-210`) | reads `url` |

Manifest: user scopes `im:read im:history chat:write`, Socket Mode on, user event `message.im`;
the setup copy asks for an app-level token with `connections:write` (`SlackInbox.tsx:30`).

### 3.2 Socket hand-off today

Agent Hub `CoreWatch` (`slack_direct.py:166-206`) POSTs `/api/core/slack/watch` to
`127.0.0.1:<public port>` with `X-Mossline-Native: <process secret>` and body
`{app, channel, team, actor}` (never the user token, pinned `test_live_feeds.py:112-113`). The core
(`slack.rs:363-448`) checks Host `127.0.0.1:<public>` (403 "Open Clovy from its loopback URL."), the
secret (403 "Only Clovy's local service may watch Slack."), body <= 4096 with four non-empty fields
<= 512 (400 "Send the Slack app token, channel, team and actor."), then streams NDJSON
(`application/x-ndjson`), an empty keepalive line every 15 s, one watch at a time (a new one aborts
the old, since Slack gives each event to one socket). Inside, `run` (`slack.rs:286-320`) opens the
address, keeps the socket (12 s start, 10 min silence -> replace, acks every `envelope_id`,
`disconnect` -> reopen), backs off 2 s doubling to 60 s, and on `invalid_auth`, `token_revoked`,
`not_authed`, `account_inactive` sends `{"live":false,"authError":true}` and stops.

Agent Hub reads lines with a 60 s read timeout (`slack_direct.py:37,185-194`); for each JSON object:
`authError` -> `live=false`, publish `{"live": false}` (not the authError line) and stop for good
(until the next connect or restart); else a `live` key sets `live` (true resets Agent Hub's backoff)
and the line is published verbatim. Stream end -> publish `{"live": false}`, retry after 2 s doubling
to 60 s. A new connection or stop hangs up the old stream (`slack_direct.py:257-273,303-353`).

**After the port** the core calls `slack::run` in process with its own `mpsc` receiver and applies
the same translation; the watch route, `SlackCore::answer/claims/start` and Agent Hub's outer
reconnect loop all go (the core's `run` already reconnects). Agent Hub's Slack must be off whenever
the core runs Slack, or the two sockets split the events.

## 4. Existing tests (what each pins)

`agent-hub/test_slack_direct.py` (run by `package.json:16`):
- `:21` read and send share the root: list id, replies `ts=root`, `chat.postMessage` with
  `channel`/`thread_ts`, and the send publishes `{thread, incoming:false, ts}`.
- `:42` `title` from `assistant_app_thread.title`, `lastReply` from `latest_reply`, one call per list.
- `:53` files become `attachmentNames` (name or title), text unchanged.
- `:61` POST to a thread needs the allowed Origin (403 and no send otherwise).
- `:82` `dm_id`: `*.slack.com` archive link -> D id; other hosts and `C...` ids refused.
- `:87` composer: getPermalink GET args, URL rewrite to `/messages/...?thread_ts=`, mismatched
  `thread_ts` refused.

`agent-hub/test_live_feeds.py` (SlackDirect against a fake core):
- `:101` watch body is exactly `{app, channel, team, actor}` with the secret; lines published;
  junk lines skipped; event order `[reset, {live,reset}, event]`.
- `:117` an ended stream publishes `{live:false}` and reopens.
- `:125` authError: one request only, `live` false, `{live:false}` published, authError line not.
- `:135` a refused watch (403) is retried with backoff.
- `:142` replacing or stopping the connection hangs up and reopens with the new channel.
- `:157` with no core: `status()` is `{ready:true, live:false, workspace}`, no watch.

`desktop/src/slack.rs` tests (keep, except the route test):
- `:504` events only for the watched team and DM; `message_changed` / `previous_message` ts;
  thread from `thread_ts`; `incoming` false for actor and subtypes other than `bot_message`.
- `:565` socket addresses: only `wss` on `*.slack.com`, no port/userinfo.
- `:706` acks each envelope, hello -> `{live,reset}`, passes DM messages on.
- `:763` a rejected app token stops the watch with `authError`.
- `:787` other failures back off and retry.
- `:823` a silent socket is replaced.
- `:912` the watch route's Host / secret / body checks and streaming (delete with the route).

Frontend (unchanged by the port; they fake `fetch`, so they pin the shapes):
- `src/test/mossline.test.ts:134,147,180` thread view, tabs, day grouping;
  `:189-270` status `{ready, live}`, `threads?` list, `threads/<root>/composer` target passed to
  `open_slack_composer` with `text`, `threads/<root>` history, and an `updates` reply
  `{revision, live, events:[{thread, incoming, ts}]}` triggering a 350 ms refetch (note: no
  `missed`/`next` in the fakes, so both stay optional for the window).
- `src/test/mossline.test.ts:1403-1460,1591` Slack text formatting (window only).
- `src/test/onboarding-{gate,connected,flow,agents}.test.*` `slackReady` / "Slack answered" rules.

No Rust tests cover `slack_thread_url` / `open_slack_composer` in `main.rs`.

## 5. What can be deleted after the port, and who imports `slack_direct`

Importers: `agent-hub/inbox_server.py:24` (`MANIFEST`, `TIMESTAMP`, `SlackDirect`, `SlackError`),
`agent-hub/test_slack_direct.py:5`, `agent-hub/test_live_feeds.py:13`. Nothing else
(`bridge_core.py` only mentions Slack in comments at `:3,280,364`).

Delete:
- `agent-hub/slack_direct.py` (420 lines), `agent-hub/test_slack_direct.py`,
  `agent-hub/test_live_feeds.py` (Slack only), and both from `package.json:16`.
- In `inbox_server.py`: the import (`:24`), the `slack` parameter/attribute and hub registration
  (`:114,127,139-145`), the `/api/slack/` block (`:470-506`), `SlackError` in the except (`:604`),
  `SlackDirect` construction and `start()` (`:682-685,704,709-710`). `test_slack_direct.py:61-80`
  built `Inbox(..., slack=...)`, so port that origin test to Rust before deleting.
- In the core: `SlackCore::claims/answer/start`, `WATCH_PATH`, `refusal`/`same` if unused, the route
  test `slack.rs:912`, and the `slack` claim at `core.rs:180-182`, replaced by the new routes.
- Keep: `slack::run`, `event`, `Endpoints`, `Timing` and their tests; `main.rs:950-1086` and
  `slack-send.js` (see D1); `bug_report.py`'s `slack` kind (harmless).

## 6. Open decisions (recommendation in bold)

- **D1 Send path.** The stage table (`2026-12-13-unified-agent-core.md:160`) says "send with
  `chat.postMessage`" and delete the composer webview, but section 6 of that doc asks to check it
  "looks the same" first. A user-token `chat.postMessage` carries the app's id (inferred: Slack
  labels it as sent with the app), and the window already treats `appSent` messages as not yours
  for send confirmation (`useSlackInbox.ts:197-201`). **Keep the composer webview as the window's
  send path; port `POST /api/slack/threads/<root>` as-is (POST only) so nothing regresses; switching
  is a separate, live-checked change.**
- **D2 Switch.** **Mirror Fo: `CLOVY_SLACK_CORE` makes the core claim `/api/slack/*` and run the
  socket in process, and passes Agent Hub a `--no-slack` flag (skip constructing `SlackDirect`), so
  only one socket exists; delete the switch with the Python.**
- **D3 Where state lives.** **Same Keychain item and format, same non-mac file
  (`SUPPORT/slack/connection.json`); read on launch, write with verify-after-write.** No migration.
- **D4 Update feed.** **Keep the long poll exactly (20 s wait, 120-event buffer, `missed` rule,
  `after` param); no `/api/core/events` topic** (the window does not read one for Slack, and a
  hidden window's fetch keeps running).
- **D5 `/api/status`.** **Add no `slack` entry** (today has none; the window reads Slack readiness
  from `/api/slack/status`). Optionally an `X-Clovy-Slack-Ready` header for the bug report later;
  out of scope.
- **D6 `/api/bridges` slack entry and `slack` SSE topic.** **Drop both** (nothing reads them), as Fo did.
- **D7 Probe on connect.** **Keep `apps.connections.open` as the app-token check** even though the
  socket opens its own address right after; it gives the exact API-ERR texts at connect time.
- **D8 Rate limits.** **Keep: surface 429 with its text, no retry.** Honouring `Retry-After` is a
  behaviour change.
- **D9 Quirks.** **Do not copy HEAD-as-send; do copy the 512-char `cursor` check on every Slack
  path and the 404 fall-through texts.** Format `timestamp` from the ts digits (1.6).
- **D10 authError.** **Keep: stop until the next connect or launch, `live:false`, no special
  status text** (the window shows "Connecting to Slack…").

## 7. Slices (offline: fake Slack HTTP server, fake `security`, no network)

Suggested layout: `desktop/src/slack/{mod.rs (today's socket code), wire.rs, api.rs, store.rs,
service.rs, routes.rs}`, reusing `dot::accounts::{Keychain, Run, write_private}`,
`DotCore::admit` and the routes helpers Fo uses.

**Batch A (one worker): pure pieces and the feed**
1. `wire.rs`: TS / D-id checks, `dm_id`, `row` (incl. timestamp format and `appSent`,
   `attachmentNames`), the thread-list filter and `title`, permalink -> composer URL validation,
   API-ERR mapping. Tests: port `test_slack_direct.py:42,53,82,87` as pure tests plus the edge cases
   in 1.3, 1.6, 1.7.
2. `store.rs`: load/save the connection (Keychain via fake `security`, file elsewhere),
   verify-after-write, "all five fields" rule. Test: reads an item in exactly Agent Hub's format and
   writes the same bytes back.
3. `api.rs`: one `call(token, method, fields, get)` with injectable base URL; 12 s timeout, no
   redirects, 16 MiB cap; every API-ERR row as a test.
4. Feed: revision, 120-event buffer, `missed`, 20 s long poll (tokio `Notify`/`watch`), `live`;
   the in-process watcher around `slack::run` with the 3.2 translation, replaced on connect.
   Tests: port `test_live_feeds.py:101-157` against a fake socket/open endpoint (reuse
   `slack.rs` test fakes).

**Batch B (one worker): service, routes, switch, then delete**
5. `service.rs`: `connect`, `threads`, `thread`, `composer`, `send` with NOT-READY and the order in
   1.2. Tests: port `test_slack_direct.py:21`, plus each connect refusal and the save failure.
6. `routes.rs` + `core.rs`: claim `GET status|threads|updates|threads/<ts>|threads/<ts>/composer`,
   `POST connect|threads/<ts>` behind `CLOVY_SLACK_CORE`; gate via `admit`; query and body checks
   with the exact texts; unmatched `/api/slack/*` forwarded (Agent Hub's 404). Agent Hub
   `--no-slack`. Tests: port `test_slack_direct.py:61` (origin), cookie, cursor length, `after` and
   `afterTs` validation, error JSON shape.
7. Live check (gate 4/5: list, scroll, unread, a test reply in the Instinct DM via the composer,
   `live: true`, no new sign-in), then delete per section 5 and the switch; re-run the full gate.

## Rulings (2026-12-14)

Every recommendation in section 6 is taken as written (D1 to D10). The composer webview stays
the send path; moving sends to `chat.postMessage` is a separate, live-checked change and not part
of this stage.
