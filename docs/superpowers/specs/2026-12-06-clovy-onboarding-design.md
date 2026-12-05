# Clovy onboarding: connect your agents

Status: draft for approval, 2026-12-06. Branch `fo-native-route`.

## Intent

Clovy (the app name for now) puts several agents in one inbox: Fo, Dot,
Grok Bot, Instinct and Boardy. A new person today lands in the inbox with
everything saying "Connect" and has to find each agent's setup in Settings.
Onboarding should get them from a fresh install to an inbox with the agents
they actually use, in a minute or two, without a terminal and without
reading docs.

The product is "your agents in one place", so onboarding leads with the
agents themselves: their faces first, then one list where each agent
connects through its own route.

## Goals

- First launch shows a welcome with the agents' faces, then "Your agents".
- One list of all five agents. The person taps only the ones they use, in
  any order. Each row opens that agent's routes inline.
- Anything already on this Mac is found first and offered as one tap
  ("Use ChatGPT on this Mac", "Use the Grok login on this Mac").
- macOS permissions are asked only when a picked route needs them, at the
  moment it needs them.
- Ends on "Your inbox is ready" with the connected agents' faces, then the
  inbox opens.
- Onboarding and Settings share one connect flow per agent: the same
  components, not a second copy.

## Non-goals

- The spin-to-reveal animation. Parked until its licence is settled; the
  welcome is built so a spin can wrap it later without changing the steps.
- Muse. It does not exist in the app yet.
- Choosing individual chats during onboarding (see Decisions).
- Renaming the app. "Clovy" stays.
- The original Clovy wizard (`src/components/onboarding/`) and its
  OpenSoftware sign-in, telemetry, area and mood steps. Mossline does not
  use them and this design does not change them.

## Anti-goals (a failure even if it works)

- A step for an agent the person does not use.
- A permission prompt the person cannot connect to something they just
  picked, or one asked "just in case".
- A second, drifting copy of the Dot, Grok or Fo sign-in UI.
- Any token, cookie or chat text read, shown or logged by the "found on
  this Mac" checks. They look at names and existence only.
- Blocking someone who already uses the app behind a wizard.

## Constraints

- Repo specs apply: sentence case, no ALL CAPS, no en or em dashes in
  user-facing copy, design tokens, `--fs-*` type scale, font weights 400
  and `var(--fw-medium)`, central-icons only, `--control-*` heights.
- Reuse `StepCard`, `StepActions` and the `onboarding-progress` bar from
  `src/components/onboarding/StepChrome.tsx`, as Settings' `Setup` does.
- Agent Hub POST routes need the `inbox_session` cookie and an allowed
  Origin, as today.
- Keychain rules from earlier work stand: never refresh an imported token,
  never write another tool's credential files.
- Every animation honours `prefers-reduced-motion`.

## Approaches considered

1. **Wizard, one agent per screen** (Fo, then Dot, then Grok...). Clear,
   but the person sits through screens for agents they do not use.
2. **One list, tap what you use** (picked). Each row expands to its routes
   inline; found agents are one tap. Reuses the Settings rows.
3. **No onboarding, better empty inbox.** Cheapest, but leaves the
   per-agent routes hard to discover, which is the actual problem.

The person picked approach 2 and the "faces are the reveal" welcome
(the welcome's faces become the rows of the list).

## The flow

```
Welcome  ->  Your agents  ->  Your inbox is ready  ->  inbox
 faces       one list, rows    connected faces
             expand to routes
```

Progress bar: two segments (Your agents, Ready). The welcome has no bar.
Back works on every screen after the welcome. "Skip for now" is always
available on Your agents and leads to the ready screen with copy for
"You can connect agents anytime".

### 1. Welcome

- The five agent faces arrive one by one (scale and fade, about 120 ms
  apart; reduced motion shows them at once).
- "Welcome to Clovy" / "All your agents in one inbox. Connect the ones you
  use." / button "Get started".
- Faces: the sidebar's own `Avatar` (in `src/mossline/App.tsx`), so Grok
  shows its live avatar and Dot its character when known, and the others
  fall back to `/agent-icons/<id>.png` exactly as the sidebar does.
  `Avatar` moves to its own file if onboarding needs to import it.

### 2. Your agents

Title "Your agents", subtitle "Tap the ones you use. You can add the rest
from Settings."

When the screen opens it runs the found-on-this-Mac checks (below) and,
if any hit, shows one quiet note: "Found on this Mac: ChatGPT and a Grok
login." Only what was actually found is named.

Each agent is a row: face, name, one status line, and a trailing
"Connect" (or "Change" once connected). Tapping a row expands its routes;
one row open at a time. The first route is the recommended one and gets
the primary button.

| Agent | Routes, in order | What the route does |
|---|---|---|
| Fo | Fo account (recommended) · iMessage | Existing `FoAccount` flow (`open_fo_login` in the desktop app, then `/api/fo/route`) · iMessage link (below) |
| Dot | Use ChatGPT on this Mac (shown only when found) · Sign in with ChatGPT · Use chatgpt.com | Existing `DotAccounts` / `dotSignIn.ts`: `importLocal`, device code, then the website window as the last resort |
| Grok Bot | Use the Grok login on this Mac (shown only when found) · Sign in with Grok | Existing `GrokSignIn`: check, or `/api/grok/signin/start` |
| Instinct | iMessage · Slack | iMessage link (below) · Slack (below) |
| Boardy | iMessage | iMessage link (below) |

A row shows "Connected" from the same status the sidebar uses, never
from the button press alone. A failed connect keeps the row open with the
existing error copy from that flow.

**What "connected" means** (one definition, used by the rows, the "n of
5" count, the ready faces, "Open inbox" and the existing-user skip). An
agent is connected when any one of its routes is usable:

- Fo: `usingFoAccount(fo)` from `model.ts` (account route, signed in),
  or `connections.fo.ready` (iMessage chat linked). The server does not
  fold these into one flag: on the account route the `fo` status is the
  iMessage check and the chats arrive as `fo-*`.
- Dot: any `dot` or `dot-*` connection ready.
- Grok Bot: `grok` or any `grok-*` connection ready.
- Instinct: `instinct` ready (iMessage) or `useSlackInbox` status ready.
- Boardy: `boardy` ready.

Rows are connect-only. A connected row shows "Connected" with the route
in use and a "Change" that reopens the route choices. Sign-out, more
Dots, renewals and other management stay in Settings; the onboarding
row links there ("Manage in Settings") instead of embedding it. Where an
existing component bundles connect and manage (for example `FoAccount`,
`DotAccounts`), the builder adds a connect-only mode rather than
rendering the whole component.

#### The iMessage route (Fo, Instinct, Boardy)

Linking reads `~/Library/Messages/chat.db`, which needs Full Disk Access,
and today needs the agent's phone number or email (`/api/target/<agent>`,
`MacMessages.link`). So inside the expanded iMessage route:

Detection needs no new read: whenever Agent Hub runs with Messages on
this Mac, every `/api/status` already calls `MacMessages.check`, which
opens `chat.db` read-only and, without access, puts "Allow Full Disk
Access..." in the iMessage agents' status detail. The route reads that.
Full Disk Access has no macOS prompt, so nothing pops up "just in case".

1. If Messages history cannot be read, show one line, "Clovy needs Full
   Disk Access to read your Messages chats with <agent>.", with
   "Open System Settings" (opens Privacy and Security, Full Disk Access)
   and "Check again". The row rechecks when the window regains focus.
2. Once readable, show the existing contact field ("Phone number or
   email") and "Link chat". Same server call and errors as Settings.

Automation (sending through Messages) is not asked here: macOS shows its
own prompt on the first send, and `messages_mac.py` already explains a
refusal. Notifications and the microphone are not part of onboarding;
the microphone is asked at the first Grok voice call, as today.

#### The Slack route (Instinct)

Slack needs a user token, an app token and the conversation, pasted from
Slack's app pages. That is too heavy for a first-run row. Slack does not
live in Settings: it is its own sidebar view (`instinctSlack` in
`App.tsx`) whose connect form is `SlackConnect` in `SlackInbox.tsx`, with
its state in `useSlackInbox`. So the Slack route says "Set up after you
finish, takes a few minutes" and, when tapped, records the intent; the
ready screen then offers "Set up Slack", which opens the inbox on the
`instinctSlack` view. Onboarding does not embed `SlackConnect`.

### 3. Your inbox is ready

- The connected agents' faces (or all five, muted, if none).
- "Your inbox is ready" / "<n> of 5 agents connected. Add the rest from
  Settings." When none: "You can connect agents anytime" / "Open Settings
  when you are ready."
- If Slack was deferred: a secondary "Set up Slack" that opens the inbox
  on the `instinctSlack` view.
- "Open inbox" finishes onboarding and opens the first connected agent's
  chat.

## Found on this Mac (detection)

Runs once when Your agents opens, in parallel, names and existence only:

- **Dot**: `localAccount()` from `dotSignIn.ts` (the ChatGPT app's login on
  this Mac). Shows the "Use ChatGPT on this Mac" route only when it says an
  account is there and not already linked.
- **Grok**: `GET /api/grok/signin/account`, `source` of `cli` or `app`.
  For `app`, the route copy says it uses the Grok Bot app's login. If that
  login no longer works, the existing "found but no longer works" line
  applies.
- **Fo, Instinct, Boardy over iMessage**: not detected before Full Disk
  Access; no Messages access is requested just to show a note.
- **Already connected** agents (from `/api/status`) show as Connected
  with "Change", so a reinstall or replay is not a dead end.

## When onboarding shows

- Stored as `mossline:onboarding` (via `localValue`/`saveValue`) with a
  version number, starting at 1, set when "Open inbox" is pressed.
- Shows on launch when the stored version is missing or lower, in live
  mode only (never in `?preview` sample mode).
- People who already use the app are not trapped: the gate waits for the
  first `/api/status` (the inbox's existing loading state, no wizard
  flash). If it reports any agent connected (definition above),
  onboarding is marked done without showing. If Agent Hub cannot be
  reached, the gate fails open to the inbox and its existing error, and
  tries again on the next launch.
- Runs wherever the app runs. In the plain browser build (`pnpm dev`, no
  Tauri), routes that need the desktop app show the existing "Open the
  Clovy desktop app" copy from those components; the gate and tests do
  not need a separate browser path.
- Quitting midway resumes on Your agents (connections made are real
  and persist anyway).
- Settings gains "Show onboarding again", which clears the key.
- Dev: `?onboarding=1` forces it, like the original `clovyDemoStep`.

## Decisions (calls made for the person; check these)

1. **No "choose your chats" step in onboarding.** Fo account brings every
   Fo chat (pinned first) and each ChatGPT account is one Dot, as today.
   Trimming chats stays in Settings.
2. **Full Disk Access is asked inside the iMessage route**, not on a
   separate permissions screen, because linking cannot happen without it.
   This replaces the prototype's permissions step.
3. **Slack is deferred to its own sidebar view** after onboarding (see
   above).
4. **Existing users with any connected agent skip onboarding** silently;
   if Agent Hub is down at launch, the inbox opens and onboarding waits
   for the next launch.
5. **Welcome has no spin** for now; the faces animation is ours.
6. **Rows are connect-only**; managing an account stays in Settings.
7. **One definition of "connected"**: any one route usable (above).

## Left to the builder

- Component split (suggested: `src/mossline/onboarding/` with
  `Onboarding.tsx`, `Welcome.tsx`, `AgentsStep.tsx`, `ReadyStep.tsx`,
  `agentRoutes.ts`) and how the existing `FoAccount`, `DotAccounts` and
  `GrokSignIn` render inside an expanded row (props or a small "compact"
  variant). Any change to them must keep Settings working and its tests
  green.
- Exact face sizes and motion timing, within the design tokens.
- Tests: the gate (fresh, replay, existing user skip, sample mode), each
  route rendering per agent, found-on-this-Mac only naming what was
  found, Connected coming from status, and reduced motion.
