# Dot sign-in with ChatGPT or the account on this Mac: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Link a Dot either from the ChatGPT/Codex sign-in already on this Mac or with Codex device-code sign-in, and keep it linked by re-linking before the OAuth token expires.

**Architecture:** A new `agent-hub/dot_signin.py` gets an OAuth access token (device code, refresh, or `~/.codex/auth.json`), turns it into a chatgpt.com website session with `/api/auth/link-session`, and hands that session to a new `DotMatrix.sign_in()` that runs the bridge's existing cookie sign-in steps. Agent Hub exposes native routes for it; the Tauri shell forwards them; `DotAccounts.tsx` shows the two options plus today's window as a fallback.

**Tech Stack:** Python 3 stdlib (Agent Hub, `unittest`), Rust/Tauri 2 (`desktop/`), React + TypeScript (`src/mossline`), vitest.

**Spec:** `docs/superpowers/specs/2026-12-06-dot-chatgpt-sign-in-design.md`

## Global Constraints

- Codex client id `app_EMoamEEZ73f0CkXaXp7hrann`; issuer `https://auth.openai.com`; device page `https://auth.openai.com/codex/device`; device redirect `https://auth.openai.com/deviceauth/callback`.
- Device endpoints: `POST /api/accounts/deviceauth/usercode` `{client_id}`, `POST /api/accounts/deviceauth/token` `{device_auth_id, user_code}` (403/404 = still waiting), `POST /oauth/token` form `grant_type=authorization_code, code, redirect_uri, client_id, code_verifier`; refresh with form `grant_type=refresh_token, refresh_token, client_id`.
- Website session: `GET https://chatgpt.com/api/auth/session` (warm-up), `POST https://chatgpt.com/api/auth/link-session` JSON `{auth_token, expires_in}` with headers `Content-Type: application/json`, `x-i-am-a-browser: true`, `Origin: https://chatgpt.com` and a Safari user agent, then `GET /api/auth/session` → `accessToken`, `sessionToken`. Fresh cookie jar per call.
- Import offered only when `auth_mode == "chatgpt"`, `tokens.oauth_provenance.client_id` is Codex's, the access token carries account and user, and it has more than 1 day left. Never write `~/.codex/auth.json`; never refresh its token.
- Re-link when the bridge's access token has under 3 days left or the bridge login is `BAD_CREDENTIALS`/`LOGGED_OUT`; check at startup, then hourly.
- Device tokens in Keychain: `security` generic password, service `com.clovy.dot.chatgpt`, account = bridge login id, value = base64 JSON, written through `security -i` stdin (pattern of `wajo_fo.Keychain`).
- A bridge login id is `sha256(account + "\x00" + user).hexdigest()` of the token's `chatgpt_account_id` and `chatgpt_user_id` (matches `pkg/connector/login.go`).
- `dot/links.json`: `{login_id: {"source": "mac" | "device", "linkedAt": <unix seconds>}}`, written with `write_private` (0600). No tokens.
- No token, code verifier or session token in any log, error text, URL, web view or test output.
- UI copy: sentence case, no en/em dashes, design tokens and existing primitives only (`spec/*.md`).
- Do not commit until the user approves. Commit steps below stage the change and wait.

## Review Focus

1. **Today's window left open.** `begin_login` was called (window open or abandoned) and a re-link fires: re-link must skip, not steal the bridge's login slot; an abandoned window older than 15 minutes must not block forever. Test in Task 3.
2. **`auth.json` switched to another account** since import. Re-link must not put that account into the linked Dot; it marks the Dot "Sign in again". Test in Task 4.
3. **Refresh token rotated by OpenAI and the Keychain save fails.** The new tokens are used for this re-link; the account is flagged if the save still fails at the next due time. Test in Task 4.
4. **Device sign-in started twice** (double click, or Settings reopened). The second start cancels the first poll; only one poll thread runs. Test in Task 4.
5. **Account removed in Settings.** Its `links.json` record and Keychain item go too, so the timer never re-links a removed account. Test in Task 3.

---

### Task 1: OAuth, website session and local-account helpers

**Files:**
- Create: `agent-hub/dot_signin.py`
- Test: `agent-hub/test_dot_signin.py`
- Modify: `package.json` (`test:agent-hub` gains `test_dot_signin`)

**Interfaces:**
- Consumes: `dot_chatgpt.identity(token) -> {'account','user','account_user','expires'} | None`.
- Produces:
  - `class SignInError(Exception)` (message is user-facing); `class Revoked(SignInError)`.
  - `login_id(access_token: str) -> str | None`
  - `class CodexOAuth(opener=None, clock=time.time)`: `device_start() -> dict` (`user_code`, `device_auth_id`, `interval`); `device_poll(device_auth_id, user_code) -> dict | None` (grant with `authorization_code`, `code_verifier`, or `None` while waiting); `exchange(grant) -> dict` (tokens: `access_token`, `refresh_token`, `id_token`); `refresh(refresh_token) -> dict`.
  - `website_session(access_token: str, opener_factory=None) -> dict` (`access_token`, `session_token`).
  - `read_local(path=Path.home()/'.codex/auth.json', clock=time.time) -> dict | None` (`access_token`, `email`, `login_id`, `expires`).
  - `class Vault(run=subprocess.run)`: `load(login_id) -> dict | None`, `save(login_id, tokens) -> None` (raises `SignInError`), `clear(login_id) -> None`.

- [ ] **Step 1: Write failing tests** in `test_dot_signin.py`, reusing the `FakeChatGPT`/`Response` style of `test_dot_chatgpt.py` and its `token()` helper for JWTs:
  - `test_login_id_matches_the_bridge`: `login_id(token(account='A', user='U')) == hashlib.sha256(b'A\x00U').hexdigest()`; `login_id('junk') is None`.
  - `test_device_flow_posts_codex_client_and_exchanges`: usercode body `== {'client_id': 'app_EMoamEEZ73f0CkXaXp7hrann'}`; poll returning 403 gives `None`; 200 gives the grant; `exchange` sends form with `redirect_uri=https://auth.openai.com/deviceauth/callback` and `code_verifier`.
  - `test_refresh_invalid_grant_is_revoked`: 400 `{"error": "invalid_grant"}` raises `Revoked`; 503 raises `SignInError` that is not `Revoked`.
  - `test_website_session_links_and_reads_session`: rules for GET session, POST link-session, GET session; asserts link-session JSON `auth_token` is the token and `expires_in > 0`, headers include `x-i-am-a-browser: true` and `Origin: https://chatgpt.com`; returns both tokens.
  - `test_website_session_refuses_another_account`: session answers with a token of another user → `SignInError('ChatGPT did not accept this sign-in. Try Sign in another way.')`.
  - `test_read_local_rules`: temp `auth.json` variants: good one returns `email` and `login_id`; `auth_mode='apikey'`, other `client_id`, token with 12 hours left, missing file, bad JSON each return `None`.
  - `test_vault_uses_stdin_and_per_account_items`: fake `run` records calls; `save` passes `-s com.clovy.dot.chatgpt` and `-a <login_id>` inside `input=`, never in argv; `load` decodes base64 JSON; failed save raises `SignInError`.
  - `test_no_token_in_error_text`: every `SignInError` raised in these tests has no substring of any token used.

- [ ] **Step 2: Run** `cd agent-hub && python3 -m unittest test_dot_signin -v`. Expected: FAIL (`ModuleNotFoundError: dot_signin`).

- [ ] **Step 3: Implement `dot_signin.py`** with the constants from Global Constraints. Openers built like `dot_chatgpt` (`ProxyHandler(getproxies_environment())`, `NoRedirect`); `website_session` builds its own opener per call with a fresh `http.cookiejar.CookieJar`. `expires_in` = seconds left on the access token. Error texts: device start refused → `SignInError('Turn on device code sign-in for Codex in ChatGPT security settings, or sign in another way.')`; transport/other → `SignInError('Could not reach ChatGPT. Check the connection and try again.')`.

- [ ] **Step 4: Run** the same command. Expected: all pass. Then `pnpm test:agent-hub`. Expected: no new failures.

- [ ] **Step 5: Stage** `git add agent-hub/dot_signin.py agent-hub/test_dot_signin.py package.json` (commit waits for the user).

### Task 2: Links record

**Files:**
- Modify: `agent-hub/dot_signin.py`
- Test: `agent-hub/test_dot_signin.py`

**Interfaces:**
- Consumes: `dot_matrix.write_private(path, data)`.
- Produces: `class Links(path: Path)`: `get(login_id) -> dict | None`, `put(login_id, source: str) -> None`, `remove(login_id) -> None`, `all() -> dict`.

- [ ] **Step 1: Write failing tests**: `test_links_round_trip_and_mode` (put then `all() == {id: {'source': 'device', 'linkedAt': <int>}}`, file mode `0o600`, no key named like a token); `test_links_tolerates_missing_or_bad_file` (`all() == {}`).
- [ ] **Step 2: Run** `python3 -m unittest test_dot_signin -v`. Expected: the two new tests FAIL.
- [ ] **Step 3: Implement `Links`** with a `threading.Lock`; source must be `"mac"` or `"device"` (else `ValueError`).
- [ ] **Step 4: Run** again. Expected: PASS.
- [ ] **Step 5: Stage** the two files.

### Task 3: `DotMatrix.sign_in` and removal cleanup

**Files:**
- Modify: `agent-hub/dot_matrix.py` (`begin_login`, `finish_login`, `remove_account`, `refresh_accounts`, new `sign_in`)
- Test: `agent-hub/test_inbox_server.py` (existing Dot tests live here)

**Interfaces:**
- Consumes: `dot_signin.login_id`, `Links`, `Vault`.
- Produces:
  - `DotMatrix.sign_in(access: str, session: str) -> dict`: `{'loginId': str, 'added': bool}` (`added` = login id was not among the bridge's logins before).
  - `DotMatrix.window_open() -> bool`: `begin_login` ran under 15 minutes ago and its login was not finished.
  - `DotMatrix.attention: dict[str, str]` (login id → detail text) and `DotMatrix.on_removed: Callable[[str], None]` (login id), default no-op.

- [ ] **Step 1: Write failing tests** with a fake `provision`:
  - `test_sign_in_runs_its_own_bridge_steps`: `sign_in` calls `/login/start/cookies` then `/login/step/<id>/chatgpt-dots.cookies/cookies` with both tokens, returns `{'loginId': login_id(access), 'added': True}`, and leaves `self.login` as it was.
  - `test_sign_in_refuses_while_the_window_is_open`: after `begin_login`, `sign_in` raises `DotError('Finish or close the ChatGPT sign-in window first.')`; with the clock 16 minutes later it proceeds.
  - `test_remove_account_calls_on_removed`: removing a route calls `on_removed` with that login id.
  - `test_attention_detail_is_shown_on_a_connected_account`: with `attention[login] = 'Sign in again soon. Clovy could not renew this ChatGPT sign-in.'`, `refresh_accounts` returns that detail with `ready` still `True`.
- [ ] **Step 2: Run** `python3 -m unittest test_inbox_server -v -k sign_in -k remove_account -k attention`. Expected: FAIL.
- [ ] **Step 3: Implement.** Move the body of `finish_login`'s bridge step into `_complete(login, access, session)` used by both. `sign_in` holds `login_lock` across start and finish, records `begin_login`'s time in `self.login_started` (cleared by `finish_login`), and calls `watch_for_invite()` on success. `remove_account` computes the login id it removes and calls `self.on_removed(account)`.
- [ ] **Step 4: Run** `pnpm test:agent-hub`. Expected: PASS, no regressions in existing Dot tests.
- [ ] **Step 5: Stage** `agent-hub/dot_matrix.py agent-hub/test_inbox_server.py`.

### Task 4: `DotSignIn`: import, device sign-in, re-link

**Files:**
- Modify: `agent-hub/dot_signin.py`
- Test: `agent-hub/test_dot_signin.py`

**Interfaces:**
- Consumes: Tasks 1 to 3; `DotChatGPT(database, owner)._credentials(login_id) -> dict` for the bridge's current token; `DotMatrix.provision('/whoami')['logins']` for login states.
- Produces: `class DotSignIn(matrix, *, oauth=None, vault=None, links=None, local=read_local, website=website_session, open_url=None, clock=time.time, sleep=time.sleep)` with:
  - `local() -> dict`: `{'email': str, 'linked': bool}` or `{}`.
  - `import_local() -> dict`: result of `matrix.sign_in` plus `links.put(id, 'mac')`.
  - `device_start() -> dict`: `{'code': str, 'url': 'https://auth.openai.com/codex/device'}`; opens the page with `open_url` (default runs `['/usr/bin/open', DEVICE_PAGE]`); starts one poll thread, cancelling any earlier one.
  - `device_status() -> dict`: `{'state': 'idle' | 'pending' | 'linked' | 'expired' | 'failed', 'code'?: str, 'detail'?: str, 'added'?: bool}`.
  - `device_cancel() -> dict`: `{'state': 'idle'}`.
  - `relink_due() -> None` (one pass over `links.all()`), `relink(login_id) -> None`, `run(stop: threading.Event) -> None` (waits for `matrix.token`, one pass, then every 3600 s), `forget(login_id) -> None` (wired to `matrix.on_removed`: removes the link and Keychain item).

- [ ] **Step 1: Write failing tests** with fakes for oauth, vault, local, website and matrix:
  - `test_local_offers_only_unlinked_accounts`: returns email when the login id is not in the bridge logins; `linked: True` when it is; `{}` when `local` returns `None`.
  - `test_import_signs_in_and_records_mac`: `matrix.sign_in` gets the website session tokens; `links.get(id)['source'] == 'mac'`; oauth `refresh` never called.
  - `test_device_flow_end_to_end`: start returns the code and calls `open_url` once; status `pending` until the fake poll grants; then `linked`, Keychain saved, `links` source `device`.
  - `test_second_device_start_cancels_the_first` (Review Focus 4).
  - `test_device_expires_after_fifteen_minutes`: clock past 900 s → `expired`.
  - `test_relink_device_refreshes_saves_then_signs_in`: bridge token with 2 days left → refresh, `vault.save` before `matrix.sign_in`.
  - `test_relink_skips_fresh_tokens`: 5 days left, bridge state fine → nothing called.
  - `test_relink_mac_rereads_and_never_refreshes`: newer same-account token in `auth.json` → signs in; oauth untouched.
  - `test_relink_mac_other_account_needs_sign_in` (Review Focus 2): `auth.json` now another user → no `sign_in`, `matrix.attention[id]` set.
  - `test_relink_invalid_grant_needs_sign_in`: `Revoked` → attention set, no retry scheduled.
  - `test_relink_transient_failure_backs_off`: `SignInError` → retried no sooner than 5 minutes, doubling to at most 1 hour; attention set only when the token has under 1 day left.
  - `test_relink_keychain_save_failure_still_links` (Review Focus 3): save raises → `sign_in` still called with the new tokens; next pass retries the save; attention set if it still fails when due.
  - `test_relink_waits_while_window_open` (Review Focus 1): `matrix.window_open()` true → nothing called.
  - `test_relink_refuses_a_different_account`: refreshed token's login id differs → no `sign_in`, attention set.
  - `test_forget_clears_link_and_keychain` (Review Focus 5).
- [ ] **Step 2: Run** `python3 -m unittest test_dot_signin -v`. Expected: new tests FAIL.
- [ ] **Step 3: Implement `DotSignIn`.** All state behind one `threading.Lock`; the device poll thread sleeps `interval` seconds between polls and takes no matrix lock until tokens arrive. Attention text: `'Sign in again soon. Clovy could not renew this ChatGPT sign-in.'`. Clear `attention[id]` after a successful re-link.
- [ ] **Step 4: Run** `pnpm test:agent-hub`. Expected: PASS.
- [ ] **Step 5: Stage** the two files.

### Task 5: Agent Hub routes and startup

**Files:**
- Modify: `agent-hub/inbox_server.py` (native route block near `/api/dot/native/start`, `Inbox.__init__`, `main()` near `dot = DotMatrix()`)
- Test: `agent-hub/test_inbox_server.py`

**Interfaces:**
- Consumes: `DotSignIn` (Task 4).
- Produces: native routes (POST, `X-Mossline-Native` required): `/api/dot/native/local`, `/api/dot/native/import`, `/api/dot/native/device/start`, `/api/dot/native/device/status`, `/api/dot/native/device/cancel`, each answering the matching `DotSignIn` method's dict as JSON. `Inbox(..., dot_signin=None)`.

- [ ] **Step 1: Write failing tests** in the style of `test_dot_native_route_requires_the_process_secret`: each new path returns 403 with a wrong key and never calls the mock; with the right key it calls the mapped method and replies with its result. `import` and `device/status` also clear `inbox.status_cache` after a `linked` result.
- [ ] **Step 2: Run** `python3 -m unittest test_inbox_server -v -k native`. Expected: FAIL.
- [ ] **Step 3: Implement.** Extend the existing native-route branch; map `SignInError`/`DotError` to `InboxError(str(error), 400)`. In `main()`, build `DotSignIn(dot)`, set `dot.on_removed = signin.forget`, start `threading.Thread(target=signin.run, args=(stop_event,), daemon=True)` right after `dot.start()`.
- [ ] **Step 4: Run** `pnpm test:agent-hub`. Expected: PASS.
- [ ] **Step 5: Stage** `agent-hub/inbox_server.py agent-hub/test_inbox_server.py`.

### Task 6: Tauri commands

**Files:**
- Modify: `desktop/src/main.rs` (new commands beside `open_dot_login`; `generate_handler!` list), `desktop/capabilities/main.json` if commands need listing there.

**Interfaces:**
- Consumes: `hub_request(service, endpoint, body, name, fallback) -> Result<String, String>` (posts to `/api/{service}/native/{endpoint}`).
- Produces: `dot_local_account() -> String`, `dot_import() -> String`, `dot_device_start() -> String`, `dot_device_status() -> String`, `dot_device_cancel() -> String`: each `async`, main window only (else `Err("Start Dot sign-in from Clovy Settings.")`), returns Agent Hub's JSON text.

- [ ] **Step 1: Implement** the five commands with `hub_request("dot", "<endpoint>", "{}".into(), "Dot", "<fallback>")`, endpoints `local`, `import`, `device/start`, `device/status`, `device/cancel`. Register them in `generate_handler!`.
- [ ] **Step 2: Run** `cd desktop && cargo clippy --all-targets -- -D warnings` and `cargo fmt --check`. Expected: clean.
- [ ] **Step 3: Stage** the changed files.

### Task 7: Settings UI

**Files:**
- Modify: `src/mossline/DotAccounts.tsx`, `src/mossline/mossline.css`
- Create: `src/mossline/dotSignIn.ts` (typed wrappers and pure copy helpers)
- Test: `src/test/dot-sign-in.test.ts`

**Interfaces:**
- Consumes: Task 6 commands via `invoke<string>` and `JSON.parse`.
- Produces: `type DeviceStatus = { state: "idle" | "pending" | "linked" | "expired" | "failed"; code?: string; detail?: string; added?: boolean }`; `localAccount(): Promise<{ email?: string; linked?: boolean }>`; `importLocal(): Promise<{ added: boolean }>`; `startDevice(): Promise<{ code: string; url: string }>`; `deviceStatus(): Promise<DeviceStatus>`; `cancelDevice(): Promise<void>`; `deviceLine(status: DeviceStatus): string`.

- [ ] **Step 1: Write failing tests** for `deviceLine`: `pending` → `"Enter this code on the OpenAI page. Waiting for you to approve."`; `expired` → `"The code expired. Start again."`; `failed` → its `detail`; `linked` with `added` → `"That was a different ChatGPT account, so Clovy added it as a new account."`.
- [ ] **Step 2: Run** `pnpm test src/test/dot-sign-in.test.ts`. Expected: FAIL.
- [ ] **Step 3: Implement** `dotSignIn.ts`, then the UI in `DotAccounts.tsx`: under the account list, the add area shows **Use ChatGPT on this Mac** (only when `localAccount()` gives an unlinked email, detail = the email), **Sign in with ChatGPT** (detail "Opens OpenAI in your browser"), and a small **Sign in another way** text button calling today's `open_dot_login`. While a device sign-in is pending, the row shows the code, a copy button, "Open the page again" and Cancel, and polls `deviceStatus()` every 2 s until not pending, then `recheck()`. "Sign in again" on a signed-out row expands the same three options. Icons from `central-icons` only; sizes and colours from tokens.
- [ ] **Step 4: Run** `pnpm test src/test/dot-sign-in.test.ts`, `pnpm typecheck`, `pnpm check`. Expected: PASS and clean.
- [ ] **Step 5: Stage** the four files.

### Task 8: Check it in the running app

**Files:** none (evidence only).

- [ ] **Step 1: Ask the user before restarting Clovy** (restarting needs their OK). Then restart with `pnpm tauri:dev`.
- [ ] **Step 2: Import.** In Settings, Dot: "Use ChatGPT on this Mac" shows the account's email. Clicking links it (or reports it is already linked). Confirm `dot/links.json` has a `mac` record and `~/.codex/auth.json` is unchanged (`stat` mtime before and after).
- [ ] **Step 3: Device sign-in.** The user approves a code; the row turns linked; the Dot appears.
- [ ] **Step 4: Re-link.** With a test hook or by calling `relink(login_id)` from a Python shell against the running data, confirm a re-link keeps the same room and route.
- [ ] **Step 5: Fallback.** "Sign in another way" still opens today's window.
- [ ] **Step 6: Screenshots** of the two options and the pending code row, light and dark, for the PR.
