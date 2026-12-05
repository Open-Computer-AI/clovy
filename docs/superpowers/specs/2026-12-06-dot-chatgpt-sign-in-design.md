# Linking a Dot with ChatGPT sign-in or the account on this Mac

## Why

Linking a Dot today opens `chatgpt.com/auth/login` inside Clovy, and
`dot-login.js` reads the website's session out of the page. That means
signing in again even when the ChatGPT app or Codex on this Mac is already
signed in to the same account, and it depends on how the website stores its
session.

Clovy should link a Dot the way good desktop apps do: either **use the
ChatGPT account already on this Mac** with one click, or **sign in with
ChatGPT** on OpenAI's own page with a short code. Both should feel the same
in Settings now and in onboarding later, where connecting accounts has to be
seamless.

## Goals

- Two main ways to link a Dot, in this order:
  1. **Use ChatGPT on this Mac.** Shown only when this Mac has a ChatGPT/Codex
     sign-in Clovy can use. One click, no new sign-in.
  2. **Sign in with ChatGPT.** OAuth device-code sign-in
     (`auth.openai.com/codex/device`), the same flow as
     `codex login --device-auth`.
- Today's sign-in window stays, as a quieter fallback ("Sign in another
  way"), until it is removed in a later change.
- Once linked, a Dot stays linked with nothing for the user to do, past the
  10-day life of an OAuth access token.
- The same component serves Settings and, later, onboarding.

## Non-goals

- Grok import. Same idea, its own design, next.
- Onboarding itself. This change makes the component onboarding will reuse;
  the onboarding flow is still being planned.
- Removing today's sign-in window.
- Agent Hub taking over Dot chat from the bridge. The plain Beeper
  `chatgpt-dots` bridge keeps doing chat.
- Reading a sign-in the ChatGPT app keeps only in the Keychain (Codex's
  `secret_auth_storage`). Import reads `~/.codex/auth.json` only.

## Anti-goals

- Logging the ChatGPT app or Codex out. Clovy never renews an imported
  sign-in, never writes `~/.codex/auth.json`, and never touches its lock
  files.
- Putting a token in the web view, a URL, a log line or an error message.
- Silently linking a different account into an existing Dot.

## What we tested (2026-12-05/06)

With a device-code sign-in under Codex's public client id
(`app_EMoamEEZ73f0CkXaXp7hrann`), scopes `openid profile email
offline_access`:

- Agent Hub's own `dot_chatgpt.py` worked with the OAuth access token on
  every Dot route: profile, room checks, history, call start and hang-up,
  and Dot's screen (`realtime/cua`). Call attach returned 502 for this token
  and for the bridge's token alike, because the test never connected media.
- `POST chatgpt.com/api/auth/link-session` with `{auth_token, expires_in}`
  (what the ChatGPT desktop app does) made a website session from the OAuth
  token: a 90-day `__Secure-next-auth.session-token` cookie, and
  `/api/auth/session` returned `accessToken` (the OAuth token itself) and
  `sessionToken`. Python `urllib` with a browser user agent,
  `Origin: https://chatgpt.com` and `x-i-am-a-browser: true` worked.
- The stock bridge's own client (`chatgpt.New`, `Discover`, `Refresh`) took
  that session: it found the Dot and renewed twice. Each renewal rotated the
  session token but **returned the same OAuth access token**. `expires_in`
  made no visible difference.
- So the session's working life is the OAuth access token's (about 10 days).
  What happens at expiry is untested; we assume the bridge signs out.
- The bridge keeps a repeat sign-in of the same account in place: the login
  id comes from the account, and rooms, pending sends and card answers carry
  over (`GetExistingUserLoginByID` in `pkg/connector/login.go`).

## Approaches

1. **Mint a website session from the OAuth token, sign the bridge in with
   it, and re-link before the token expires (picked).** Small, uses only
   behaviour tested above, keeps the plain bridge and every Agent Hub route
   as they are.
2. **Agent Hub takes over Dot chat from the bridge** (sending, receiving,
   live updates over OAuth). Cleaner long term, but rebuilds what the bridge
   does well today. Rejected for now.
3. **Assume the website mints a fresh token at day 10.** Nothing to build,
   but untested; if wrong, every Dot drops after 10 days. Rejected; we will
   check it on the kept test session and may relax re-linking later.

## Design

### The pieces

- **`agent-hub/dot_signin.py` (new).** Codex OAuth for Dots: device-code
  sign-in, refresh, reading `~/.codex/auth.json`, making a website session
  with `link-session`, and the re-link timer. No Matrix or bridge code.
- **`agent-hub/dot_matrix.py`.** Gets one entry point that takes a website
  session `{access_token, session_token}` and runs the existing bridge
  sign-in steps (`/login/start/cookies`, then the cookies step), the same as
  `finish_login` today. The device-code, import and re-link paths all end
  there.
- **`agent-hub/inbox_server.py`.** New native routes behind the
  `X-Mossline-Native` key, like `/api/dot/native/start|finish`.
- **`desktop/src/main.rs`.** New Tauri commands that forward to those routes
  from the main window only, like `open_dot_login`.
- **`src/mossline/DotAccounts.tsx`.** The two main options plus the
  fallback.

### Use ChatGPT on this Mac (import)

1. Settings asks `dot_local_account` (Tauri), which asks Agent Hub
   `POST /api/dot/native/local`.
2. Agent Hub reads `~/.codex/auth.json`. It offers the account only if:
   `auth_mode` is ChatGPT, `tokens.oauth_provenance.client_id` is Codex's,
   the access token carries a ChatGPT account and user, and it has more than
   one day left. It returns only the email (from the ID token) and whether
   that account is already linked. Never a token.
3. The user clicks **Use ChatGPT on this Mac**. `dot_import` (Tauri) to
   `POST /api/dot/native/import`. Agent Hub reads the file again, makes a
   website session from the access token and signs the bridge in.
4. Agent Hub remembers for that account: `source: "mac"`. It keeps nothing
   from `auth.json`.

### Sign in with ChatGPT (device code)

1. **Sign in with ChatGPT** calls `dot_device_start` (Tauri) to
   `POST /api/dot/native/device/start`. Agent Hub calls
   `POST auth.openai.com/api/accounts/deviceauth/usercode` with Codex's
   client id. It returns the user code and `https://auth.openai.com/codex/device`.
2. Clovy opens that page in the default browser and shows the code in the
   row, with a copy button and "Waiting for you to approve…".
3. Agent Hub polls `/api/accounts/deviceauth/token` at the interval given,
   up to 15 minutes, then exchanges the code at `/oauth/token`
   (`redirect_uri https://auth.openai.com/deviceauth/callback`).
4. Agent Hub stores the tokens in the Keychain (account `clovy`, service
   `com.clovy.dot.chatgpt`, one item per ChatGPT account id), using the same
   `security` pattern as `wajo_fo.py`. Then it makes a website session and
   signs the bridge in. `source: "device"`.
5. Settings watches `GET /api/dot/native/device/status` (pending, linked,
   expired, failed with a reason) and can cancel.

### Staying linked (re-link)

Agent Hub checks each linked account every hour. It re-links when the
bridge's access token has under 3 days left, or when the bridge reports the
login as signed out.

- `source: "device"`: refresh at `/oauth/token` with the stored refresh
  token (save the rotated one first), make a website session, sign the
  bridge in again for the same account.
- `source: "mac"`: read `~/.codex/auth.json` again. If it holds the same
  account with a newer access token that has over a day left, re-link with
  it. Otherwise mark the account "Sign in again" with the two options.
  Never refresh it.
- Before signing the bridge in again, the new token's account and user must
  match the linked one. A different account is never put into an existing
  Dot.
- Re-link failures are retried with backoff and shown as the account's
  status only when the token is within a day of expiry.

### Records and identity (my call)

- An account is its ChatGPT account id, read from an access token with the
  existing `identity()` in `dot_chatgpt.py`. The bridge's login id is
  derived from the same account (`login.go`), so the two always agree.
- Agent Hub keeps `dot/links.json` in its data folder (owner-only), keyed by
  the bridge login id, which is `sha256(account + "\x00" + user)` of the
  token's ChatGPT account and user (`login.go`):
  `{login_id: {source: "mac" | "device", linkedAt}}`. No tokens in it.
  "Already linked" and the same-account check both use that id, so they
  match exactly what the bridge considers the same sign-in.
- The expiry that drives re-linking is the `exp` of the access token the
  bridge actually holds, read from `bridge.db` read-only, as
  `dot_chatgpt._credentials` does today.

### Accounts linked through today's window (my call)

They have no record in `links.json` and are left alone. Their website
session is a real one, and the bridge renews it the way it does today.
Re-linking only ever acts on accounts with a record.

### One sign-in at a time (my call)

- All bridge sign-ins go through `login_lock`. The new entry point runs its
  own `start` and `finish` pair while holding the lock, so a re-link,
  an import and a finished device sign-in can never share a login slot.
- Device sign-in waits for approval without holding the lock. It takes the
  lock only after OpenAI returns tokens.
- While today's window has a sign-in open (`self.login` set by
  `begin_login`), re-links skip that round and try again next hour. Import
  and device sign-in tell the user to finish or close the window first.

### A different account (my call, same as today)

Today's window already adds any other account as a new Dot. The new routes
do the same: finishing "Sign in again" on account A as account B adds B as
a new account and says so ("That was a different ChatGPT account, so Clovy
added it as Account N"). Account A stays signed out with its options. Only
the automatic re-link refuses a different account.

### When Clovy was closed (my call)

Agent Hub runs a catch-up check at startup, then hourly. If a token has
already expired: a device account refreshes as usual; a Mac account reads
`auth.json` again and, if that is stale too, shows "Sign in again".

### Refresh failures (my call)

- `invalid_grant` (refresh token rotated or revoked): straight to "Sign in
  again"; no retry.
- Network errors, 429 and 5xx: retry with backoff.
- The rotated refresh token is saved to the Keychain before the new tokens
  are used. If the save fails, Agent Hub still finishes this re-link with
  the new tokens in memory, keeps retrying the save, and marks the account
  "Sign in again" if it can't save before the next re-link is due.

### Settings

```
Link a Dot
  (•) Use ChatGPT on this Mac        name@example.com
  (+) Sign in with ChatGPT           Opens OpenAI in your browser
      Sign in another way            (today's window, small text link)
```

- The import row appears only when `local` offers an account that is not
  already linked. Otherwise the two remaining options show.
- During device sign-in the row turns into: the code, a copy button, "Open
  the page again", Cancel.
- "Sign in again" on a signed-out account offers the same options.
- Copy follows the repo specs: sentence case, no dashes, tokens and
  primitives from the design system.

### Errors

- Device code turned off for the account (OpenAI returns an error at
  `usercode`): "Turn on device code sign-in for Codex in ChatGPT security
  settings, or sign in another way."
- `link-session` refused or Cloudflare blocks it: "ChatGPT did not accept
  this sign-in. Try Sign in another way."
- Import file missing, unreadable or for another client: the option is not
  shown.

## Constraints

- Tokens never leave Agent Hub, the Keychain, `bridge.db` and the bridge.
- Codex's sign-in endpoints and `link-session` are not public contracts. The
  fallback window stays until these have run in the wild for a while.
- Clovy reuses Codex's public client id, as Hermes, OpenCode and OpenClaw do.

## Left to the builder

- Exact module split inside `dot_signin.py`, polling and backoff numbers
  within the bounds above, and test layout (fake opener, temp `auth.json`,
  fake Keychain), following `test_dot_chatgpt.py`.
- Whether `link-session` reuses one cookie jar per call or a fresh one
  (fresh is simplest).
