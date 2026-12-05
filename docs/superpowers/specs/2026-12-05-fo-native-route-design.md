# Fo through your Fo account

## Why

Fo reaches Clovy only through iMessage today: one thread, read from
`chat.db` with Full Disk Access, sent with AppleScript. Fo itself keeps
many chats, streams its replies, and attaches files. Clovy should offer
both: keep iMessage for people who use Fo that way, and add a native route
that signs in to the Fo account and shows every Fo chat.

## Goals

- When you add Fo, choose **Fo account** or **iMessage**. One route at a
  time, switchable from the Fo card in Settings.
- With the Fo account route, Fo is a sidebar group like Dot and Grok: a
  "New chat" row, then one row per Fo chat (pinned first, then recent).
- Replies show while Fo is still writing them.

## Non-goals (this change)

- Attachments, voice calls, archive, rename, pin, delete, call recordings,
  page and file cards, input requests (`wait_for_user_input`). The API has
  them; they come later.
- Older pages of recents beyond the first 30.

## Approaches

1. **Agent Hub talks to Wajo; the frontend renders (picked).** Tokens stay
   in the local service and the Keychain, like Slack's. The frontend reuses
   the agent and family machinery already used for Grok bots.
2. Frontend talks to Wajo directly. Puts bearer tokens in the web view
   and needs CSP holes for `*.wajo.ai`. Rejected.
3. Rust shell talks to Wajo. Splits connector logic away from every other
   connector, which all live in Agent Hub. Rejected.

## Design

**Sign-in.** `open_fo_login` (Tauri) asks Agent Hub
(`POST /api/fo/native/start`, native key) for a login URL. Agent Hub makes
the PKCE verifier and keeps it. The window opens
`login.wajo.ai/?return_to=wajo://auth&code_challenge=…`. Its navigation
handler catches `wajo://auth?code=…`, stops that navigation, and posts the
callback to `POST /api/fo/native/finish`. Agent Hub redeems it at
`/auth/native-redeem`, stores the session in Keychain
(`com.clovy.fo.wajo`), and switches the route to the account.

**Agent Hub (`agent-hub/wajo_fo.py`).** `WajoFo` owns the session (refresh
when under 60 s left), the route choice (`~/Library/Application
Support/Mossline/fo/route.json`), a 20 s cache of recents, new chats not yet
in recents, and one background run per chat that reads the `:run` NDJSON
stream into a live reply. `/api/status` gains
`fo: {route, signedIn, account, chats: [{id, name, pinned}]}` and a status
per chat (`fo-<sessionId>`), with `responding` while a run is open.
Messages use the existing `/api/messages/<id>` route. New:
`POST /api/fo/route`, `POST /api/fo/signout`, `POST /api/fo/chats`.

**Frontend.** `fo-<sessionId>` is an agent id with family `fo`. When the
route is the account and you are signed in, the sidebar drops the iMessage
`fo` row and shows the `Fo` group, always grouped (even with one chat), with
"New chat" first. While any chat is responding, Clovy rechecks every second,
as it already does while a Dot links. Settings gets a Fo card: the route
choice, sign in, sign out.

## Calls left to the builder

- History shows user and assistant text only, with Wajo's injected system
  prefixes and attachment notes removed (as Fo's own apps do).
- A chat Fo names later keeps "New chat" until recents returns it.
- The redirect to `wajo://` must reach the window's navigation handler;
  check with a real sign-in.
