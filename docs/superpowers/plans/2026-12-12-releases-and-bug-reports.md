# Local releases and in-app bug reports Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `pnpm release X.Y.Z` publishes all 5 installers as a GitHub Release, and "Report a bug" in Clovy opens a pre-filled GitHub new-issue page.

**Architecture:** A Node script orchestrates the existing packaging scripts, git and `gh`, with its checks and file edits in pure, tested functions. Agent Hub builds the issue URL server-side (fixed repo, scrubbed log tail) and opens it with its existing `open_url`; a small React dialog collects the text.

**Tech Stack:** Node 24 ESM scripts, `gh` CLI, Python stdlib Agent Hub, React + vitest, Clovy `Dialog`/`DialogField` primitives.

**Spec:** `docs/superpowers/specs/2026-12-12-releases-and-bug-reports-design.md`

## Global Constraints

- Repo is the constant `Open-Computer-AI/clovy`; push only to `origin`, never `upstream`.
- No GitHub token anywhere in the app or Agent Hub; nothing is filed until the reporter presses Create on GitHub.
- Reports never contain account names, chat text, tokens or email addresses.
- Issue URL under 7,500 characters; title `[<Agent>] ` + first line, max 80 chars; labels `bug,from-app`.
- UI copy: sentence case, no typographic dashes, central-icons only, design tokens only (see `spec/`).
- Version lives in `desktop/tauri.conf.json` and `desktop/Cargo.toml` (and `desktop/Cargo.lock` if present).

## Review Focus

1. Log lines holding a token, cookie or email: the scrubber must remove them even mid-line (Task 2 test).
2. A huge description or log: URL still under 7,500 chars, oldest log lines dropped first, description cut last (Task 2 test).
3. Non-ASCII text (emoji, Hindi) in the description: URL-encoded correctly and length counted after encoding (Task 2 test).
4. A release interrupted after the version commit but before the tag: rerun refuses cleanly and says how to recover; `--upload-only` finishes an existing tag (Task 1 test).
5. `agent` field not a string, or `text` blank: 400, never a dropped connection (Task 2 test).

---

### Task 1: Release command

**Files:**
- Create: `scripts/release-lib.mjs`, `scripts/release.mjs`
- Modify: `package.json` (script `"release": "node scripts/release.mjs"`)
- Test: `src/test/release-script.test.mjs`

**Interfaces:**
- Produces: `checkVersion(v: string): void` (throws unless `/^\d+\.\d+\.\d+$/`); `preflight({branch, dirty, behind, tagExists, uploadOnly}): string[]` (list of refusal messages, empty = ok); `setVersion(files: {tauriConf: string, cargoToml: string, cargoLock?: string}, v): same shape` (pure text edits: `"version": "…"` in tauri.conf, first `version = "…"` under `[package]` in Cargo.toml, the `name = "mossline-desktop"` entry's version in Cargo.lock); `installerPaths(root, v): string[]` (the 5 files: `.mossline/release/dmg/Clovy_${v}_aarch64.dmg`, `linux-arm64/Clovy_${v}_arm64.deb`, `linux-arm64/Clovy_${v}_aarch64.AppImage`, `linux-amd64/Clovy_${v}_amd64.deb`, `linux-amd64/Clovy_${v}_amd64.AppImage`).

- [ ] **Step 1: Write failing tests** for: `checkVersion("0.2")` throws; `preflight` returns one message each for branch `dev`, dirty tree, behind origin, existing tag (unless `uploadOnly`), and `[]` when clean; `setVersion` changes only the version lines (fixture strings, assert other lines identical); `installerPaths(root,"0.2.0")` equals the 5 paths above.
- [ ] **Step 2: Run** `NODE_OPTIONS=--no-experimental-webstorage pnpm exec vitest run --configLoader=runner src/test/release-script.test.mjs` → FAIL (module missing).
- [ ] **Step 3: Implement `release-lib.mjs`**, then `release.mjs`: parse `<version> [--upload-only]`; gather git facts (`git branch --show-current`, `git status --porcelain`, `git fetch origin` then `git rev-list --count HEAD..origin/main`, `git tag -l v<v>`); print every refusal and exit 1; otherwise write versions, `git commit -m "Release v<v>"`, run `node scripts/package-desktop.mjs`, `node scripts/package-linux-docker.mjs arm64`, `… amd64` sequentially (stop on first non-zero), assert each installer exists and size > 0, `git tag v<v>`, `git push origin main v<v>`, `gh release create v<v> --repo Open-Computer-AI/clovy --title "Clovy <v>" --generate-notes <5 files>`. `--upload-only` skips to the `gh release create` (or `gh release upload --clobber` if the release exists). On a build failure print: "Build failed; the version commit is local only. Undo it with: git reset --hard HEAD~1".
- [ ] **Step 4: Run the test** → PASS. Run `node scripts/release.mjs 0.2` → refuses with the version message, exit 1.
- [ ] **Step 5: Commit** `git add scripts/release-lib.mjs scripts/release.mjs package.json src/test/release-script.test.mjs`.

### Task 2: Agent Hub bug report URL and route

**Files:**
- Create: `agent-hub/bug_report.py`, `agent-hub/test_bug_report.py`
- Modify: `agent-hub/inbox_server.py` (two routes), `package.json` (`test:agent-hub` adds `test_bug_report`)

**Interfaces:**
- Produces: `scrub(line: str) -> str`; `details(connections: dict, log_path: Path, version: str, commit: str) -> dict` returning `{'version','commit','os','arch','agents': [str], 'errors': [str]}` (last 20 lines containing `Error`, `Traceback` or ` 5\d\d`, scrubbed); `issue_url(text: str, agent: str, info: dict | None) -> str`.
- Routes: `GET /api/report-bug/details?version=&commit=` → `details(...)`; `POST /api/report-bug` `{text, agent, details: bool, version, commit}` → opens `issue_url(...)` via `inbox.open_url`, replies `{'opened': True}`; 400 `'Describe what happened.'` when text blank, 400 when `agent` not a string. Agents list is kinds and counts from the cached status (e.g. `Dot ×6`, `Grok ×1`, `Fo`, `Slack`, `iMessage`), never names.

- [ ] **Step 1: Write failing tests:** `scrub('Bearer abc.def')`, `'sk-' + 'a'*30`, `'xoxb-1-2-abc'`, an `eyJ…` JWT, a 40-char hex run, `me@example.com`, and `"quoted chat text"` each come back with the secret replaced by `[removed]`; `issue_url` starts `https://github.com/Open-Computer-AI/clovy/issues/new?`, has `labels=bug%2Cfrom-app`, title `[Grok] first line` (80-char cap); with a 20,000-char log and `'नमस्ते 👋' * 500` text the URL is `< 7500` chars, keeps the newest log line, drops the oldest; `details=None` gives a body with only the text; route test: POST with `agent: 5` → 400, blank text → 400, valid → `open_url` called once with a URL on the fixed repo, and a body `repo`/`url` field is ignored.
- [ ] **Step 2: Run** `cd agent-hub && /usr/bin/python3 -m unittest test_bug_report` → FAIL (import error).
- [ ] **Step 3: Implement `bug_report.py`** (stdlib only, Python 3.9-safe): body is the text, then `### Details` bullet list, then `<details><summary>Recent Agent Hub errors</summary>` fenced block; trim by dropping oldest log lines until under 7,500 after `urlencode`, then cut the text. Log path: macOS `~/Library/Logs/Clovy/agent-hub.log`, else `~/.local/share/mossline/logs/agent-hub.log`; missing file → no errors section. Wire the two routes in `inbox_server.py` beside `/api/system/microphone-access`.
- [ ] **Step 4: Run** `/usr/bin/python3 -m unittest test_bug_report test_inbox_server` → OK.
- [ ] **Step 5: Commit.**

### Task 3: Report a bug dialog

**Files:**
- Create: `src/mossline/ReportBug.tsx`, `src/test/report-bug.test.tsx`
- Modify: `vite.config.ts` (define `__CLOVY_VERSION__` from `desktop/tauri.conf.json`), `src/vite-env.d.ts`, `src/mossline/App.tsx` (sidebar row under Settings, icon `IconBug` or nearest central-icons bug glyph), `src/mossline/Settings.tsx` (a "Help" group with a "Report a bug" button), `src/mossline/mossline.css` (only if a primitive lacks a needed style)

**Interfaces:**
- Consumes: Task 2 routes via `inboxRequest`.
- Produces: `ReportBug({ open, onClose, agents }: { open: boolean; onClose: () => void; agents: { id: string; label: string }[] })`.

- [ ] **Step 1: Write failing tests:** dialog titled "Report a bug"; "Open on GitHub" disabled until text typed; "Include app details and recent errors" checked by default and "Show" reveals the `details` response lines; submitting POSTs `/api/report-bug` with `{text, agent, details: true, version, commit}` and closes; unchecking sends `details: false`; an error reply shows in a `settings-row-error` alert and keeps the text. App test: clicking the sidebar "Report a bug" row opens the dialog.
- [ ] **Step 2: Run** the two test files → FAIL.
- [ ] **Step 3: Implement** with `Dialog`/`DialogField` from `src/components/ui/Dialog.tsx`, agent picker options "Any", then each connected agent label.
- [ ] **Step 4: Run** the tests, `pnpm typecheck`, `pnpm check` → pass.
- [ ] **Step 5: Commit.**

### Task 4: Ship check

- [ ] Run the full gate (`pnpm build`, `pnpm typecheck`, `pnpm check`, `pnpm test:agent-hub`, `pnpm test`).
- [ ] In the running dev app: open Report a bug, type text, Show details, Open on GitHub; confirm the browser shows the pre-filled page (do not press Create).
- [ ] `gh label create from-app --repo Open-Computer-AI/clovy` if missing (asks the user first).
- [ ] Final whole-change review by a fresh reviewer.
