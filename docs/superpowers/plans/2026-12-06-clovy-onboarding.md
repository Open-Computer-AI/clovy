# Clovy onboarding Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** First launch of Clovy shows a welcome with the agents' faces, one "Your agents" list where each agent connects through its own route, and a "Your inbox is ready" screen, then opens the inbox.

**Architecture:** A new `src/mossline/onboarding/` folder holds pure logic (`connected.ts`, `gate.ts`) and three screens inside one `Onboarding` container. `Mossline()` in `App.tsx` renders it instead of the inbox when the gate says so. Each agent row reuses the existing connect components (`FoAccount`, `DotAccounts`, `GrokSignIn`) plus a `MessagesLink` extracted from Settings, so onboarding and Settings share one connect flow. Agent Hub gains a `needsAccess` flag on Messages statuses and one route that opens the Full Disk Access pane.

**Tech Stack:** React 19 + TypeScript, vitest + Testing Library (`src/test/`), Python `unittest` in `agent-hub/`, Tauri desktop shell.

**Spec:** `docs/superpowers/specs/2026-12-06-clovy-onboarding-design.md`

## Global Constraints

- Repo specs: sentence case, no ALL CAPS or `text-transform: uppercase`, no en or em dashes in user-facing copy, tokens from `src/styles/tokens.css`, font sizes from `--fs-*`, weights 400 and `var(--fw-medium)` only, central-icons only, control heights from `--control-*`.
- Reuse `StepCard`, `StepActions` and the `onboarding-progress` / `onboarding-progress-seg` bar from `src/components/onboarding/StepChrome.tsx`, as Settings' `Setup` does.
- Agent Hub POST routes keep the `inbox_session` cookie and allowed-Origin checks.
- "Found on this Mac" checks read names and existence only; no token, cookie or chat text is read, shown or logged.
- Every animation honours `prefers-reduced-motion`.
- Storage keys go through `localValue` / `saveValue` (`mossline:` prefix): `onboarding` (number, version) and `onboardingStep` (`"agents"` once started).
- `ONBOARDING_VERSION = 1`.
- Commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Do not commit until the person approves; the commit steps below are where commits go once they do.

## Plan rulings (where this plan narrows the spec)

- **No "Change" on connected rows.** The existing components' change flows include sign-out and multi-account management, which the spec keeps in Settings. A connected row shows "Connected · <route>" and does not expand. Changing a route happens in Settings. Cost if wrong: someone who picked the wrong route finishes onboarding first, then fixes it in Settings.
- **No separate "Use the Grok login on this Mac" button.** Agent Hub already uses an existing Grok login without a step, so such a Grok shows as Connected on arrival. A signed-out Grok expands to `GrokSignIn` as is, which already says when an old Grok Bot app login was found but no longer works.
- **Full Disk Access is detected from a new `needsAccess` status flag**, not by matching the error string.

## Review Focus

1. Agent Hub unreachable on first launch: the inbox opens with its existing error and onboarding shows next launch (gate test `failed status skips without marking done`).
2. An agent connects in the background while onboarding is on screen (for example Grok's poll turns ready): onboarding stays up and the row turns Connected (gate latch test in Task 3).
3. Fo on the account route signed in, with its `fo` status still saying the iMessage chat is not linked: counts as connected (Task 2 test `fo account signed in counts even when fo status is not ready`).
4. Someone taps "Skip for now" with nothing connected: the ready screen says "You can connect agents anytime" and "Open inbox" still marks onboarding done (Task 6 test).
5. `?preview` sample mode: onboarding never shows (gate test `sample mode never shows`).

---

### Task 1: Agent Hub: `needsAccess` and the Full Disk Access opener

**Files:**
- Modify: `agent-hub/messages_mac.py` (`MessagesError.__init__`, `open_database`)
- Modify: `agent-hub/inbox_server.py` (Messages statuses near `mac_messages.check`, new route beside the other POST routes)
- Test: `agent-hub/test_inbox_server.py`

**Interfaces:**
- Produces: status entries for `instinct`, `fo`, `boardy` carry `needsAccess: True` when Messages history cannot be opened. `POST /api/system/full-disk-access` returns `{"ok": true}` after running `open x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles`.

- [ ] **Step 1: Write the failing tests** in `test_inbox_server.py`:
  - `test_messages_without_disk_access_say_needs_access`: a `MacMessages` whose `check` raises `MessagesError(..., needs_access=True)` gives `statuses['instinct']['needsAccess'] is True` and `ready is False`.
  - `test_unlinked_messages_chat_does_not_say_needs_access`: `check` returning a `can_link` error gives no `needsAccess` key.
  - `test_full_disk_access_route_needs_session_and_origin`: modelled on `test_grok_sign_in_routes_need_clovys_session_and_origin`. With a foreign Origin the reply is 403 and the opener is not called. With `inbox.origin` the opener is called once with the URL above and the reply is `{'ok': True}`.
- [ ] **Step 2: Run them and see them fail**
  Run: `cd agent-hub && python3 -m unittest test_inbox_server -k needs_access -k full_disk_access`
  Expected: 3 failures (unexpected keyword `needs_access`, missing key, 404 route).
- [ ] **Step 3: Implement.**
  - `MessagesError(message, *, can_link=False, needs_access=False)`.
  - `open_database` raises the existing Full Disk Access message with `needs_access=True`.
  - The status builder adds `'needsAccess': True` only when `error.needs_access`.
  - `Inbox` takes an injectable `open_url` (default runs `open`, like `grok_signin._open`).
  - The route sits after the session and origin checks.
- [ ] **Step 4: Run the agent-hub suite**
  Run: `pnpm test:agent-hub`
  Expected: all pass (171 before plus 3 new).
- [ ] **Step 5: Commit** `agent-hub/messages_mac.py agent-hub/inbox_server.py agent-hub/test_inbox_server.py`, subject "Say when Messages needs Full Disk Access, and open its setting".

### Task 2: What "connected" means

**Files:**
- Modify: `src/mossline/model.ts` (`Connection` gains `needsAccess?: boolean`)
- Create: `src/mossline/onboarding/connected.ts`
- Test: `src/test/onboarding-connected.test.ts`

**Interfaces:**
- Consumes: `Connections`, `FoState`, `usingFoAccount`, `dotIds`, `isGrok` from `model.ts` / `useInbox.ts`.
- Produces:
  - `type OnboardingAgent = "fo" | "dot" | "grok" | "instinct" | "boardy"`
  - `const onboardingAgents: readonly OnboardingAgent[]` (in that order)
  - `type ConnectInput = { connections: Connections; fo?: FoState; slackReady: boolean }`
  - `agentConnected(id: OnboardingAgent, input: ConnectInput): boolean`
  - `connectedRoute(id: OnboardingAgent, input: ConnectInput): string | null`. Returns "Fo account", "iMessage", "ChatGPT", "Grok sign-in" or "Slack", and null when not connected.
  - `openTarget(input: ConnectInput): AgentId | "instinctSlack" | null`. Returns the first connected agent's chat, in `onboardingAgents` order. Fo on its account route gives its first chat id. Dot and Grok give their first ready id. Instinct on Slack only gives `"instinctSlack"`.

- [ ] **Step 1: Write the failing tests:**
  - `fo account signed in counts even when fo status is not ready`: with `fo={route:"account",signedIn:true,...}` and `connections.fo.ready=false`, the result is true and the route is "Fo account".
  - `fo over imessage counts when its chat is linked`.
  - `any ready dot counts`: `dot-2` ready, `dot` not, gives true.
  - `a grok bot counts`: `grok-abc` ready gives true.
  - `instinct counts through slack alone`: `slackReady:true` gives route "Slack" and `openTarget` is `"instinctSlack"` when nothing else is connected.
  - `nothing connected` gives `openTarget` null.
- [ ] **Step 2: Run and see them fail**
  Run: `pnpm test src/test/onboarding-connected.test.ts`
  Expected: fails because the module does not exist.
- [ ] **Step 3: Implement** the functions above in `connected.ts`, following the spec's "What connected means" list exactly.
- [ ] **Step 4: Run and see them pass**, with the same command.
- [ ] **Step 5: Commit**, subject "Decide when an agent counts as connected for onboarding".

### Task 3: The gate, and first status in `useInbox`

**Files:**
- Modify: `src/mossline/useInbox.ts` (new `statusState`)
- Create: `src/mossline/onboarding/gate.ts`
- Test: `src/test/onboarding-gate.test.ts`

**Interfaces:**
- Produces:
  - `useInbox(...)` also returns `statusState: "pending" | "ready" | "failed"`. It becomes `"ready"` after the first successful `/api/status`, and `"failed"` when the first attempt fails (where `setServiceNotice` reports the service unreachable). It never goes back to `"pending"`.
  - `ONBOARDING_VERSION = 1`
  - `type GateInput = { mode: "live" | "sample"; forced: boolean; stored: number; statusState: "pending" | "ready" | "failed"; anyConnected: boolean }`
  - `onboardingGate(input: GateInput): "show" | "wait" | "skip" | "mark-done"`
  - `useOnboardingGate(input: GateInput): { phase: "show" | "wait" | "skip"; finish(): void }`. Once it returns `"show"` it latches: later inputs never hide it until `finish()`. `"mark-done"` calls `saveValue("onboarding", ONBOARDING_VERSION)` once and reads as `"skip"`. `finish()` saves the version, clears `onboardingStep`, and makes the phase `"skip"`.

- [ ] **Step 1: Write the failing tests** for `onboardingGate`:
  - forced shows, whatever else is true;
  - `sample mode never shows`;
  - stored ≥ 1 skips;
  - pending waits;
  - `failed status skips without marking done`;
  - ready with any connected gives `"mark-done"`;
  - ready with none connected shows.
  - For `useOnboardingGate` (via `renderHook`):
    - after `"show"`, rerendering with `anyConnected:true` stays `"show"`;
    - `finish()` writes `mossline:onboarding` = `1`.
- [ ] **Step 2: Run and see them fail**
  Run: `pnpm test src/test/onboarding-gate.test.ts`
  Expected: the module is missing.
- [ ] **Step 3: Implement** `gate.ts` and add `statusState` to `useInbox`.
- [ ] **Step 4: Run** `pnpm test src/test/onboarding-gate.test.ts src/test/mossline.test.ts`
  Expected: pass.
- [ ] **Step 5: Commit**, subject "Gate onboarding on first launch and remember when it is done".

### Task 4: `MessagesLink`, shared by Settings and onboarding

**Files:**
- Create: `src/mossline/MessagesLink.tsx`
- Modify: `src/mossline/Settings.tsx` (`LiveSetup` renders `MessagesLink` instead of its inline contact form)
- Test: `src/test/messages-link.test.tsx`

**Interfaces:**
- Consumes: `inboxRequest` from `useInbox.ts`, `Connection.needsAccess` (Task 2), and the route from Task 1.
- Produces: `MessagesLink({ agent, connection, recheck }: { agent: "fo" | "instinct" | "boardy"; connection?: Connection; recheck: () => void })`.
  - Renders nothing when `connection?.ready`.
  - With `needsAccess`, shows "Clovy needs Full Disk Access to read your Messages chats with <name>.", plus "Open System Settings" (POSTs `/api/system/full-disk-access`) and "Check again" (calls `recheck`). It also calls `recheck` when the window regains focus.
  - Otherwise, when `connection?.canLink`, shows the existing contact form: label "<name>'s iMessage contact", placeholder "Phone number or email", button "Link chat" (and "Linking…" while busy). It POSTs `/api/target/<agent>` with `{contact}`, shows the server's error text on failure, then calls `recheck`.

- [ ] **Step 1: Write the failing tests:**
  - `asks for full disk access before the contact field`: with `needsAccess`, the copy above appears, there is no textbox, and "Open System Settings" posts the route.
  - `links the chat with the typed contact`.
  - `shows the server's reason when linking fails`.
  - `renders nothing once connected`.
  - `regaining focus checks again`.
- [ ] **Step 2: Run and see them fail**
  Run: `pnpm test src/test/messages-link.test.tsx`
- [ ] **Step 3: Implement**, moving the form out of `LiveSetup` without changing its copy or calls.
- [ ] **Step 4: Run** `pnpm test src/test/messages-link.test.tsx` and the whole `pnpm test`.
  Expected: the new tests pass. The only failures are the 3 that predate this work (`technical-identity` ×2, `app-shell-layout`).
- [ ] **Step 5: Commit**, subject "Share the Messages link form, and ask for Full Disk Access first".

### Task 5: "Your agents" step

**Files:**
- Create: `src/mossline/onboarding/AgentsStep.tsx`
- Test: `src/test/onboarding-agents.test.tsx`

**Interfaces:**
- Consumes:
  - Task 2's `onboardingAgents`, `agentConnected`, `connectedRoute`, `ConnectInput`;
  - `MessagesLink` (Task 4), `FoAccount`, `DotAccounts`, `GrokSignIn`;
  - `localAccount` from `dotSignIn.ts` and `GET /api/grok/signin/account` for the found note.
- Produces: `AgentsStep({ input, face, recheck, open, slackDeferred, onDeferSlack, onBack, onContinue }: { input: ConnectInput; face: (id: AgentId) => ReactNode; recheck: () => void; open: (id: AgentId) => void; slackDeferred: boolean; onDeferSlack: () => void; onBack: () => void; onContinue: () => void })`.

Behaviour, with exact copy:
- `StepCard` title "Your agents", subtitle "Tap the ones you use. You can add the rest from Settings."
- **Found note.** It appears only if something was found, and names only what was found and not yet connected: "ChatGPT" when `localAccount()` returns an email and `linked` is false; "a Grok login" when the account source is `cli` or `app` and Grok is not connected. The format is "Found on this Mac: ChatGPT and a Grok login." (one item: "Found on this Mac: ChatGPT.").
- **Rows.** One per agent: face, name, status line, and a trailing "Connect". Only one row is open at a time.
  - Status line: "Connected · <route>" when connected (no expand, per the plan ruling), else "Not connected".
- **Expanded content:**
  - Fo: `FoAccount`, then `MessagesLink agent="fo"` when `fo.route === "imessage"`.
  - Dot: `DotAccounts ids={dotIds(connections)}`.
  - Grok Bot: `GrokSignIn` with `face`.
  - Instinct: two choices, "iMessage" and "Slack". iMessage shows `MessagesLink agent="instinct"`. Slack shows "Set up after you finish. It takes a few minutes." and a button "Set up Slack after" that calls `onDeferSlack`. Once deferred, the row reads "Slack after setup".
  - Boardy: `MessagesLink agent="boardy"`.
- **Actions.** `StepActions` with Back (`onBack`). Continue reads "Continue" when at least one agent is connected or Slack is deferred, else "Skip for now"; both call `onContinue`.

- [ ] **Step 1: Write the failing tests** (mock `inboxRequest` and `dotSignIn` as `dot-accounts.test.tsx` and `grok-sign-in.test.tsx` do):
  - `lists the five agents in order`;
  - `found note names only what was found`, three cases: ChatGPT only; Grok only; nothing found gives no note;
  - `found note leaves out a connected grok`;
  - `a connected row shows its route and does not expand`;
  - `opening one row closes the other`;
  - `fo row shows the messages link on the imessage route`;
  - `instinct slack defers and the row says so`;
  - `skip for now when nothing is connected`.
- [ ] **Step 2: Run and see them fail**
  Run: `pnpm test src/test/onboarding-agents.test.tsx`
- [ ] **Step 3: Implement** `AgentsStep`.
- [ ] **Step 4: Run and see them pass.**
- [ ] **Step 5: Commit**, subject "Connect each agent from one list in onboarding".

### Task 6: Welcome, ready, and the `Onboarding` container

**Files:**
- Create: `src/mossline/onboarding/Onboarding.tsx` (holds `Welcome` and `ReadyStep` as local components, unless either passes about 80 lines, then its own file)
- Test: `src/test/onboarding-flow.test.tsx`

**Interfaces:**
- Consumes: `AgentsStep` (Task 5), `onboardingAgents`, `agentConnected`, `openTarget` (Task 2), `localValue` / `saveValue`.
- Produces: `Onboarding({ input, face, recheck, open, onFinish }: { input: ConnectInput; face: (id: AgentId) => ReactNode; recheck: () => void; open: (id: AgentId) => void; onFinish: (target: AgentId | "instinctSlack" | null) => void })`.

Behaviour, with exact copy:
- **Starting step.** Starts on welcome, or on agents when `localValue("onboardingStep", null) === "agents"`. "Get started" saves `onboardingStep = "agents"`.
- **Welcome.** No progress bar. The five faces at 52px (`face(id)`), each fading and scaling in 120 ms after the previous one; all at once under reduced motion. Title "Welcome to Clovy", subtitle "All your agents in one inbox. Connect the ones you use.", button "Get started".
- **Progress bar.** Two segments, shown on agents and ready.
- **Ready step:**
  - Faces of connected agents; all five at reduced opacity when none are.
  - With connections: title "Your inbox is ready", subtitle "<n> of 5 agents connected. Add the rest from Settings."
  - With none: title "You can connect agents anytime", subtitle "Open Settings when you are ready."
  - Buttons: Back; "Open inbox", which calls `onFinish(openTarget(input))`. When Slack was deferred, also "Set up Slack", which calls `onFinish("instinctSlack")`.

- [ ] **Step 1: Write the failing tests:**
  - `welcome then agents then ready`;
  - `back from ready returns to agents, and from agents to welcome`;
  - `resumes on agents after a restart`;
  - `counts connected agents on the ready screen` (2 of 5);
  - `skipping with nothing connected still finishes`: "You can connect agents anytime", and "Open inbox" calls `onFinish(null)`;
  - `set up slack finishes into the slack view`;
  - `reduced motion shows the faces without animation` (matchMedia mocked; faces have no animation style).
- [ ] **Step 2: Run and see them fail**
  Run: `pnpm test src/test/onboarding-flow.test.tsx`
- [ ] **Step 3: Implement** `Onboarding`, plus CSS in `src/mossline/mossline.css` under a `.mossline-onboarding` prefix (grep the class first), using tokens only.
- [ ] **Step 4: Run and see them pass.**
- [ ] **Step 5: Commit**, subject "Welcome new people and end on a ready inbox".

### Task 7: Wire it into the app, plus replay from Settings

**Files:**
- Modify: `src/mossline/App.tsx` (`Mossline()`: the gate, rendering `Onboarding`, the finish target)
- Modify: `src/mossline/Settings.tsx` (a "Show onboarding again" button at the end of the Connections tab)
- Test: `src/test/onboarding-gate.test.ts` (forced flag), and a visual check

**Interfaces:**
- Consumes:
  - `useOnboardingGate` and `ONBOARDING_VERSION` (Task 3); `Onboarding` (Task 6);
  - `useInbox` (`mode`, `statusState`, `connections`, `fo`, `recheck`); `useSlackInbox` (`status?.ready`);
  - the existing `Avatar` for `face`.
- Produces: the `Settings` prop `replayOnboarding: () => void`.

- [ ] **Step 1: Write the failing test** `onboarding flag in the url forces it`: an exported `onboardingForced(search: string): boolean` in `gate.ts` is true for `?onboarding=1` and false otherwise. The test lives in `onboarding-gate.test.ts`.
- [ ] **Step 2: Run and see it fail**
  Run: `pnpm test src/test/onboarding-gate.test.ts`
- [ ] **Step 3: Implement.**
  - In `Mossline()`, after every hook, build `ConnectInput` from `inbox` and `slack`.
  - Call `useOnboardingGate` with:
    - `forced` from `onboardingForced(location.search)` OR a local replay state;
    - `stored` from `localValue("onboarding", 0)`;
    - `anyConnected` from `onboardingAgents.some(agentConnected)`.
  - On `"show"`, render `<Onboarding face={(id) => <Avatar id={id} grok={grok[id]} />} … />` in place of the inbox layout.
  - On `"wait"`, render an empty `.mossline-onboarding` with `aria-busy="true"`.
  - `onFinish`: call `finish()`, then `setView(target ?? lastAgent)`.
  - Settings' "Show onboarding again" calls `replayOnboarding`, which sets the replay state.
- [ ] **Step 4: Run the full gate**
  Run: `pnpm test`, then `pnpm typecheck`, `pnpm check`, `pnpm test:agent-hub`
  Expected: new tests pass. Only the 3 failures that predate this work remain. Typecheck and Biome are clean.
- [ ] **Step 5: Visual check in the running app.**
  - Restarting Clovy needs the person's OK first.
  - Open `?onboarding=1` and capture light and dark screenshots of welcome, agents (one row open), and ready.
  - Check that the Settings Messages card still links a chat.
- [ ] **Step 6: Commit**, subject "Show onboarding on first launch and let Settings replay it".
