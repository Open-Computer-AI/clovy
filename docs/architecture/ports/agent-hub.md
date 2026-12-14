# Agent Hub port contract (stage 6: the last Python into the Rust core, then delete Python)

Read-only survey, 2026-12-14, tree at `dcadb416` (after the iMessage deletion). Paths are
repo-relative; line numbers are at that commit. Only code, tests and docs were read: no logs,
cookies, Keychain items or user data. Format follows [imessage.md](imessage.md) and
[slack.md](slack.md). **LIVE** marks a check that needs the running app; **PACKAGED** marks a
behaviour that only exists in a packaged build (the 0.2.6 window bug, fixed in `3d2fb40f`, lived on
such a path: dev builds load the window from Vite and never touch it).

Goal of the stage (`docs/architecture/2026-12-13-unified-agent-core.md`, "Goal and validation
gates", stage 6): Clovy is one Rust process. No `python3`, no `agent-hub/`, no bundled CPython.

## 0. Shape of today's path

```
window (WKWebView, http://127.0.0.1:<public>/)            Tauri shell (main.rs)
  │ fetch /api/*, EventSource /api/events, /api/core/events     │ hub_request: POST /api/dot|fo/native/*
  ▼                                                             ▼  (X-Mossline-Native, to <public>)
Clovy core (core.rs, hyper, 127.0.0.1:<public>, 4391 if free)
  ├─ /api/core, /api/core/events ............ core.rs:309-326
  ├─ Host localhost:<public> ................ Grok viewer, grok/routes.rs:422-437
  ├─ Grok, Fo, iMessage, Slack, Dot claims .. core.rs:237-297 (all gate with DotCore::admit)
  │    └─ /api/status: forward to Agent Hub for the base, then merge Dot, Grok, iMessage, Fo
  └─ everything else: forward() ............. core.rs:271, 328-352 (Host header kept as sent)
        ▼
Agent Hub (python3 -B agent-hub/inbox_server.py --port <hub> --public-port <public>
           --static-dir <Resources>/dist --watch-stdin), 127.0.0.1:<hub>, stdout+stderr -> agent-hub.log
```

The core also reads Agent Hub's session token: `DotCore::hub_session` (`desktop/src/dot/routes.rs:407-434`)
sends `GET http://127.0.0.1:<hub>/api/session` with `Host: 127.0.0.1:<public>`, takes the
`inbox_session` value from `Set-Cookie`, caches it, and re-asks at most every 5 s
(`SESSION_RECHECK`, `:37`) when a request's cookie does not match ("Agent Hub may have started again",
`:453-457`). No token from Agent Hub -> `502 {"error":"Clovy's local service is not responding."}`
(`HUB_DOWN`, `:54`, `:458`). So today every gated core route depends on Agent Hub being up.

Agent Hub request order (`agent-hub/inbox_server.py:176-283`), which the port must keep:

1. **Host gate**: `Host` must equal `127.0.0.1:<public>` or (behind the core) `127.0.0.1:<hub>`
   (`:66`, `:178-180`). Else `403 {"error": "Open the inbox using its loopback URL."}`.
2. `GET|HEAD /api/session` (no cookie needed), `:182-187`.
3. Static `dist/` for `GET|HEAD` outside `/api/`, `/oauth/`, `/grok-viewer/` when `--static-dir`
   is set, `:188-214`. A miss falls through.
4. Legacy preview table `STATIC`, `GET` only, `:215-222`.
5. **Session gate**: `SimpleCookie(Cookie)`; `CookieError` -> `400`, missing or unequal
   (`secrets.compare_digest`) -> `403`, both `{"error": "Open Clovy to start a local session."}`
   (`:223-229`).
6. **Origin gate** for `POST`: `Origin` must be `http://127.0.0.1:<public>` or `--frontend-origin`
   (`:70`, `:230-231`), else `403 {"error": "Send requests must come from Clovy."}`.
7. Routes (`:232-276`), then `404 {"error": "This inbox route does not exist."}` (`:277`).
8. Exceptions: `InboxError` -> its status and text (`:280-281`); `TimeoutError, OSError, KeyError,
   ValueError` -> `502 {"error": "The connector could not complete this request. Check the
   conversation before retrying a send."}` (`:282-283`); anything else is uncaught (traceback to
   stderr = `agent-hub.log`, connection dropped, the core then answers 502 `HUB_DOWN`).

Methods other than GET/HEAD/POST never reach `route()`: Python's `BaseHTTPRequestHandler` answers
`501` with an HTML error page before the Host gate.

`DotCore::admit` (`dot/routes.rs:436-474`) already applies 1, 5 and 6 with the same texts and
statuses, except: it accepts `127.0.0.1:<hub>` too (`loopback_host`, `:336-349`); it never answers
`400` for a malformed cookie (its `cookie()` parser, `:327-332`, takes the first `inbox_session=`
pair and strips quotes); and it answers `502 HUB_DOWN` when Agent Hub gives no token. Extra write
origins come from `MOSS_FRONTEND_ORIGIN` (`desktop/src/main.rs:111-120`), the same value the dev
launcher passes to Agent Hub as `--frontend-origin` (`scripts/mossline-desktop.mjs:134,141`).

Shared reply headers (Python `respond`, `inbox_server.py:115-130`; Rust twin `dot::routes::reply`,
`dot/routes.rs:215-237`): `Content-Type`, `Content-Length`, `Cache-Control: no-store` (unless
overridden), `Referrer-Policy: no-referrer`, `X-Content-Type-Options: nosniff`,
`Content-Security-Policy: default-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'`
(unless overridden). JSON is `application/json; charset=utf-8`. HEAD gets the headers (with the full
`Content-Length`) and no body. Python's `json.dumps` writes `", "`/`": "` separators and `×`
escapes; serde_json's compact UTF-8 is the same JSON, and nothing compares bytes.

## 1. Every remaining route

All bodies below are read with Agent Hub's `read_body` (`inbox_server.py:319-332`), already ported as
`dot::routes::read_body` (`dot/routes.rs:929-960`): `Content-Length` 1 to 70,000 and media type
`application/json`, else `400 "Send a small JSON object."`; bad JSON `400 "The JSON request is
invalid."`; not an object `400 "Send a JSON object."`. Every gated route uses `DotCore::admit`.

### 1.1 `GET|HEAD /api/session` (Host gate only)

- `200`, body exactly `{"service":"agent-hub"}` (compact, 23 bytes), shared headers, plus
  `Set-Cookie: inbox_session=<token>; HttpOnly; SameSite=Lax; Path=/` (`inbox_server.py:182-187`).
  No `Secure` (plain http), no `Max-Age`/`Expires` (a browser-session cookie).
- Token: `secrets.token_urlsafe(32)`, made once per process (`:73`): 43 characters of
  `[A-Za-z0-9_-]`, never written to disk or logged.
- Consumers: `src/mossline/useInbox.ts:265-267` (switching to live mode; throws "The local inbox
  service did not identify itself." unless `service === "agent-hub"`), `useInbox.ts:478` (first
  status check of a page), `src/mossline/useSlackInbox.ts:246` (before every Slack status poll).
  Also the shell's startup probe `wait_for_hub` (`desktop/src/main.rs:285-315`) and the dev launcher's
  readiness check (`scripts/mossline-desktop.mjs:154-155`). Frontend tests pin the body:
  `src/test/mossline.test.ts:229,324,447,468`, `dot-pause.test.tsx:11`,
  `inbox-core-events.test.ts:50,73`, `inbox-status-state.test.ts:18`.
- Fetch semantics: `inboxRequest` (`useInbox.ts:168-190`) is same-origin `fetch` with default
  credentials, so the cookie rides along; any non-JSON reply becomes "The local inbox service is
  unavailable.".

### 1.2 Static `dist/` serving (`--static-dir`, **PACKAGED** only)

Packaged builds pass `--static-dir <Resources>/dist` (`main.rs:375-376`) and the window loads
`http://127.0.0.1:<public>/` (`main.rs:412-415`, `:1261-1263`). Dev builds load Vite
(`desktop/tauri.conf.json` `devUrl` `http://127.0.0.1:1421`) and never hit this. Rules
(`inbox_server.py:188-214`):

- Applies to `GET` and `HEAD` whose path does not start with `/api/`, `/oauth/` or `/grok-viewer/`,
  after the Host gate, **before** the session gate (static files need no cookie).
- `rel` = `index.html` when the path is `/` (or empty), else `unquote(path).lstrip('/')`: percent
  decoding as UTF-8 with U+FFFD for bad bytes, `+` stays `+`, every leading `/` stripped (so
  `//index.html` is the index). The query string is ignored.
- `target = (static_dir / rel).resolve()`; `static_dir` itself was `resolve()`d at start (`:69`).
  `resolve()` follows symlinks and collapses `..`, so: a symlink inside `dist/` to a file inside
  `dist/` is served; a symlink or `..` that ends outside is not; a missing file is not.
- Served only if `target.is_relative_to(static_dir)` and `target.is_file()` and size
  `<= 20 * 1024 * 1024` bytes and the lower-cased suffix is in `STATIC_MIME` (`:41-57`):

  | suffix | Content-Type | suffix | Content-Type |
  |---|---|---|---|
  | `.html` | `text/html; charset=utf-8` | `.webp` | `image/webp` |
  | `.js` | `text/javascript; charset=utf-8` | `.ico` | `image/x-icon` |
  | `.mjs` | `text/javascript; charset=utf-8` | `.woff2` | `font/woff2` |
  | `.css` | `text/css; charset=utf-8` | `.wav` | `audio/wav` |
  | `.svg` | `image/svg+xml` | `.mp3` | `audio/mpeg` |
  | `.png` | `image/png` | `.json` | `application/json; charset=utf-8` |
  | `.jpg`, `.jpeg` | `image/jpeg` | `.wasm` | `application/wasm` |

  Anything else (directory, too big, other suffix, outside) falls through to the legacy table, then
  the session gate, then 404: **there is no SPA fallback to `index.html`**. (A NUL byte from `%00`
  makes `resolve()` raise `ValueError`, which today becomes the 502 connector text; treat it as a
  miss.)
- Headers on every served file: shared headers, plus
  `Cross-Origin-Opener-Policy: same-origin`, `Cross-Origin-Embedder-Policy: require-corp`,
  `Cross-Origin-Resource-Policy: same-origin`.
- `Cache-Control`: `no-store` for the index; `public, max-age=31536000, immutable` when `rel`
  starts with `assets/`; otherwise `private, max-age=300`.
- The index (`rel == 'index.html'`, i.e. `/` or `/index.html`) also gets
  `Set-Cookie: inbox_session=<token>; HttpOnly; SameSite=Lax; Path=/` and this exact CSP, with
  `<public>` the window's port (`:200-211`):

  ```
  default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' data: blob:; worker-src 'self' blob:; font-src 'self'; connect-src 'self' wss://api.x.ai; frame-src 'self' http://localhost:<public>; object-src 'none'; base-uri 'none'; frame-ancestors 'none'
  ```

  `frame-src` names the Grok computer viewer, which the core serves on `localhost:<public>`
  (`desktop/src/grok/service/computer.rs:220`). The `port` that builds it was the 0.2.6 bug. Other
  served files get the shared default CSP. Because the window loads an external URL, this header
  CSP is the effective one; the Tauri config CSPs in `scripts/package-desktop.mjs:311` do not apply
  to it.
- HEAD: same headers, no body.
- Consumer: the packaged window itself, and everything `dist/index.html` loads (`/assets/*`, fonts,
  `/sounds/*`, `/agent-icons/*`, `/grok-voice-worklet.js`). Cross-origin isolation from COOP/COEP is
  what the window runs under in packaged builds (Vite sets the same two in dev, `vite.config.ts:19-22`).

### 1.3 Legacy preview page (`STATIC`, `GET` only, Host gate only)

`inbox_server.py:23-31,215-222`: `/` -> `agent-hub/index.html` (only reached without
`--static-dir`), `/inbox.css`, `/inbox.js`, `/grok_voice.js`, `/grok_voice_worklet.js`, `/orb.js`,
`/vendor/thinking-orbs/engine.js`; type + `; charset=utf-8`, `Cache-Control: no-store`; `/` gets the
cookie and CSP `default-src 'self'; connect-src 'self' wss://api.x.ai; object-src 'none';
frame-ancestors 'none'; base-uri 'none'`. Reachable today only by opening `127.0.0.1:4391` in a
browser during `pnpm tauri:dev`, in `--browser` mode, and (for the six asset paths, which `dist/`
does not have) in packaged builds. No window consumer: the React app is a port of it
(`src/mossline/grokVoice.ts:2`), has its own worklet (`public/grok-voice-worklet.js`) and orbs
(`src/mossline/orbs/`). `inbox.js` still calls dead routes (`/api/messages/*`, `/connect/beeper`,
`/api/disconnect/beeper`, `/api/target/fo`) and `/api/health` (`agent-hub/inbox.js:732`). See D1.

### 1.4 `GET /api/events` (gated) — Server-Sent Events

- Headers (`inbox_server.py:293-299`): `Content-Type: text/event-stream; charset=utf-8`,
  `Cache-Control: no-cache, no-store`, `Connection: keep-alive`, `X-Accel-Buffering: no`,
  `X-Content-Type-Options: nosniff`. No CSP, no Content-Length; Python answers HTTP/1.0 and ends
  the stream by closing the connection.
- `?after=<int>` (bad or negative -> 0). First frame `event: connected\ndata: {"seq": N}\n\n`, N = the
  bus sequence when `after` is 0. Then per 15 s wait either `event: update\ndata: {"seq": n,
  "events": [{"seq", "topic", "ts", "data"?}]}\n\n` or `: keepalive\n\n` (`:300-315`); a `resync`
  topic when the 256-event history overflowed (`bridge_core.py:332-333`). Ends when the bus closes
  (shutdown).
- **Nothing publishes in production.** The only publisher, `Inbox.forget_status`
  (`inbox_server.py:77-78`), has no caller except `test_bridge_core.py:246`. So the stream is
  `connected {"seq": 0}` then a keepalive every 15 s.
- Consumer: `src/mossline/useInbox.ts:817-851`, in live mode in any browser (not only Tauri):
  `update` frames with topic `status|fo|resync` refresh statuses, `messages` + `data.agent`
  refreshes a thread; `connected` is ignored. The core's own stream (`/api/core/events`,
  `core.rs:356-389`, Host gate only, `connected` data `{}`) is subscribed separately only under Tauri
  (`useInbox.ts:860-880`) and carries `tick`, `status`, `imessage`. No frontend test covers
  `/api/events`. See D6.

### 1.5 `GET /api/status[?refresh=1]` (gated): the base

- Agent Hub answers `200 {"statuses": {}, "beeper": "unauthorized"}` (`inbox_server.py:80-83,274-276`;
  `refresh` is ignored). HEAD and POST are 404 after the gate.
- The core claims `GET /api/status` (`dot/routes.rs:131-132`), forwards it, and merges over the
  forwarded reply in this order (`core.rs:272-292`): Dot `with_statuses` (`dot/routes.rs:498-527`),
  Grok (`grok/routes.rs:470`, gets `force`), iMessage (`imessage/routes.rs:183-208`, gets `force`;
  must stay before Fo), Fo (`fo/routes.rs:195`). Each merge passes anything but a JSON 200 through
  unchanged, which is how a missing or wrong cookie reaches the window as Agent Hub's 403.
- Port: run `dot.admit` first (Host + cookie; a refusal is the reply), then build the base as
  `dot::routes::reply(200, {"statuses":{}, "beeper":"unauthorized"})` and feed it to the same merge
  chain. Keep `beeper`: the window reads it (`useInbox.ts:483,497`) and passes it to Settings, where
  the dead "Connect Beeper" branch uses it (`src/mossline/Settings.tsx:256`). Pinned by
  `src/test/inbox-status-state.test.ts:20`.

### 1.6 `GET /api/report-bug/details?version=<v>&commit=<c>` (gated)

- `200` JSON `{"version", "commit", "os", "arch", "agents": [str], "errors": [str]}`
  (`bug_report.py:139-147`). `version`/`commit` from `parse_qs` first non-blank value (already
  ported as `dot::routes::query_value`, `dot/routes.rs:287-296`), each kept only if it fully matches
  `[\w.-]{1,40}`, else `"unknown"` (`bug_report.py:132-136`).
- Consumer: `src/mossline/ReportBug.tsx:62` (Show preview, with `CLOVY_VERSION` from
  `desktop/tauri.conf.json` and `APP_COMMIT_HASH`).

### 1.7 `POST /api/report-bug` `{text, agent, details, version, commit}` (gated + Origin)

- Checks in order (`inbox_server.py:237-250`): `text` must be a string with non-blank `strip()`,
  else `400 "Describe what happened."`; `agent` (default `""`) must be a string in
  `{"", "Dot", "Grok", "Fo", "Instinct", "Boardy", "Slack"}` (`bug_report.py:131`), else
  `400 "Pick an agent from the list."`. Extra fields (`url`, `repo`) are ignored; the repo is the
  constant `Open-Computer-AI/clovy` (`bug_report.py:15`).
- `details` counts only when it is JSON `true`; then `info = details(...)` with
  `str(body.get('version', ''))`/`str(body.get('commit', ''))` (a JSON `null` becomes `"None"`,
  which passes the id rule; see D11).
- Opens `issue_url(text[:20000], agent, info)` (20,000 code points) with `open_url`:
  `subprocess.run(["open" (macOS) | "xdg-open", url], check=False, timeout=10)` (`:67-68`), exit
  status ignored. Spawn failure (`OSError`) -> 502 connector text; a 10 s timeout is uncaught today
  (dropped connection, the core answers 502 `HUB_DOWN`). Success: `200 {"opened": true}`.
- Consumer: `ReportBug.tsx:73-79`. Frontend test: `src/test/report-bug.test.tsx`.

### 1.8 The bug report itself (`agent-hub/bug_report.py`, 195 lines)

**Agents** (`agent_summary`, `:96-105`, fed by `Handler.report_connections`, `inbox_server.py:135-165`).
`report_connections` starts from `Inbox.connections()`, whose statuses are always `{}` now, so only
the core's headers count. As a direct computation:

| Line, in this order | Shown when | Source today |
|---|---|---|
| `Dot ×<n>` (U+00D7) | `1 <= n <= 64` | `X-Clovy-Dot-Ready` = `dot.ready_count().min(64)` (`core.rs:215-218`) |
| `Grok ×<n>` | `1 <= n <= 64` | `X-Clovy-Grok-Ready` = `grok.grok().ready_count().min(64)`, only when the Grok core exists (`:219-224`) |
| `Fo` | Fo count `>= 1`, or `fo` in the Messages list | `X-Clovy-Fo-Ready` = `fo.ready_count().min(64)` (`:225-230`) |
| `Instinct (iMessage)` | `instinct` in the Messages list | `X-Clovy-Messages-Ready` = `imessage.ready_list().await`, comma list, names `strip()`ped (`:231-235`) |
| `Boardy (iMessage)` | `boardy` in the list | same |
| `Slack` | never today (no source sets a `slack` status) | none |

The header parser accepts ASCII digits of length <= 2 (`:143-145`); since the core caps at 64 the
direct version is `min(count, 64)` and show when `>= 1`. The core strips forged copies of the four
headers from every incoming request (`core.rs:204-210`); with the report served in-process the
headers disappear entirely.

**OS and arch** (`:125-128,144`): macOS `"macOS " + platform.mac_ver()[0]` (the ProductVersion,
e.g. `macOS 27.0`; same value as `/usr/bin/sw_vers -productVersion`, which `main.rs:981` already
runs); elsewhere `"<uname sysname> <uname release>"`, e.g. `Linux 6.8.0-49-generic`.
`arch` = `platform.machine()` = `uname -m`: `arm64` on Apple silicon, `x86_64` on Intel and Linux
x86, `aarch64` on Linux ARM. Rust's `std::env::consts::ARCH` says `aarch64` on Apple silicon, so map
it to `arm64` on macOS.

**Errors** (`recent_errors`, `:114-122`): open `log_path()` (macOS `~/Library/Logs/Clovy/agent-hub.log`,
else `~/.local/share/mossline/logs/agent-hub.log`, not XDG-aware, `:108-111`); any `OSError` -> `[]`.
Read the last 262,144 bytes (`LOG_TAIL_BYTES`), decode UTF-8 with replacement, split with Python
`str.splitlines` (on `\n`, `\r\n`, `\r`, `\v`, `\f`, `\x1c`, `\x1d`, `\x1e`, `\x85`, U+2028, U+2029;
the first partial line is kept); keep lines whose **raw** text matches `Error|Exception|Traceback| 5\d\d\b`
(case-sensitive); each becomes `scrub(line.strip())[:300]`; keep the last 20 (`ERROR_LINES`).

**Scrub** (`scrub`, `:59-93`), in this order on each line:

1. Cut to 1,000 code points (`MAX_LINE`).
2. Replace the literal `$HOME` (when longer than 1 character) with `~`, then
   `/(?:Users|home)/[^/\s"']+` with `~`.
3. Quoted text: `"([^"]*)(?:"|$)|'([^']*)(?:'|$)` -> `[removed]`, unless the inner text fully matches
   `^[\w./~ -]+\.(py|mjs|js|ts|tsx|rs)$` (a source file path), which is kept with its quotes. An
   unterminated quote runs to the end of the line.
4. Secret pairs: scan for `(?<![\w-])([\w-]{1,60})\s{0,3}[:=]\s{0,3}`; when the key matches
   `(?i)token|key|secret|code|session|sig|password|passwd|auth|cookie|credential` and does not match
   `(?i)error$|exception$`, and the next `\S+` exists, is not (case-insensitively) one of
   `bearer basic digest negotiate token`, and does not start with `[removed]`, replace that value with
   `[removed]` and continue after it; otherwise continue right after the separator (so
   `request: password=x` still catches `password`).
5. Then each of these in order (`:23-43`):
   - `(?i)\b(bearer)\s+\S+` -> `\1 [removed]`
   - `(?i)\b(basic|digest|negotiate|password|passwd|secret|api[-_]?key)\s+(?!\[removed\])\S+` -> `\1 [removed]`
   - `(?i)\b(token)\s+(?=[^\s\d_]{0,200}[\d_])\S+` -> `\1 [removed]` (only a value holding a digit or
     `_`, so "Token refresh failed" stays)
   - `\b(?:AKIA|ASIA)[A-Z0-9]{12,}\b`, `\bgh[pousr]_[A-Za-z0-9]{16,}`, `\+\d{7,15}\b`,
     `\(\d{3}\)\s?\d{3}-\d{4}\b|\b\d{3}-\d{3}-\d{4}\b` -> `[removed]`
   - `(https?://)[^/\s@]+@` -> `\1[removed]@`; `(https?://[^\s?#]+)\?\S+` -> `\1?[removed]`
   - `\bsk-[A-Za-z0-9_-]{16,}`, `\bxox[a-z]-[A-Za-z0-9-]+`,
     `\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)?`, `[\w.+-]+@[\w-]+\.[\w.-]+`,
     `\b[A-Fa-f0-9]{32,}\b`, `[A-Za-z0-9+/_-]{40,}={0,2}` -> `[removed]`

   Python `\w`, `\b` and `\s` are Unicode-aware (str patterns). The vetted `regex` crate
   (`regex 1.12.4` in `src-tauri/Cargo.lock:4232`) is Unicode-aware too but has **no look-around**:
   do the `(?<![\w-])` check, the `(?!\[removed\])` check and the `token` digit lookahead in code (for
   the key pattern this means: a maximal `[\w-]` run of 1 to 60 characters not preceded by `[\w-]`,
   then `\s{0,3}[:=]\s{0,3}`). The scrub must stay linear: the 200,000-character cases in
   `test_bug_report.py:93-98` run in under 1 s.

**URL** (`issue_url`, `:150-195`). `text` is `strip()`ped. Title: first non-blank line, `strip()`ped,
else `Bug report`; prefixed `[<agent>] ` when an agent is given; cut to 80 code points. Body: without
details, just the (possibly cut) text. With details, joined with `\n`:

```
<text>

### Details
- Clovy <version> (commit <commit>)
- <os>, <arch>
- Connected: <agents joined with ", ", or "none">
```

and, only if there are error lines, `""`, `<details><summary>Recent Agent Hub errors</summary>`, `""`,
three backticks, each line, three backticks, `""`, `</details>`. Link:
`https://github.com/Open-Computer-AI/clovy/issues/new?` + `urlencode({title, body, labels:
"bug,from-app"})` in that key order. Python `urlencode` = `quote_plus` on UTF-8: unreserved are
`A-Z a-z 0-9 _ . - ~`, space -> `+`, everything else `%XX` (upper-case hex). The url crate's
`form_urlencoded` differs on `*` and `~`, which changes lengths, so write the 10-line encoder.
Trimming while `len(url) >= 7500` (`MAX_URL`): drop the oldest error line while more than 5 remain;
then shorten the text to `floor(len * 9 / 10)` code points (Python's `int(len * 0.9)` gives the same
integer) while it is longer than 200, appending `…` (U+2026) to every cut body; then drop the
remaining error lines oldest first; then keep cutting the text (to empty). The title always comes
from the full text.

### 1.9 `POST /api/system/microphone-access` `{}` (gated + Origin)

Reads the body first (`read_body`, so `{}` with `Content-Length: 2` is required), then non-macOS ->
`400 "Microphone privacy settings are only available on macOS."`; macOS: `open_url(
"x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone")` (`inbox_server.py:32,
251-257`) and `200 {"ok": true}`; spawn failure -> 502 connector text. Consumer:
`openMicrophoneSettings` (`src/mossline/grokVoice.ts:26-28`), called from `App.tsx:570`,
`useDictation.ts:481`, `grokVoice.ts:647`. The twin already ported is iMessage's Full Disk Access
opener (`imessage/service.rs:594-607`, `/usr/bin/open`, 10 s, via the `Programs` trait).

### 1.10 `POST /api/transcribe` (the 503 stub)

Agent Hub repeats the validations and always ends with `503 "Connect a Dot (ChatGPT) or Grok account
to transcribe speech."` (`inbox_server.py:85-104,258-260`). The core already claims the route
(`dot/routes.rs:137-138`) and validates the same (`:630-698`); it only reaches Agent Hub through
`hub_transcribe` (`:729-754`) when the core has no Grok (`grok_transcribe`, `:710-713`), which happens
only when `$HOME` is unset (`main.rs:131`). Port: that branch returns
`error_reply(refusal(503, NO_TRANSCRIBER))` (`NO_TRANSCRIBER`, `:69`). Consumer:
`src/mossline/useDictation.ts:281`.

### 1.11 `GET /api/health`, `GET /api/bridges` (gated)

`{"service": "agent-hub", "unifiedBridge": true, "eventSeq": <int>}` and
`{"unified": true, "bridges": {}, "httpPool": {...}, "eventBus": {...}}` (`inbox_server.py:261-270`,
`bridge_core.py:390-409`). No window consumer; the only caller is the legacy `inbox.js:732`. See D3.

### 1.12 Everything else

After the gates, `404 {"error": "This inbox route does not exist."}` with the shared headers. Includes
`GET /grok-viewer/...` on `Host: 127.0.0.1:<public>` (the viewer answers only on `localhost`), any
`/oauth/...`, HEAD on API routes, and SPA-looking paths in packaged builds.

## 2. The shell and scripts around Agent Hub

### 2.1 `desktop/src/core.rs`

- `start_with(listener, hub_port, dot, grok, fo, imessage, slack)` (`:126-166`); `handle` gets
  `(public, hub_port)` (`:178-183`) and every route owner's `answer`/`admit` takes `hub_port` only to
  accept `Host: 127.0.0.1:<hub>` (`dot/routes.rs:336-349`) and to reach Agent Hub.
- `forward` (`:328-352`): rewrites the URI to `http://127.0.0.1:<hub><path?query>`, keeps every
  header including `Host`, streams both bodies; connection failure ->
  `502 {"error":"Clovy's local service is not responding."}` (no shared headers).
- Ready headers (`:168-175`, `:204-236`): stripped from every request, set on
  `/api/report-bug[/details]`. Deleted by the port (1.8).
- Callers of `hub_port` beyond core.rs: `dot/routes.rs` (`hub_session`, `admit`, `admit_native`,
  `answer`, `transcribe`), `grok/routes.rs`, `fo/routes.rs:120`, `slack/routes.rs`,
  `imessage/routes.rs` (11 admit call sites), and each module's test `hub()` stand-in
  (`dot/routes.rs:1463-1546`, `grok/routes.rs:682`, `fo/routes.rs:321`, `slack/routes.rs:241`,
  `imessage/routes.rs:362`) which serves `/api/session` with a fixed `TOKEN`.

### 2.2 `desktop/src/main.rs`

| Item | Lines | What it does | After the port |
|---|---|---|---|
| `HubConfig`, `HUB_CONFIG`, `active_hub` | 24-45 | port + native key for `hub_request`; packaged: the **window** port; dev: `MOSS_HUB_PORT` (default 4391) + `MOSS_DOT_NATIVE_KEY` (64 hex) | keep the idea, rename (it addresses the core, not Agent Hub) |
| `HUB_CHILD` | 30 | the Python child | delete |
| `generate_native_key` | 47-54 | 32 bytes from `/dev/urandom`, hex | keep (shell-to-core secret); may switch to `getrandom` |
| `bind_window_port` | 58-62 | 4391 if free (keeps the window's saved origin state), else any | keep |
| `free_port` | 65-70 | Agent Hub's private port | delete |
| `dot_core` | 89-123 | builds `DotCore` with `native_key` and `MOSS_FRONTEND_ORIGIN` | also takes the session token |
| `start_dev_core` | 229-251 | dev: binds `MOSS_HUB_PORT`, forwards to `MOSS_CORE_HUB_PORT` | bind `MOSS_HUB_PORT` only |
| `hub_log_file` | 254-283 | `~/Library/Logs/Clovy/agent-hub.log` (Linux `~/.local/share/mossline/logs/`), dir created, **emptied when > 2 MiB at open**, append, mode 0600 (also re-chmods an old 0644 file) | becomes the core's log (D9) |
| `wait_for_hub` | 285-315 | 15 s: child exited -> "Clovy local service exited during startup (<status>). Check agent-hub.log."; else `GET /api/session` on the window port until `200`, every 120 ms; timeout "Clovy local service did not start on port <p>." | delete (the listener is bound before the window exists) |
| `enriched_path` | 317-332 | `~/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH` for Python's children | delete (the core runs `/usr/bin/*` by absolute path; only Linux `xdg-open` uses `PATH`) |
| `start_packaged_hub` | 334-416 | dev guard (`MOSS_DOT_NATIVE_KEY` set -> `None`); needs `Resources/agent-hub/inbox_server.py` **and** `Resources/dist`, else `None`; key, window port, hub port; Python = `MOSS_PYTHON`, else `Resources/runtime/python/bin/python3` with `PYTHONHOME`, else `python3` (Linux: drops `LD_LIBRARY_PATH`); args `-B <svc> --port --public-port --static-dir <dist> --watch-stdin`; env `PATH`, `PYTHONDONTWRITEBYTECODE=1`, `MOSS_DOT_NATIVE_KEY`, minus `PYTHONHOME`/`PYTHONPATH`; stdout+stderr to the log; spawn; build cores; `core::start_with`; `wait_for_hub`; return `http://127.0.0.1:<port>/` | `start_packaged_core`: dev guard, `Resources/dist` check only, key, session, port, `start_with(..., Some(dist))`, URL. **If the `inbox_server.py` check survives, the packaged app silently loads `tauri://` with no API** (PACKAGED) |
| `stop_packaged_hub` | 418-439 | drop stdin (Agent Hub's `--watch-stdin` exits on EOF), wait 1.5 s, then kill | delete; callers `restart_to_update` (`:710-711`) and `RunEvent::Exit` (`:1318-1319`) |
| `hub_request`, `dot_request` | 441-494 | shell sign-in steps, `POST /api/<svc>/native/<step>` to the **core's** window port with `X-Mossline-Native`; already core-served (`DotCore::admit_native`) | keep; rename and fix comments |
| `log_update_error` | 621-626 | appends "Clovy update: <what> failed: <error>" to the log | keep, on the new log |
| comments | 666-669, 710, 754, 765 | name Agent Hub | reword |
| `setup` | 1243-1248 | packaged URL or dev core | unchanged shape |

`--watch-stdin` (`inbox_server.py:346,375-383`) was the orphan guard: a crashed or killed app closed
the pipe and Python exited. With one process there is nothing to orphan.

### 2.3 `scripts/mossline-desktop.mjs` (dev launcher, `pnpm tauri:dev`, `pnpm mossline:preview`)

- `python = MOSS_PYTHON || "python3"`, `service = MOSS_SERVICE || agent-hub/inbox_server.py` (`:15-16`),
  `access(service)` (`:97`), ports 1421 and 4391 must be free (`:98-99`), 4393 too unless
  `--browser` (`:137`).
- Desktop mode: copies `desktop/` to `.mossline/native`, `cargo build` (`:100-123`); env
  `MOSS_DOT_NATIVE_KEY` (random), `MOSS_HUB_PORT=4391` (the window port), `MOSS_CORE_HUB_PORT=4393`,
  `MOSS_FRONTEND_ORIGIN=http://127.0.0.1:1421` (`:125-135`); runs Agent Hub
  `--port 4393 --public-port 4391 --frontend-origin http://127.0.0.1:1421` and Vite on 1421
  (`:138-149`); waits for Vite and `http://127.0.0.1:4393/api/session` (`:154-155`); launches the app
  (macOS: a staged `.mossline/Clovy.app`, `:81-93`).
- `--browser` (`package.json:14`): no cargo, no core; Agent Hub alone on 4391
  `--frontend-origin 1421` + Vite; prints the Vite URL (`:156-158`). So today's browser preview has no
  Dot, Grok, Fo, Slack or iMessage at all (comment `:136`): a live mode with empty statuses, or the
  React sample mode with `?preview` (`useInbox.ts:193-196`). See D2.
- Vite proxies `/api`, `/connect`, `/grok-viewer` to 4391 with `changeOrigin` (`vite.config.ts:23-27`),
  so writes arrive with `Host: 127.0.0.1:4391` and `Origin: http://127.0.0.1:1421`. `/connect` is dead.

### 2.4 Packaging

`scripts/package-desktop.mjs` (also used by `.github/workflows/release-desktop.yml:61` and
`scripts/release.mjs:154`):

- `copyCleanAgentHub` (`:173-193`, skips `__pycache__`, `test_*`, `*.md`, `output`, `.pyc`, ...) into
  `resources/agent-hub` (`:234`) and the resource map `"resources/agent-hub": "agent-hub"` (`:325`).
- CPython: runtime source candidates (`:237-258`, `MOSS_RUNTIME_SOURCE`,
  `~/Library/Application Support/Mossline/runtime`, an installed Clovy's `Resources/runtime`),
  `portablePython` (`:45-75`, `MOSS_PYTHON_HOME`, uv's `cpython-3.13*-macos-<arch>-*`), copy `bin`
  and `lib` minus test/idlelib/tkinter/ensurepip/turtledemo (`:262-289`, macOS only), resource
  `"resources/runtime": "runtime"` when found (`:327`). Header comment `:7`.
- Linux deb/rpm `depends: ["python3", "xdg-utils"]` (`:334-341`).
- The rest (signing, DMG, CSP in the config, `resources/dist`) stays.

`scripts/package-linux-docker.mjs`: its own `copyCleanAgentHub` (`:32-48`, `:66`), resources
`agent-hub`, `dist`, `runtime` (`:83-87`), the Dockerfile's uv + CPython 3.13 layer and its
`LINUX_PYTHON_OK` check (`:110-123`), and `mkdir/cp /opt/clovy-runtime` into the build (`:151-152`).
deb depends only `xdg-utils` already (`:89`).

`scripts/release.mjs:72-75` runs the build Mac's `/usr/bin/python3` to list the update tarball: a
build-host tool, not bundled; out of scope.

## 3. State on disk (what upgrading users have)

- **Session secret: none on disk.** Agent Hub's token lives in memory, new each launch. The window
  may hold a stale `inbox_session` browser-session cookie from the last launch in WebKit's store; it is
  simply refused (403) until `/api/session` or the packaged `index.html` sets the new one, which the
  window does first on load (`useInbox.ts:478`). Keep the cookie name, `Path=/` and attributes so the
  new value overwrites the old one. The native key is also per launch, memory only.
- **Log**: `~/Library/Logs/Clovy/agent-hub.log` (Linux `~/.local/share/mossline/logs/agent-hub.log`),
  mode 0600, emptied at a start when over 2 MiB. Contents: Agent Hub's start line ("Clovy is
  listening at http://127.0.0.1:<port>"), Python tracebacks, and the shell's "Clovy update: ... failed"
  lines. The shell's comment says it can hold message previews and account names (`main.rs:267-268`).
  Nothing else in Rust writes there; the core's `eprintln!` (`core.rs:193`, `dot/service.rs:1016,1020`)
  goes to the app's stderr, which nobody captures in packaged builds.
- **Bundle**: `Contents/Resources/agent-hub/` and `Contents/Resources/runtime/python/` (macOS),
  `runtime/` in the Docker-built Linux packages. The updater replaces the whole bundle, so they vanish
  on update; the installing (old) app still stops its own Agent Hub first (`restart_to_update`). No
  `.pyc` is ever written (`-B`, `PYTHONDONTWRITEBYTECODE`).
- **Data folder** (`~/Library/Application Support/Mossline/`): nothing in it belongs to Agent Hub any
  more. `bridge_core.write_private_json`/`SUPPORT` have no caller. `Mossline/runtime` there is only a
  build-host source for `package-desktop.mjs`; nothing in the app reads or creates it.
- **Linux**: the deb/rpm no longer needs `python3`; dpkg/rpm leave the system Python installed.
- **Window origin**: unchanged as long as the core keeps binding 4391 first, so `localStorage`
  (`mode`, read markers, drafts) carries over.

## 4. Existing tests (what each pins; port or drop)

`pnpm test:agent-hub` (`package.json:16`): `node --test test_orb.cjs` + `python3 -m unittest
test_inbox_server test_bridge_core test_bug_report` (40 pass after the iMessage deletion, per `imessage-progress.md:20`).

`agent-hub/test_inbox_server.py`:

| Test | Pins | Port? |
|---|---|---|
| `test_preview_assets_serve_without_provider_access` (`:13-34`) | legacy page assets with Host only, `utf-8`, root CSP `connect-src 'self' wss://api.x.ai` | drop with D1 |
| `test_the_built_window_is_served_from_the_static_dir` (`:36-51`) | `/` from a static dir: 200, body, `frame-src 'self' http://localhost:4391;` | **port** (the 0.2.6 regression) and extend: cookie, COOP/COEP/CORP, cache rules, MIME, escapes |
| `test_behind_clovys_core_it_also_answers_its_own_private_address` (`:53-67`) | Host gate on `/api/session`: public and hub hosts 200, another port 403 | **port** as: public host 200 with cookie, any other host (incl. `localhost:<public>`, another port, none) 403 `WRONG_HOST` |
| `test_every_{grok,fo,slack,dot}_route...` (`:69-186`) | Agent Hub serves none of those routes (404), viewer host 403, `/api/session` still 200 | drop (the Rust claim tests own these routes) |
| `test_second_loopback_frontend_gets_a_session_and_requires_exact_write_origin` (`:188-216`) | cookie is `HttpOnly` and carries the token; mic POST from `:1422` 403 and opens nothing; from the frontend origin opens once and answers `{"ok": true}` | **port** |
| `test_apple_messages_and_beeper_are_not_served_here_and_status_keeps_its_base_shape` (`:218-238`) | 9 removed routes 404 with the exact text; `/api/status?refresh=1` base shape | **port** (404 fallback + base through the merges) |

`agent-hub/test_bridge_core.py`: three `HttpPool` tests (`:120-195`, no production caller: drop);
`test_event_bus_delivers_realtime_and_resyncs_on_overflow` (`:196-220`, no producer: drop);
`test_unified_bridge_endpoints_and_sse_stream` (`:222-256`: health/bridges shape and an SSE `connected`
+ `update`; port only the `/api/events` headers and `connected` frame, per D6);
`test_microphone_access_and_unified_transcribe_router` (`:258-288`: the exact Microphone URL, the
stub's 503 and 400 texts: port the URL; the transcribe texts are already pinned in `dot/routes.rs`,
add one test that a core with no Grok answers 503 `NO_TRANSCRIBER` without any upstream).

`agent-hub/test_bug_report.py` (all **port**, as Rust tests over the same inputs): `ScrubTests`
(`:15-98`: secrets/emails/quotes mid-line, secret keys + URL queries + logins, a pair after another
key, a quote cut by the length limit, other schemes + cloud keys + "Token refresh failed" kept, home
paths, timestamps kept, phone numbers and iMessage handles, 200k-char lines in < 1 s);
`SummaryTests` (`:101-112`, order and counting); `UrlTests` (`:115-145`: fixed repo, labels, title
tag and 80 cut, details-off body, the 7,500 limit with non-ASCII text keeping the newest errors);
`DetailsTests` (`:148-162`: id rule, error-line filter + scrub, missing log); `RouteTests`
(`:165-295`: 400s open nothing, fixed repo ignoring `url`/`repo`, details preview, and the five header
tests, which become tests of the in-process counts: Dot `×2`, cap/garbage cases disappear, Grok,
Fo from either source, Messages list, "an empty list counts none").
Before deleting Python, generate golden vectors from `bug_report.py` (a throwaway script outside the
repo: a few hundred scrub inputs including the test lines and random mixes of the patterns, plus
`issue_url` for long/non-ASCII/many-error cases) and commit them as a Rust fixture, as the Grok
transcript port did.

`agent-hub/test_orb.cjs`: legacy orb engine only; drop with D1.

Rust tests that change (`cargo test` in `desktop/`):

- `core.rs:482-495` `it_passes_requests_through_with_the_windows_host`, `:497-514`
  `it_streams_a_reply_as_it_arrives`, `:600-610` `it_reports_a_missing_hub_as_a_bad_gateway`: delete
  with `forward`; replace with "an unclaimed path is the gated 404" and "`/api/session` sets the
  core's cookie".
- `dot/routes.rs`: the fake hub (`:1463-1546`) and the asserts on what reached it (`:1715-1721`,
  `:1837-1852` "session asked once", `x-hub` on `/api/dot/activity`), `status_adds_every_dot_account_
  to_agent_hubs_reply` (`:1855`), `transcription_asks_chatgpt_first_then_agent_hub` (`:3131`, the
  Agent Hub Grok branch goes), `a_bug_report_names_the_cores_ready_dots_to_agent_hub` (`:3246-3281`,
  becomes "details lists `Dot ×2`").
- `grok/routes.rs:682,821,935,972`, `fo/routes.rs:321,386-397`, `slack/routes.rs:241,295-301`,
  `imessage/routes.rs:362,570-577,769` (fake hubs and `start_with` calls), and
  `imessage/routes.rs:870,1043` (header tests -> details `agents`).
- `main.rs:1343-1390` (`json_text`, `error_text`, `reply_body`): keep; they read core replies.

Frontend tests: none change if 1.1, 1.4 and 1.5 keep their shapes.

## 5. Delete list at the end of the stage

In `agent-hub/` (the whole directory; 2.8 MB tracked): `inbox_server.py`, `bridge_core.py`,
`bug_report.py`, `test_inbox_server.py`, `test_bridge_core.py`, `test_bug_report.py`, `test_orb.cjs`,
`index.html`, `inbox.js`, `inbox.css`, `orb.js`, `grok_voice.js`, `grok_voice_worklet.js`,
`vendor/thinking-orbs/{engine.js,LICENSE}`, `THIRD_PARTY_NOTICES.md` (covers only the legacy page's
gradient; the React app's copy is upstream os-clovy code in `src/styles/`), `INBOX_PLAN.md`,
`README.md`, `.gitignore`, `output/` (historical screenshots, a walkthrough video, a roadmap PDF and
`html/mossline-technical-plan.html`; git history keeps them). Untracked `__pycache__/` goes too.

Outside `agent-hub/` (from `git grep` over the tree):

- `package.json:16` `test:agent-hub` (delete); `:14` `mossline:preview` (keep or change per D2).
- `desktop/src/main.rs` (2.2), `desktop/src/core.rs` (2.1), the `hub_port` parameter and
  `hub_session`/`hub_transcribe`/`HUB_DOWN`/`SESSION_RECHECK` in `desktop/src/dot/routes.rs`, the
  `HUB_DOWN` copy in `imessage/routes.rs:22,194` (a status-merge failure; keep the text, it no longer
  names a second process), the module doc in `dot/routes.rs:1-5`, and the fake hubs in the five route
  modules' tests.
- `scripts/mossline-desktop.mjs` (2.3), `scripts/package-desktop.mjs` and
  `scripts/package-linux-docker.mjs` (2.4).
- Docs: `README.md:29,56,67,83-84,114,127`, `MOSSLINE.md:25,27`, the progress log in
  `docs/architecture/2026-12-13-unified-agent-core.md`, and a pointer from
  `docs/architecture/ports/imessage-progress.md:24-48` to this contract. Historical plans and specs
  under `docs/superpowers/` describe past work and stay as they are.
- Frontend comments only (optional, no behaviour): `ReportBug.tsx:20`, `useInbox.ts:817`,
  `onboarding/gate.ts:22,25,41,48`, `dotSignIn.ts:5,16`, `App.tsx:2109`, `GrokSignIn.tsx:32`,
  `DotAccounts.tsx:96`, `model.ts:377,384,396`, `dotVoice.ts:1`, `AgentInspector.tsx:168`; test titles
  in `src/test/*.test.ts(x)` that say "Agent Hub". `useInbox.ts:266` and the tests that mock
  `{service: "agent-hub"}` stay (D5).
- Not referencing Agent Hub (checked): `.github/workflows/*` (the Python checks in
  `rc-desktop-dmg.yml:428`, `promote-desktop.yml:594`, `production-desktop-windows.yml:350` and
  `scripts/build-signed-dmg.sh:247` belong to the `src-tauri` app; `release-desktop.yml` only runs
  `package-desktop.mjs`), `biome.json`, `tsconfig*.json`, `vitest.workspace.ts`, `Makefile`,
  `desktop/Info.plist`, `desktop/entitlements.plist` (audio input only), `desktop/tauri.conf.json`
  (no resources; the packaged resource map is written by the script), `desktop/capabilities/*`,
  `CONTEXT.md`, `docs/index.md`, `docs/adr/`. `scripts/check-*-release-age.py` and
  `scripts/hooks/*.py` are repo tooling, not the app.
- Kept on purpose: `AGENT_HUB_GROK_AGENT` (`main.rs:148`, documented in `MOSSLINE.md:33`; a user
  setting, renaming it would silently drop it), and the June/Mossline data paths.

## 6. Open decisions (recommendation in bold)

- **D1 Legacy preview page.** No window consumer, dead routes inside, only reachable by hand.
  **Delete it with its assets, `test_orb.cjs`, the vendored orb engine and its notice; the core serves
  no `STATIC` table, so those paths become the gated 404.**
- **D2 `--browser` dev mode.** Today it is Agent Hub alone (no agents) + Vite. **Keep the flag as
  "Vite only, no cargo, no Python": print `http://127.0.0.1:1421/?preview` (the React sample mode,
  which needs no API) and say that live data in a browser tab comes from running `pnpm tauri:dev` and
  opening `http://127.0.0.1:1421` (the core already accepts that origin and Vite proxies to it).**
  Update `MOSSLINE.md:25` and `README.md:71` to match.
- **D3 `/api/health`, `/api/bridges`.** **Delete both** (gated 404). Their only caller is the deleted
  legacy page; `/api/core` already says which service answers.
- **D4 Session secret at start.** **The shell makes it once per launch: 32 bytes from `getrandom`
  (already a dependency, `desktop/Cargo.toml:27`), base64url without padding (43 characters, the
  `token_urlsafe(32)` alphabet and length), memory only, passed into `DotCore::new` next to the native
  key, which stays a separate secret (it never reaches the page). `admit` compares in constant time as
  now (`same`, `dot/routes.rs:351-357`); `hub_session`, `SESSION_RECHECK` and the session `502` go.**
  Do not persist it: a per-launch token is today's behaviour and limits a leaked cookie to one run.
  Tests construct `DotCore` with a fixed token instead of a fake hub.
- **D5 `/api/session` body.** **Keep `{"service":"agent-hub"}` byte for byte**; the window rejects
  anything else (`useInbox.ts:266`) and eight frontend tests mock it. Rename only together with the
  frontend, later.
- **D6 `/api/events`.** **Serve it from the core as today's idle stream: gated (Host + cookie), the
  same five headers, `event: connected\ndata: {"seq": 0}\n\n`, then `: keepalive\n\n` every 15 s, ended
  at shutdown; never publish on it.** Aliasing it to `/api/core/events` would make every `status`
  event refresh twice; a 404 would change what the window does. Removing the window's subscription is
  a separate frontend change.
- **D7 `/api/status` base.** **Keep `{"statuses":{}, "beeper":"unauthorized"}` behind `admit`, fed to
  the existing merge chain in the existing order.**
- **D8 `/api/transcribe` stub.** **No route: the no-Grok branch answers 503 `NO_TRANSCRIBER` itself.**
- **D9 The log once there is no Python.** The bug report's "recent errors" came from Python's own
  stderr; the core logs nothing to a file. **Rename the file to `clovy.log` in the same folder with the
  same rules (create dir, 0600, empty at start when over 2 MiB); route the core's existing `eprintln!`
  sites and `log_update_error` through one `core::log` helper that writes
  `<YYYY-MM-DD HH:MM:SS UTC> Error <area>: <text>` (so the report's `Error` filter keeps them), install
  a panic hook that logs the panic message and location the same way, and point the report at
  `clovy.log`. Never log tokens, cookies, request bodies or queries (the trace already prints paths
  only). Leave the old `agent-hub.log` where it is (0600, bounded) and stop reading it; change the
  details summary to `Recent Clovy errors`.** That label is GitHub issue text, not app UI; if the user
  wants it word for word, keep "Agent Hub".
- **D10 Slack in the report.** Today Slack is never listed (no source). **Keep that in the port**;
  listing Slack when the Slack core is connected is a one-line follow-up.
- **D11 Non-string `version`/`commit` in the POST body.** Python `str()`s them (`null` -> `None`).
  **Treat any non-string as `unknown`.** The window always sends strings; no test pins it.
- **D12 Methods other than GET/HEAD/POST.** Python answers 501 with an HTML page before the Host gate.
  **Answer 501 `{"error": "This inbox route does not exist."}` with the shared headers.**
- **D13 Malformed `Cookie` header.** Python can answer 400 on a `CookieError`; `DotCore::admit` never
  does. **Keep `admit`'s behaviour (403 when no matching token is found).**
- **D14 Where the code goes.** **A new module `desktop/src/base/` (Agent Hub's plumbing):
  `report.rs` (bug report), `files.rs` (static `dist/`), `log.rs`, `routes.rs` (session, static,
  status base, events, report routes, microphone, fallback). `core.rs` calls it where `forward` is
  today. Remove `hub_port` from every signature; `loopback_host` accepts only `127.0.0.1:<public>`.**
  Programs (`open`, `xdg-open`, `sw_vers`) go through `dot::accounts::Run` (`dot/accounts.rs:318-326`)
  so tests use fakes; opener spawn failure or 10 s timeout -> 502 connector text, exit status ignored.
- **D15 A switch for a side-by-side check?** Earlier stages shipped behind `CLOVY_*_CORE`. Here the
  core cannot share a session token with a Python process it no longer reads from, and nothing here
  holds user data. **No switch: compare shapes read-only against an installed 0.2.8 (which still runs
  Agent Hub) with the same requests, then delete in the same batch.**
- **D16 Packaging.** **Drop the runtime and `agent-hub` resources entirely; deb/rpm depend only on
  `xdg-utils`; after `tauri build`, fail the script if the bundle holds `agent-hub`, `runtime` or any
  `python3*` (the check `scripts/build-signed-dmg.sh:247` does for the other app).**
- **D17 Dev env names.** **Keep `MOSS_HUB_PORT` (the window port) and `MOSS_DOT_NATIVE_KEY` (also the
  dev/packaged switch in `start_packaged_hub`); drop `MOSS_CORE_HUB_PORT`, `MOSS_SERVICE`,
  `MOSS_PYTHON`, `MOSS_PYTHON_HOME`, `MOSS_RUNTIME_SOURCE`.** Renames can come later.
- **D18 Release.** Per gate 7, **release after this stage (the Python runtime is removed) and check the
  published assets, `latest.json` and signatures.**

## 7. Slices (offline: temp dirs, fake `Run`, no network, no real log or Keychain)

**Batch 1 (Rust only, `desktop/src/base/` + core wiring; Agent Hub still bundled until batch 2)**

- B1 `report.rs`: `scrub`, `summary(counts)`, `issue_url` with the Python-exact `quote_plus`,
  `details(counts, log_path, version, commit, system)` with OS/arch through fakeable inputs, the log
  tail (256 KiB, `splitlines` separators, `Error` filter, 300/20 cuts). Golden fixture from
  `bug_report.py` (section 4) plus every `test_bug_report.py` case. No routes yet.
- B2 `files.rs`: resolve (decode, strip, canonicalize, inside-check, file, 20 MiB, MIME), headers, the
  index CSP built from the public port, cache rules, cookie on the index. Tests: the 0.2.6 regression,
  `/index.html`, `/assets/x.js` immutable, `/x.svg` private 300, unknown suffix, directory, too large,
  `..`, `%2e%2e`, symlink out, symlink in, `%00`, HEAD.
- B3 `log.rs`: open/rotate/0600/append, `log_error`, panic hook; `log_update_error` uses it. Tests in a
  temp dir (rotation at 2 MiB, mode, an existing 0644 file re-chmodded).
- B4 Session + routes + wiring: `DotCore::new(..., session)`, `hub_session` removed, `admit` without
  the 502; `base::routes` answers 1.1, 1.2, 1.4 to 1.9 and 1.12 in Agent Hub's order (Host, session,
  static, then gated routes); `core.rs` drops `forward`, the ready headers and `hub_port`; Dot's
  status claim starts from the base; transcribe without Grok -> 503. Port the `test_inbox_server.py`
  and route tests from section 4 through the real core (as `imessage/routes.rs` tests do), update the
  five modules' fakes. Gate: `cargo test`, `clippy --all-targets`, `fmt --check` in a build copy
  (never cargo in `desktop/`, as in earlier stages).

**Batch 2 (shell, scripts, deletion, live and packaged checks)**

- B5 `main.rs`: `start_packaged_core` (dist check only, session, `start_with(.., Some(dist))`), no
  child/wait/stop/PATH/Python; `start_dev_core` binds `MOSS_HUB_PORT` only; comments. Dev launcher:
  no Python, no 4393, waits for Vite only, D2 for `--browser`. Packagers: D16. `package.json`: drop
  `test:agent-hub`. Delete `agent-hub/`. Docs (section 5). Full gate: vitest (only the known
  failures), typecheck, Biome, cargo test/clippy/fmt.
- B6 **LIVE** in the dev app (`pnpm tauri:dev`): no `python3` process anywhere under Clovy; every
  connection as before (Dot, Grok, Fo, Slack live, iMessage); a POST from the Vite origin works (e.g.
  a Dot read marker or Slack status); Report a bug preview shows version, commit, `macOS <ver>`,
  `arm64`, the right agents, and errors from `clovy.log`; Open on GitHub opens a prefilled issue page
  (do not press Create); the Microphone settings button opens that pane; `/api/events` stays open with
  keepalives; a reply arrives with the window closed (core tick and events unaffected).
- B7 **PACKAGED** (`pnpm package:desktop`), the paths dev never touches:
  1. The window loads from `http://127.0.0.1:4391/` (not `tauri://`, not blank); then again with 4391
     taken by another listener (a free port; `frame-src` names that port).
  2. `curl -sI -H 'Host: 127.0.0.1:<port>' http://127.0.0.1:<port>/` shows the exact index CSP,
     COOP/COEP/CORP, `no-store` and the `inbox_session` cookie; an `/assets/*` file shows the immutable
     cache; a `localhost:<port>` Host is refused.
  3. In the window `crossOriginIsolated === true`; the Dot character renders; the Grok computer viewer
     iframe loads; a Grok voice call reaches `wss://api.x.ai` (CSP `connect-src`).
  4. Report a bug and Microphone settings work from the packaged app (its own `PATH`, `/usr/bin/open`).
  5. `find Clovy.app -name agent-hub -o -name runtime -o -iname 'python3*'` is empty; Quit leaves no
     Clovy process; Restart to update still works (nothing to stop first).
  6. Bundle sizes against 0.2.8 (dmg 57 MiB at 0.2.6), and the Linux deb/AppImage from Docker launch
     and load the window (`depends` only `xdg-utils`; Microphone answers the macOS-only 400).
  Then commit, push, append the progress line, release (D18).

## Rulings (2026-12-14)

Every recommendation in section 6 is taken as written (D1 to D18). No switch for this stage
(D15): the comparison is against an installed 0.2.8, which still runs Agent Hub. The packaged
check must include the `start_packaged_hub` trap named in section 2: the packaged window must
load the core's own `dist/`, never `tauri://` with no API.
