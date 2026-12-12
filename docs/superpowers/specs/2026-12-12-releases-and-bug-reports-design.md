# Local releases to GitHub, and bug reports from the app

## Why

Clovy ships as installers for macOS (Apple silicon), Linux x86 and Linux ARM.
Today they are built by hand on Saksham's Mac and uploaded by hand. The team
(Saksham and teammates, all with access to the private
`Open-Computer-AI/clovy` repo) wants one command that publishes a GitHub
Release, and a way to report a bug from inside Clovy that lands in the repo's
GitHub issues.

## Goals

- `pnpm release <version>` builds all 5 installers on this Mac and publishes
  them as GitHub Release `v<version>`.
- "Report a bug" in Clovy opens GitHub's new-issue page, pre-filled; the
  reporter reviews it and presses Create on GitHub.

## Non-goals

- Cloud (GitHub Actions) builds, macOS code signing or notarization, in-app
  auto-update.
- Reports from people without repo access; screenshots attached from the app.

## Anti-goals

- No GitHub token in the app or Agent Hub. Nothing is filed without the
  reporter pressing Create on GitHub.
- No account names, chat text, tokens or emails in a report.
- A release never ships a build that differs from a pushed commit.

## Approaches

Releases: (1) cloud builds with a stored runtime pack, (2) cloud builds that
build runtimes from source, (3) build on this Mac and upload. **Picked 3**
(Saksham): simplest, no cloud minutes; the cost is that releases need this Mac.

Bug reports: a pre-filled new-issue link opened in the browser, or a small
relay server holding a token. **Picked the link**: every reporter already has
repo access, so a relay only adds a secret to guard.

## Design

**Release command (`scripts/release.mjs`, `pnpm release <version>`).**
1. Refuse if the version is not `X.Y.Z`, the tag already exists, the working
   tree is dirty, the branch is not `main`, or `main` is behind `origin/main`.
2. Set the version in `desktop/tauri.conf.json` and `desktop/Cargo.toml`
   (and `desktop/Cargo.lock` if present); commit "Release vX.Y.Z".
3. Build macOS (`scripts/package-desktop.mjs`), then Linux arm64 and amd64
   (`scripts/package-linux-docker.mjs`), one at a time. Any failure stops
   before tagging; the version commit stays local and can be reset.
4. Check all 5 files exist and are non-empty; tag `vX.Y.Z`; push `main` and
   the tag to `origin` (never `upstream`); `gh release create` on
   `Open-Computer-AI/clovy` with the 5 files and generated notes.
   `--upload-only` reruns just step 4 for an existing tag.

**Bug report.**
- Frontend: a "Report a bug" row in the sidebar (under Settings) and a button
  in Settings. A dialog asks "What happened?", an agent picker, and a checked
  "Include app details and recent errors" option with a Show toggle that
  previews exactly what will be sent. "Open on GitHub" is disabled until text
  is typed.
- The app version and commit come from the build (Vite `define`, read from
  `desktop/tauri.conf.json` and `git rev-parse --short HEAD`).
- Agent Hub route `POST /api/report-bug` `{text, agent, details}` (session
  cookie + Origin, like every POST) builds the URL server-side:
  `https://github.com/Open-Computer-AI/clovy/issues/new?title=&body=&labels=bug,from-app`.
  The repo is a constant, never from the request. It opens the URL with the
  existing `open_url`. `GET /api/report-bug/details` returns the preview.
- Details: Clovy version and commit, OS and architecture, connected agents by
  kind and count, and the last error lines of `agent-hub.log`, scrubbed of
  tokens (`Bearer …`, `sk-…`, `xox…-…`, `eyJ…`, long hex/base64 runs), email
  addresses and quoted strings, then trimmed so the URL stays under 7,500
  characters (log lines dropped oldest-first).
- Title: `[<Agent>] ` plus the first line of the text, cut to 80 characters.

## Left to the builder

- Exact sidebar placement and dialog styling, using existing Clovy dialog and
  form primitives.
- Whether the `from-app` label must exist first (GitHub ignores unknown labels
  in the link; create it once with `gh label create`).
