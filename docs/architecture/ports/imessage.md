# iMessage port contract (stage 3: Apple Messages into the Rust core)

Read-only survey, 2026-12-14, tree at `24c6519c` (after the Fo stage). Paths are repo-relative.
Only code, tests and docs were read; no `chat.db`, no `imessage.json`, no message content, phone
numbers or emails. Line numbers are at that commit.
Format follows [fo.md](fo.md) and [grok.md](grok.md). **LIVE** marks a step that needs a macOS
permission, a user action or the real Messages database, so it cannot be checked offline.

## 0. Scope

iMessage backs three built-in agents, `instinct`, `fo` and `boardy` (`NAMES`,
`agent-hub/inbox_server.py:38-42`; window `providers.imessage.agents`, `src/mossline/model.ts:178-182`).
Two transports exist today, chosen at Agent Hub start:

| Platform | Flag | Transport |
|---|---|---|
| macOS | `--mac-messages` (packaged: `desktop/src/main.rs:369-370`; dev: `scripts/mossline-desktop.mjs:140`) | `MacMessages` (`agent-hub/messages_mac.py`): reads `~/Library/Messages/chat.db`, sends with `osascript` |
| Linux, Windows | none | Beeper Desktop's local API on `http://127.0.0.1:23373` (`inbox_server.py:28,52-79,157-327`) |

Python that this stage owns: all of `agent-hub/messages_mac.py` (503 lines); in `inbox_server.py`
`beeper()`, `contact_id()`, `NAMES`, `FULL_DISK_ACCESS`, `Inbox.connect_url/finish_connection/
disconnect/search_imessage/connections/conversation/get_beeper_chat/send`, `fo_contact`, `chats`,
`token`, `client_id`, `flow`, the status cache, the `imessage` hub registration (`:146-150`), and
routes `/oauth/callback`, `/connect/beeper`, `/api/disconnect/beeper`, `/api/system/full-disk-access`,
`/api/messages/<agent>[/attachments/<n>[/open]]`, `/api/target/<agent>`, and the iMessage half of
`/api/status`. `local_files.py` is only imported for `OPENABLE` (`messages_mac.py:15`), so it dies too.

Already in the core: `core::watch_messages()` (`desktop/src/core.rs:96-108`, started on macOS only,
`desktop/src/main.rs:1221-1222`) stats `chat.db` and `chat.db-wal` every 1 s and publishes topic
`imessage` on `/api/core/events`; the window then re-reads all three chats
(`src/mossline/useInbox.ts:866-877`). It is a stat watcher, never opens the DB, needs no permission.

Not in scope: the Wajo Fo (`fo-<s>`, done, `desktop/src/fo`), Instinct over Slack (stage 2).
Seam with Fo: `statuses.fo` is the iMessage check, except the Fo core overwrites it with "Sign in to
Fo" when the route is `account` and nobody is signed in (`desktop/src/fo/routes.rs:195-232`). The
iMessage merge must run **before** the Fo merge in `core.rs:239-251`.

## 0.1 Shape of today's path

window `fetch /api/*` -> core (`core.rs:162-262`; nothing claims these paths, so `forward()` sends
them to Agent Hub, Host header kept) -> `Handler.route` (`inbox_server.py:412-613`) -> `MacMessages`
(SQLite in-process, read-only) or Beeper.

Gate (identical to Dot/Grok/Fo; reuse `DotCore::admit`, `desktop/src/dot/routes.rs:441-482`):
Host must be a known host, else 403 "Open the inbox using its loopback URL." (`:414-416`); cookie
`inbox_session` must match, else 400 (unparseable cookie) / 403 "Open Clovy to start a local session."
(`:461-467`); every POST needs an allowed `Origin`, else 403 "Send requests must come from Clovy."
(`:468-469`). `/oauth/callback` is answered **before** the session gate (`:457-460`).
JSON body (`read_body`, `:649-662`): `Content-Type: application/json`, `0 < Content-Length <= 70000`,
else 400 "Send a small JSON object."; bad JSON 400 "The JSON request is invalid."; non-object 400
"Send a JSON object.". Every iMessage POST reads a body, so the window always sends `{}` at least.
Error mapping (`:604-613`): `InboxError` -> its status (default 409); `MessagesError` -> **409**
always; Beeper `HTTPError` -> 502 "Beeper returned HTTP <code>. Check the connection before trying
again."; `URLError/TimeoutError/OSError/KeyError/ValueError` -> 502 "The connector could not complete
this request. Check the conversation before retrying a send."; no route 404 "This inbox route does
not exist.". All errors are `{error: text}`; the window shows `data.error` (`useInbox.ts:168-190`).
Response headers on every JSON/bytes reply (`respond`, `:359-374`): `Cache-Control: no-store`,
`Referrer-Policy: no-referrer`, `X-Content-Type-Options: nosniff`, CSP `default-src 'self'; object-src
'none'; frame-ancestors 'none'; base-uri 'none'`. Dot's `routes.rs` already writes these.

## 1. Routes the window calls

### 1.1 `GET /api/status[?refresh=1]` (shared; iMessage part)

Consumer `useInbox.ts:465-505` (`setConnections`, `setBeeper`), polled every 5 s (`:597`), on focus
(`:592-596`), and forced with `?refresh=1` by "Check again" (`MessagesLink.tsx:60`), by focus while
`needsAccess` (`MessagesLink.tsx:28-32`) and after linking (`MessagesLink.tsx:81`).
Readers of the iMessage entries: `Settings.tsx:216-251` (detail text, `MessagesLink`),
`MessagesLink.tsx:24,34,36,69` (`ready`, `needsAccess`, `canLink`, `detail`),
`onboarding/AgentsStep.tsx:73`, `onboarding/connected.ts:43-56`, `useInbox.ts:523-547` (only `ready`
agents sync; iMessage agents are "foreground", so each 5 s status poll re-reads all three, `:536`).

Agent Hub reply: `{statuses: {...}, beeper: "connected"|"unauthorized"|"unavailable"}`
(`inbox_server.py:289-292`); the core then adds Dot, Grok and Fo. Cache (`:230-238`): whole result
kept 12 s (4 s while any label is "Checking"/"Starting", which iMessage never sets); `?refresh=1`
bypasses; `/api/target` clears it (`:594`). The status lock serialises checks.

macOS statuses, one per agent in `NAMES`, from `MacMessages.check` (`messages_mac.py:239-250`,
`inbox_server.py:278-288`):
- ok: `{label:"Connected", detail:"Syncing from Apple Messages on this Mac.", ready:true}`
- error: `{label:"Needs setup", detail:<error text>, ready:false, canLink:<bool>, needsAccess?:true}`
  (`needsAccess` key only when true; `canLink` always present, may be false).
- A database-level error gives all three the same error (`:281-282`), `canLink:false`.
- `beeper` is `"unauthorized"` on a Mac unless someone authorised Beeper this run (no window path, 1.8).

Error texts (all `MessagesError`, `messages_mac.py`), in check order:

| When | Text | canLink | needsAccess |
|---|---|---|---|
| `chat.db` missing, macOS (`:188-193`) | "Messages history was not found on this Mac. Open Messages once and check again." | false | - |
| `chat.db` missing, not macOS (`:189-190`, unreachable: no `--mac-messages`) | "Apple Messages is only available on macOS." | false | - |
| open/query error containing `open database` or `authorization denied` (`:198-203`) | "Allow Full Disk Access for the app that launched Clovy in System Settings, then check again." | false | true |
| any other SQLite error (`:204`) | "Messages history is temporarily unavailable. Check again shortly." | false | - |
| `imessage.json` unreadable or not JSON (`:211-212`) | "Clovy could not read its linked Messages chats." | false | - |
| agent not linked (`:232-233`) | "Link the existing iMessage chat in Connections." | true | - |
| linked contact now matches 0 or >1 direct chats (`:222-227`) | "Open the existing direct chat in Messages and enter its exact phone number or email." | true | - |
| the one match has a different chat guid (`:235-236`) | "The Messages chat changed. Link it again in Connections." | true | - |

Window copy around these (not served, for the live check): "Clovy needs Full Disk Access to read your
Messages chats with <name>." plus the detail, buttons "Open System Settings" / "Check again"
(`MessagesLink.tsx:36-66`); the link form "Phone number or email", "Link chat"/"Linking…"
(`:70-105`). Settings hides the detail line while `needsAccess` (`Settings.tsx:244`).

Non-macOS statuses (Beeper, `inbox_server.py:240-277`), detail texts verbatim:
- no token: all three `{label:"Connect Beeper", detail:"Open Connections to authorize Beeper Desktop.", ready:false}`, `beeper:"unauthorized"`.
- token, `/v1/accounts` ok, `beeper:"connected"`: per agent `Connected` (detail `""`, ready) when
  `search_imessage` finds one chat; else, when an iMessage account exists, `Chat unresolved` with
  "Open Connections and enter the contact from Fo’s iMessage chat." (fo; curly apostrophe U+2019) or
  "Confirm that your existing Instinct chat appears in Beeper." / "...Boardy chat..." (`agent.title()`);
  else `Connect iMessage` / "Add your iMessage account in Beeper Desktop.".
- any Beeper error: all three `Beeper unavailable` / "Check that Beeper Desktop is running and
  reauthorize in Connections.", `beeper:"unavailable"`.

### 1.2 `GET /api/messages/<agent>` (agent in `NAMES`)

Consumer `useInbox.ts:437-441` (read), refreshed by `refreshThread` on each `imessage` event
(`:875-877`). Regex `/api/messages/([A-Za-z0-9_-]+)`, then `in NAMES` (`inbox_server.py:573-576`);
query string ignored (`?limit=5` in `core.rs:460` is only a pass-through test). Reply `Message[]`,
oldest first. macOS: `MacMessages.history` (2.2). Beeper: 2.8. Any error -> `{error}` 409 and the
window keeps the old messages with `error` shown (`useInbox.ts:447-454`).

Row shape (`messages_mac.py:309-316`; window type `model.ts:201-241`), keys present only when set:
`{id:<message guid>, text, self:bool, timestamp:<ISO>|null, attachment?:true,
attachments?:[{id:"<attachment ROWID>", name, mime, size?}], link?:{url, title?, summary?, site?,
image?:"<ROWID>", icon?:"<ROWID>"}, replyTo?:{id, self, text}, reactions?:[{emoji, self}]}`.

### 1.3 `POST /api/messages/<agent>` `{text}`

Consumer `useInbox.ts:1101-1104` (via `send`, `:1043-1107`). Multipart -> 415 "This connection does
not support sending attachments." (`inbox_server.py:577-578`); the window never tries, since iMessage
statuses carry no `attachmentLimit` (`useInbox.ts:1046`). JSON `{text}`: must be a string with
stripped length 1..10000, else 400 "Enter a message between 1 and 10,000 characters."
(`inbox_server.py:318-320`); the stripped text is sent. Reply `{queued:false}` (no `sentMessageId`;
the window matches its outbox against the next history). macOS errors (409): text contains NUL
"Messages cannot send text containing NUL bytes." (`messages_mac.py:487-488`), any `selected` error
(table above), then the send errors in 2.4. Note a `HEAD` request falls into this branch and gets the
body error; the core should answer HEAD with 404.

### 1.4 `GET /api/messages/<agent>/attachments/<n>`

Consumers: `<img src>` in `MessageMedia.tsx:14-16,81,147,191,202` (photos, lightbox, link picture,
link icon). Regex `/api/messages/([a-z]+)/attachments/([0-9]{1,12})(/open)?`, only with
`mac_messages` and agent in `NAMES` (`inbox_server.py:564-572`); otherwise falls through to 404.
Reply 200 with the picture bytes, `Content-Type` exactly `image/png|image/jpeg|image/gif|image/webp`
(no charset), plus the headers in 0.1. Rules in 2.5. Errors 409 JSON; an `<img>` that fails shows the
file card instead (`MessageMedia.tsx:69-70`).

### 1.5 `POST /api/messages/<agent>/attachments/<n>/open` `{}`

Consumer `MessageMedia.tsx:235`. Reads the JSON body, then opens the file on the Mac (2.5). Reply
`{opened:bool}` (`true` = opened in its app, `false` = revealed in Finder). Errors 409; the window
shows the text or "<name> did not open." (`:236-240`). GET on `/open` or POST without it -> 404.

### 1.6 `POST /api/target/<agent>` `{contact}`

Consumer `MessagesLink.tsx:79` (Settings and onboarding). Regex `/api/target/([a-z]+)`; served when
agent in `NAMES` and (macOS transport, or agent is `fo`) (`inbox_server.py:582-596`), else 404.
- `contact` non-string -> `""`. Normalise with `contact_id` (`:82-83`): if no `@`, remove every
  `(`, `)`, `.`, whitespace and `-`, then casefold; with `@`, strip then casefold.
- Must fullmatch `\+[1-9][0-9]{6,14}|[^\s@]+@[^\s@]+\.[^\s@]+`, else 400 "Enter the iMessage phone
  number with a country code or the email address.".
- macOS: `MacMessages.link` (2.6); Beeper: `fo_contact = normalized` (memory only). Clears the status
  cache. Reply `{saved:true}`. Errors 409 (link table), shown under the form (`MessagesLink.tsx:82-84`).

### 1.7 `POST /api/system/full-disk-access` `{}`

Consumer `MessagesLink.tsx:50`. Reads the body; not macOS -> 400 "Full Disk Access settings are only
available on macOS."; else runs `open x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles`
(`inbox_server.py:44,120-121,507-513`; `check=False`, 10 s timeout, failure ignored) and replies
`{ok:true}`. Window fallback text "Could not open System Settings." (`MessagesLink.tsx:53`).
The core already opens URLs for Slack (`desktop/src/slack.rs:179`); reuse that or `Run`.

### 1.8 Beeper-only routes (no window consumer)

`GET /connect/beeper` (302 to Beeper's authorize page), `GET /oauth/callback` (text/plain
"Beeper connected. Return to the Mossline tab."), `POST /api/disconnect/beeper` -> `{disconnected:true}`.
The only link to `/connect/beeper` and `/api/disconnect/beeper` is the legacy standalone page
`agent-hub/inbox.js:505-514,604-606`, which the packaged app never shows (it always passes
`--static-dir`, `main.rs:347-348`, so `/` serves the React window). The token lives in memory only.
So on Linux/Windows nobody can authorise Beeper from Clovy today, and every user there sees the
"Connect Beeper" statuses. Full protocol in 2.8 in case D2 goes the other way.

### 1.9 Events

- Core `imessage` topic (1 s stat of `chat.db`, `chat.db-wal`): keep as is; it is the only
  change signal for Mac sends and replies (Python publishes nothing for a Mac send).
- Agent Hub `/api/events` topic `messages {agent}` only after a Beeper send (`inbox_server.py:326`),
  read at `useInbox.ts:838-844`. Gone with Beeper.
- `/api/bridges` lists `imessage` (`inbox_server.py:146-150`); no window consumer. Drop it.

## 2. How it works underneath

### 2.1 Opening `chat.db` (`messages_mac.py:186-204`)

Path `~/Library/Messages/chat.db`. `exists()` first (1.1 table, row 1), then
`sqlite3.connect("file:<resolved path>?mode=ro", uri=True, timeout=1)`: read-only, **not**
`immutable` (new rows sit in the WAL, so an immutable open would miss them; do not copy Dot's
`?immutable=1`, `desktop/src/dot/accounts.rs:859-866`). One connection per call; no writes, no
`-shm` creation beyond what SQLite does for a read-only WAL reader.

Full Disk Access detection is only that error text: Python treats any SQLite error mentioning
`open database` or `authorization denied` as `needsAccess`. There is no TCC API call and no prompt:
macOS never asks for Full Disk Access, the user flips it in System Settings (comment at
`MessagesLink.tsx:26-27`). Edge: if `stat` of `chat.db` itself is refused, Python's `exists()` raises
`PermissionError`, which escapes `check()` and turns the whole `/api/status` into 502. Rust should map
`EPERM`/`EACCES` on stat or open to the Full Disk Access row instead (behaviour change only in a case
that today breaks every status). **LIVE**: with Full Disk Access off for Clovy, confirm the core's
status says "Needs setup" + `needsAccess` and that "Open System Settings" lands on the Full Disk Access
pane; then on, confirm "Connected" with no new prompt.

Who holds the grant: TCC charges the responsible app. Packaged, that is Clovy.app (Python runs from
`Clovy.app/Contents/Resources/runtime`, `main.rs:322-370`), signed with a stable self-signed identity
and hardened runtime (`scripts/package-desktop.mjs:41,118-123`). Reading from the core process (or a
`/usr/bin/sqlite3` child) keeps the same responsible app, so upgrading users should keep access with
no new step. In dev the responsible app is the terminal that ran `pnpm tauri:dev` (hence "the app that
launched Clovy"). **LIVE**: confirm after the switch that an already-granted packaged install stays
"Connected".

### 2.2 Reading a chat (`history`, `messages_mac.py:221-317`)

Direct chats (`DIRECT_CHATS`, `:19-26`):
```sql
SELECT DISTINCT c.ROWID, c.guid, h.id FROM chat c
JOIN chat_handle_join ch ON ch.chat_id = c.ROWID JOIN handle h ON h.ROWID = ch.handle_id
WHERE c.style = 45 AND c.service_name = 'iMessage'
  AND (SELECT count(*) FROM chat_handle_join WHERE chat_id = c.ROWID) = 1
  AND lower(h.id) = ?   -- the linked contact
```
`resolve` needs exactly one row (`:221-228`); `selected` also needs its `guid` to equal the linked
guid (`:230-237`). Every read, send, attachment and status re-resolves; nothing is cached. Note
SQLite `lower()` is ASCII-only while `contact_id` casefolds Unicode: port as Rust `to_lowercase` on
the input and keep `lower(h.id)` in SQL.

Optional columns come from `PRAGMA table_info(message)` each call: `balloon_bundle_id`,
`payload_data`, `thread_originator_guid` (`:272-275`), and for reactions `associated_message_guid`
(required) and `associated_message_emoji` (`:470-473`); missing -> `NULL`/skip. Attachments need
tables `attachment` and `message_attachment_join` (`:351-353`) and optional columns
`hide_attachment`, `is_sticker` (`:354-356`). The test fixtures rely on these fallbacks.

Messages (`:276-287`): from `chat_message_join j JOIN message m`, `j.chat_id = <chat ROWID>`,
`m.service = 'iMessage'`, `coalesce(associated_message_type,0) = 0`, `coalesce(item_type,0) = 0`,
`ORDER BY m.date DESC, m.ROWID DESC LIMIT 100`, then reversed to oldest first. Columns: guid, text,
attributedBody, date, is_from_me, cache_has_attachments, ROWID, balloon, payload, thread originator.
No paging: the window only ever sees the newest 100.

Per row (`:292-316`):
- `text` = `text` column if non-empty, else `attributed_text(attributedBody)`; remove every U+FFFC;
  Python `strip()` (Unicode whitespace).
- `link` = `rich_link(payload)` when balloon is `com.apple.messages.URLBalloonProvider` and payload
  non-empty; its `image`/`icon` indexes are replaced by the preview ids (below) when in range, keys
  with `None` dropped.
- Row kept only if `text` or `cache_has_attachments` or `link`.
- `timestamp` (`:303-308`): `date` falsy (NULL or 0) -> `null`. `abs(date) >= 1_000_000_000` means
  nanoseconds: microseconds = `date // 1000` (floor division, also for negatives); else seconds.
  Add to 2001-01-01T00:00:00Z. Format is Python `isoformat()`: `YYYY-MM-DDTHH:MM:SS+00:00`, or
  `YYYY-MM-DDTHH:MM:SS.ffffff+00:00` when microseconds are non-zero. Test pins
  `2001-01-01T00:00:03+00:00` for 3,000,000,000.
- `attachment:true` when `cache_has_attachments` and no `link`; `attachments` when the message shows
  files (independent of `link`); `replyTo` when its thread originator is in `originals`; `reactions`
  when its guid has any.

`attributed_text` (`:153-178`, port exactly): return `""` unless the first 20 bytes contain
`streamtyped`; find the first `NSString`; find `+` in `[marker+8, marker+40)`; the byte after it is a
length: `0x81` -> next 2 bytes little-endian, `0x82` -> 4, `0x83` -> 8; any other byte `>= 0x80` ->
`""`; then take that many bytes, strict UTF-8, any failure or overrun -> `""`.

Attachments (`attachments`, `:348-378`): rows `message_id, a.ROWID, filename, mime_type,
transfer_name, total_bytes, uti` for the given message ROWIDs, hidden and sticker rows excluded,
`ORDER BY ma.message_id, a.ROWID`. Skip null `filename`. Label = `transfer_name` or the file name of
`filename`. A label ending `.pluginPayloadAttachment` or a `uti` starting `dyn.` is a link preview
picture (its ROWID string goes to the message's preview list, in order); otherwise a shown file
`{id, name: label[:255 chars], mime: mime or "", size if int > 0}`.

Link previews (`rich_link`, `:63-109`): payload is an NSKeyedArchiver plist (binary in practice;
plistlib also accepts XML). Root dict with `$objects` list; `get()` follows UIDs into `$objects` at
most 8 hops (out of range -> none). `root = $top.root`; none if not a dict or
`richLinkIsPlaceholder` is true; `meta = root.richLinkMetadata` must be a dict. `url` =
`URL.NS.relative` or `originalURL.NS.relative`, must start `https://` or `http://`. `title`,
`summary`, `siteName` (-> `site`): stripped strings, first 300 chars, none if empty. `image`, `icon`:
dict with int (not bool) `richLinkImageAttachmentSubstituteIndex`. Any parse error -> none.

Reactions (`reactions`, `fold_reactions`, `:112-140,469-484`): rows with
`associated_message_type BETWEEN 2000 AND 3006` and `m.date >= <date of the oldest of the 100>`
(no reactions when that date is NULL), `ORDER BY m.date, m.ROWID`. Fold in order: key = (target guid
with a leading `p:<digits>/` or `bp:` removed, from-me); face = `❤️ 👍 👎 😂 ‼️ ❓` for type % 1000 in
0..5, the emoji column for % 1000 == 6, else none. Type < 3000: face -> set, no face -> remove.
Type >= 3000: remove if current equals face or face is none. Output per guid `[{emoji, self}]`,
others' before own (stable sort on `self`). 2007 (stickers) never matches a face and is skipped.

Inline replies (`originals`, `:319-346`): the distinct thread-originator guids of the 100 rows,
looked up **in the same chat only**: text as above; a link's title replaces the text; empty text with
files -> `"Photo"` if the first file's mime starts `image/`, else its name; result
`{id, self, text: text[:280 chars] or "Attachment"}`.

### 2.3 What the core should read with (see D1)

Python uses in-process SQLite. The desktop crate has no SQLite crate (`desktop/Cargo.toml`); Dot
reads `bridge.db` through `/usr/bin/sqlite3 -readonly -json` via the `Run` trait
(`dot/accounts.rs:317-340,842-874`). BLOBs (`attributedBody`, `payload_data`) must be selected as
`hex(...)` for JSON output. The window re-reads all three chats every 5 s and on every `imessage`
event, which fires on any Messages write, so a per-agent cache keyed by the watcher's
(mtime, size) stamps of `chat.db`/`chat.db-wal` plus `imessage.json`'s stamp keeps reads to real
changes without changing what the window sees.

### 2.4 Sending (`send`, `messages_mac.py:486-503`)

Re-resolves the chat (guid), then runs `/usr/bin/osascript - <text> <chat guid>` with this script on
stdin (`:27-37`), 30 s timeout:
```applescript
on run arguments
    if not (application id "com.apple.MobileSMS" is running) then
        do shell script "/usr/bin/open -g -j -b com.apple.MobileSMS"
        repeat 20 times
            if application id "com.apple.MobileSMS" is running then exit repeat
            delay 0.1
        end repeat
        delay 0.3
    end if
    tell application id "com.apple.MobileSMS" to send (item 1 of arguments) to chat id (item 2 of arguments)
end run
```
Text and guid are arguments, never spliced into the script. Errors (409): timeout "Messages did not
confirm the send. Check the chat before retrying."; cannot run "Messages could not be reached on this
Mac."; non-zero exit with `-1743` in stderr "Allow the launcher to control Messages in System Settings
→ Privacy & Security → Automation." (arrows U+2192, keep verbatim); other non-zero "Messages did not
confirm the send. Check your Apple account and chat before retrying.". No attachment sending.
Keep `osascript` as a child: an in-process Apple Event would need `NSAppleEventsUsageDescription` and
the `com.apple.security.automation.apple-events` entitlement, which `desktop/Info.plist` and
`desktop/entitlements.plist` do not have. **LIVE**: the Automation grant is per responsible app; the
first send after the switch must go through with no new "control Messages" prompt (or, if one
appears, the user approves it once). Check with one short test message to Fo, Instinct or Boardy
(AI agents), never to a person.

### 2.5 Attachments (`messages_mac.py:380-467`)

`attachment_path`: id must fullmatch `[0-9]{1,12}`, else "That attachment is not in this chat.";
row must join to this agent's chat (`a.ROWID = ? AND j.chat_id = ?`) with a filename, else the same
text; path = `expanduser` then `realpath` of `filename`, must be inside realpath of
`~/Library/Messages/Attachments` and be a regular file, else "Messages no longer has that attachment
on this Mac.".

`attachment_image`: sniff the first 16 bytes (PNG `89 50 4E 47 0D 0A 1A 0A`, JPEG `FF D8 FF`,
`GIF87a`/`GIF89a`, `RIFF....WEBP`); a web image of at most 4 MiB is returned as is. Otherwise convert
with `/usr/bin/sips -s format jpeg -Z 1600 <src> --out <tmp>` (20 s) into
`<support>/attachment-cache/<id>-<int mtime>-<size>.jpg` (dir 0700, file 0600, temp `.<id>-*.jpg`
then rename), reuse an existing file, prune to the newest 128 non-dot files after a conversion.
Errors: read failure "Messages no longer has that attachment on this Mac."; conversion failure "That
attachment is not a picture Clovy can show."; result over 10 MiB "That attachment is too large for
Clovy to preview.". **LIVE**: a HEIC photo previews (needs `sips`).

`open_attachment`: openable when the suffix (Python `Path.suffix`, lowercased) is in `OPENABLE`
(the same 22 extensions as `desktop/src/dot/service.rs:1648-1651`; reuse it and `suffix()`); run
`/usr/bin/open <path>` or `/usr/bin/open -R <path>` (10 s); failure "macOS could not open that
attachment.". Reply `{opened}`.

### 2.6 Linking (`link`, `messages_mac.py:252-267`)

Resolve the normalised contact to one direct chat (errors as 2.2); if another agent already holds
that guid, "This iMessage chat is already linked to the other agent."; write the file (3.1). No
Contacts-framework lookup exists anywhere: "contact lookup" is only this match against `handle.id`
(macOS) or the Beeper search (2.8).

### 2.7 Linux and Windows

No `chat.db`, no osascript. Today the agents show Beeper statuses; with no token (always, see 1.8):
GET/POST `/api/messages/<agent>` -> 409 "Open Connections to authorize Beeper Desktop." (from
`get_beeper_chat`, `inbox_server.py:309-316`, after the text check on POST); attachments 404;
`/api/target/fo` saves to memory, `/api/target/instinct|boardy` 404; Full Disk Access route 400.
`MessagesLink` renders nothing there (no `canLink`, no `needsAccess`).

### 2.8 Beeper protocol (only if D2 keeps it)

`beeper()` (`:52-79`): `http://127.0.0.1:23373`, `Accept: application/json`, Bearer token, JSON or
form bodies, 12 s, 16 MiB cap ("Beeper returned an unexpectedly large response." 502), no redirects.
OAuth (`:157-191`): `POST /oauth/register` `{client_name:"Mossline", redirect_uris:[<origin>/oauth/callback],
grant_types:["authorization_code"], response_types:["code"], token_endpoint_auth_method:"none"}` ->
`client_id`; PKCE S256 (verifier 48 random bytes urlsafe, state 24), flow valid 300 s; redirect to
`/oauth/authorize?response_type=code&client_id&redirect_uri&scope=read write&state&code_challenge&code_challenge_method=S256`.
Callback: bad or expired state 400 "Start a new Beeper authorization from Connections.", no `code` 403
"Beeper authorization was declined.", else form `POST /oauth/token` -> `access_token`. Disconnect
(`:193-206`): form `POST /oauth/revoke {token, token_type_hint:"access_token", client_id}`, errors ignored.
Accounts: `GET /v1/accounts`; iMessage accounts are `status == "connected"` with `imessage` in the
casefolded `"<network> <bridge.type>"`. Chat search (`:208-228`): `GET /v1/chats/search?query=<fo
contact or agent id>&type=single&limit=40&accountIDs=<each>`; keep items in those accounts, `type ==
"single"`, not `isReadOnly`; with a Fo contact, match `contact_id` of title, last `;` part of
`localChatID`, or others' `phoneNumber`/`email`/`username`; else the title or others' `fullName`
casefolded in `NAMES[agent]`; exactly one match or none. History `GET /v1/chats/<id>/messages` items
with `text`, not `isDeleted`/`isHidden`, mapped `{text, id, self: isSender, timestamp}`, sorted by
timestamp string. Send `POST` same path `{text}`, then event `messages {agent}`.

## 3. State on disk

### 3.1 `<support>/imessage.json` (macOS `~/Library/Application Support/Mossline/imessage.json`, `messages_mac.py:184`)

`{"<agent>": {"contact": "<normalised handle>", "guid": "<chat guid>"}, ...}`, agents among
`instinct`, `fo`, `boardy`. Read rules (`:206-219`): missing -> `{}`; unreadable or bad JSON ->
"Clovy could not read its linked Messages chats."; non-object -> `{}`; entries kept only when the key
is a string and the value an object with string `contact` and `guid`. Write: dir 0700, temp file in
the same dir (0600) then atomic rename; Python's `json.dump` defaults (`", "`/`": "` separators,
non-ASCII escaped). Rust may write compact UTF-8; Python never reads it again. The support dir is the
same one `main.rs:73-81` computes; keep the June-era `Mossline` name (ADR-0055). Upgrading users have
this file with up to three links; nothing migrates, the core reads it in place. Contains handles:
never log it.

### 3.2 `<support>/attachment-cache/`

Converted JPEG previews (naming in 2.5). Pure cache, safe to keep reading or to rebuild.

### 3.3 Memory only

Status cache (12 s), Beeper token, client id, OAuth flow, `fo_contact`, Beeper chat ids. Nothing to
migrate.

## 4. Existing tests (what each pins)

`agent-hub/test_inbox_server.py`:
- `InboxTests` (Beeper, `:22-79`): `test_routes_unique_chat_and_filters_history` (unique-name match
  across accounts, non-iMessage account ignored, deleted rows dropped, sort, stripped send path and
  body, unresolved Fo send refused); `test_fo_phone_matches_only_the_exact_existing_chat` (contact
  match by normalised phone); `test_duplicates_are_never_routed`;
  `test_invalid_oauth_state_never_exchanges_a_code`.
- `test_preview_assets_serve_without_provider_access` (`:81-103`, legacy static page, not iMessage).
- `test_behind_clovys_core_it_also_answers_its_own_private_address` (Host gate, stays).
- `test_every_fo_account_route_is_left_to_clovys_core_and_the_imessage_fo_stays` (`:159-185`): its
  last half asserts Agent Hub still serves `GET /api/messages/fo`; flip to 404 after the port.
- `test_second_loopback_frontend_gets_a_session_and_requires_exact_write_origin` (`:225-251`): uses
  `POST /api/messages/fo` to pin the Origin check; must move to another POST route that stays.
- `MacMessagesTests` (`:254-482`, temp `chat.db` built with the minimal schema):
  `test_linked_chat_survives_restart_and_syncs_new_rows` (link persists, attributedBody text,
  timestamp format, `attachment:true`, unlinked agent and already-linked guid refused);
  `test_tapbacks_attach_to_their_message_and_removals_take_them_off` (custom emoji, last wins, removal,
  sticker skipped, own vs others order); `test_link_previews_and_attachments_come_with_their_message`
  (pdf card with size, preview picture becomes `link.image`, no `attachment` flag on a link, PNG served
  as is, path outside `Attachments` refused, non-numeric/foreign ids refused, `open` argv,
  bad plist); `test_inline_replies_carry_the_message_they_answer_from_the_same_chat_only`;
  `test_messages_without_disk_access_say_needs_access`; `test_unreadable_messages_database_says_needs_access`
  (`authorization denied` -> needsAccess); `test_unlinked_messages_chat_does_not_say_needs_access`
  (`canLink` true, no `needsAccess`); `test_full_disk_access_route_needs_session_and_origin` (Origin
  403 before opening, exact settings URL); `test_boardy_links_and_routes_to_its_own_direct_imessage_chat`
  (format-tolerant contact, per-agent chats, osascript argv tail `[text, guid]`, launch-before-send
  order in the script); `test_ambiguous_chat_blocks_delivery` (two direct chats for one handle: no
  osascript run); `test_attributed_text_accepts_long_utf8_and_invalid_data` (0x81/0x82 lengths,
  truncated input).

`agent-hub/test_bridge_core.py:263-274` `test_regression_streamtyped_large_lengths` (260 bytes via
0x81, 70,000 via 0x82); `:276-287` local_files double-extension test (dies with `local_files.py`; the
Rust `open_private_file` has its own).
`desktop/src/core.rs` tests: `it_publishes_when_a_watched_file_changes` (watcher), the
pass-through test using `/api/messages/fo?limit=5` (`:457-469`; repoint at a path that still forwards
once the core claims `/api/messages/fo`).
Frontend (unchanged by the port, must stay green): `src/test/messages-link.test.tsx`,
`inbox-core-events.test.ts`, `onboarding-*.test.ts(x)`, `inbox-status-state.test.ts`.

Port to Rust: every `MacMessagesTests` case and the streamtyped regression, against the same fixture
schema; the Origin and session checks for the new routes; the Linux constant statuses.

## 5. What is left in Agent Hub after this stage

Routes (all in `inbox_server.py`): `GET|HEAD /api/session` (issues `inbox_session`; the core's
`DotCore::hub_session` reads the token from it, `dot/routes.rs:407-438`; the window requires
`service == "agent-hub"`, `useInbox.ts:265-269`); static `dist/` serving with COOP/COEP/CORP and the
index CSP (`:424-448`); legacy `STATIC` page (`:29-37,449-456`: `index.html`, `inbox.js`, `inbox.css`,
`orb.js`, `grok_voice.js`, `grok_voice_worklet.js`, `vendor/thinking-orbs/engine.js`);
`/api/slack/*` (status, connect, threads, updates, threads/<ts>, threads/<ts>/composer, send:
stage 2); `POST /api/system/microphone-access`; `GET /api/report-bug/details`, `POST /api/report-bug`;
`POST /api/transcribe` (503 stub the core reads, `:329-348`); `GET /api/health`, `GET /api/bridges`
(no window consumer); `GET /api/events` (SSE; window subscribes `useInbox.ts:824`; only Slack still
publishes); `GET /api/status` base (`{statuses:{}, beeper}` after this stage).
Modules: `inbox_server.py`, `bridge_core.py` (HttpPool, EventBus, BridgeHub, `write_private_json`,
`SUPPORT`), `slack_direct.py`, `bug_report.py`, legacy UI files above, `test_orb.cjs` (a Node test in
`pnpm test:agent-hub`, `package.json:16`), `INBOX_PLAN.md`, `README.md`.
Shell side: `main.rs` `start_packaged_hub`, `wait_for_hub`, `hub_log_file`, `enriched_path`,
`stop_packaged_hub`, `HUB_CHILD`; packaging bundles CPython 3.13
(`scripts/package-desktop.mjs:46-70,259-280`, `scripts/package-linux-docker.mjs:66,112-123`); dev
launcher `scripts/mossline-desktop.mjs:15-16,139-140`.

Still needing Python after Slack and iMessage (the stage 6 list): session cookie, static serving,
`/api/events`, the `/api/status` base, bug reports (`bug_report.py` scrubs and tails
`agent-hub.log`, which is Python's own stdout; the core needs its own log for that), microphone
settings opener, the transcribe stub (the core can return `NO_TRANSCRIBER` itself,
`dot/routes.rs:69,630-700`), health/bridges (delete), and the legacy preview page (delete).

Found while reading, for stage 6: `inbox_server.py:438` uses `port`, which no longer exists since
`86ee31b2` removed `port = urlsplit(self.inbox.origin).port` from `route()`. With `--static-dir`
(every packaged build) a request for `/` or `index.html` should raise `NameError`, which no `except`
catches, so the connection drops and the core answers 502. No test covers static serving. Check this
first (one unit test: GET `/` with a temp `static_dir`); if confirmed it is a packaged-window bug in
0.2.6, independent of this stage.
Also dead in the window: `Settings.tsx:256` compares `connections.dot?.label` with "Connect Beeper";
no service sends a `dot` status with that label any more.

## 6. Open decisions (recommendation in bold)

- D1 How the core reads SQLite. Options: `/usr/bin/sqlite3 -readonly -json` through `Run` (no new
  crate, Dot's pattern, BLOBs as `hex()`, one process per statement batch; macOS only, so fine), or
  `rusqlite` over `libsqlite3-sys` 0.30.1 (already vetted in `src-tauri/Cargo.lock`, but `rusqlite`
  itself is not; the goal says "a SQLite store is added only if a vetted crate allows it").
  **`/usr/bin/sqlite3` with a `file:<path>?mode=ro` URI (not immutable), all of one history's
  statements in one invocation separated by `.print` markers, and the stamp cache from 2.3; tests use a
  fake `Run` plus a macOS-only fixture test against real `sqlite3`.** Revisit only if measured cost
  matters.
- D2 Beeper on Linux/Windows. Nobody can authorise it from the window and the token is memory-only
  (1.8). **Drop the Beeper client and its three routes; the core answers non-macOS with today's exact
  "Connect Beeper" statuses, `beeper:"unauthorized"`, and the same 409/404/400 replies (2.7), so
  nothing the user sees changes.** Ask the user before also changing that copy.
- D3 NSKeyedArchiver parsing. **Add `plist =1.9.0`, the version `src-tauri/Cargo.lock:3817-3820`
  already vets; port `rich_link` over its `Value`/`Uid`.** Fallback: a small hand-written `bplist00`
  reader. `plutil -convert json` cannot express UIDs.
- D4 Status ownership and cache. **The core owns `statuses.instinct|fo|boardy` on every platform,
  computed after Dot/Grok and before Fo's merge, cached 12 s per process with `?refresh=1` bypass and
  invalidation on link; Agent Hub runs without `--mac-messages` and its `NAMES` statuses are
  overwritten.** Map stat/open `EPERM`/`EACCES` to the Full Disk Access row (2.1).
- D5 Bug report count. Agent Hub's `report_connections` would see the overwritten statuses.
  **Add core-only header `X-Clovy-Messages-Ready: <comma list of ready agents among instinct,fo,boardy>`
  on `/api/report-bug[/details]`, stripped from incoming requests like the Dot/Grok/Fo ones
  (`core.rs:189-216`), and have `report_connections` use it for those three keys.**
- D6 Switch. **Ship behind `CLOVY_IMESSAGE_CORE`; with it on, the shell omits `--mac-messages`
  (`main.rs:369-370`, `scripts/mossline-desktop.mjs:140`). Delete Python and the switch after the
  live check, as for Fo.**
- D7 Sending. **Keep `osascript` with the exact script and argv (2.4) and the 30 s timeout; no
  in-process Apple Events.**
- D8 Small quirks. **Keep: 100-message window with no paging, `canLink:false` on a corrupt
  `imessage.json`, `Mossline` paths, the `{queued:false}` reply. Change: HEAD on `/api/messages/*`
  -> 404; a `date` too large for a timestamp -> `null` instead of a dropped connection.**

## 7. Slices (offline with fake `Run` and fixture rows)

Module `desktop/src/imessage/` (`mod.rs`, `decode.rs`, `db.rs`, `links.rs`, `service.rs`,
`routes.rs`), modelled on `desktop/src/fo/`.

**Batch A: pure logic and storage**
- M1 `decode.rs`: `attributed_text`, `image_type`, Apple-date to ISO (Python `isoformat` format),
  `contact_id` and its regex, text cleaning (U+FFFC, strip), `fold_reactions`, `rich_link` (D3),
  `originals` text rule, char-based truncation (255/280/300). Port the streamtyped, tapback and
  rich-link cases.
- M2 `links.rs`: `imessage.json` read rules and atomic 0600 write, "already linked to the other
  agent". `db.rs`: SQL builders (optional columns from `PRAGMA table_info`), the `sqlite3` invocation
  and output parser with markers and `hex()` decoding, error-text mapping to the 1.1 table (incl.
  `EPERM`), chat resolution, history/attachments/reactions/originals row mapping. Port
  `MacMessagesTests` read cases with canned `sqlite3 -json` output, plus one `#[cfg(target_os =
  "macos")]` test that builds the Python fixture DB with `/usr/bin/sqlite3` and reads it.

**Batch B: service, routes, switch**
- M3 `service.rs` + `routes.rs`: status merge (D4) and Linux constants (D2), the stamp cache,
  `GET/POST /api/messages/<agent>` (10,000 limit, 415, NUL), `attachments/<n>` (path rules, sips cache
  and prune, size limits, content types), `/open` (`OPENABLE`), `/api/target/<agent>`,
  `/api/system/full-disk-access`, osascript send (D7), D5 header, gate via `DotCore::admit`; claim in
  `core.rs` before `forward`. Port the route, Origin, link and send-argv tests.
- M4 `CLOVY_IMESSAGE_CORE` (D6); **LIVE** in the dev app: statuses for all three, history with a
  photo, a link preview, a tapback and an inline reply, a HEIC preview, open a PDF, link flow,
  Full Disk Access off/on (2.1), one test message to an AI agent (2.4), a reply arriving with the
  window closed (watcher), packaged build stays "Connected" with no new prompt. Then delete
  `messages_mac.py`, `local_files.py`, the Beeper code and routes, their tests, the switch and the
  `--mac-messages` flag; update the two tests named in 4; run the full gate; commit.

## Rulings (2026-12-14)

Every recommendation in section 6 is taken as written (D1 to D8). The `port` bug in section 5 was
confirmed by a test and fixed in `3d2fb40f`, ahead of this stage. Changing the non-macOS
"Connect Beeper" copy is out of scope; it stays word for word.
