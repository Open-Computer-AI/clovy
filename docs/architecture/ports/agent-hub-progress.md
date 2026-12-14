# Agent Hub port progress (stage 6, batch 1)

One dated line per slice, newest last. Batch 1 = contract `agent-hub.md` sections 1 to 5 in
`desktop/src/base/` (D14), every section 6 recommendation taken. Build copy:
`desktop-build` in the session scratchpad; never cargo in `desktop/`. Nothing committed.

- 2026-12-14 B1 report: `base/report.rs` (scrub with the three look-arounds in code,
  Python `\w`/`\s`/`\d`/`(?i)` rules, `quote_plus`, `issue_url` trimming, details with arm64
  naming and core counts) and `base/fixtures/report.json` (golden from Python 3.13.14
  `bug_report.py`, generator kept outside the repo). Every `test_bug_report.py` test ported.
  Next: static files. Gate: not compiled yet.
- 2026-12-14 B2 files: `base/files.rs` (dist resolve as `realpath`, symlink/escape/NUL/dotfile
  rules, MIME table, 20 MiB cap, cache rules, COOP/COEP/CORP, index CSP and Set-Cookie).
  Next: the log. Gate: not compiled yet.
- 2026-12-14 B3 log: `base/log.rs` (`clovy.log`, 2 MiB rotation, 0600, one line per entry,
  panic hook); Dot's live-message errors and update errors go to it. Next: session and
  routes. Gate: not compiled yet.
- 2026-12-14 B4 session and wiring: `base/mod.rs` (43-char per-launch token), `base/routes.rs`
  (501, Host, `/api/session`, dist, gate, report, details, microphone, idle `/api/events`,
  404, status base); `DotCore` owns the token (constant-time compare, no Agent Hub session),
  `hub_port` gone from every signature, `loopback_host` only `127.0.0.1:<public>`,
  transcription without Grok is the 503; `core.rs` forwards nothing (forward and its
  headers deleted); `main.rs` makes the token, starts the log and panic hook, serves dist
  from the core. Every module's fake Agent Hub removed from its tests. Gate: cargo test 451
  passed, clippy only the known `needless_return`, fmt clean; Python unittest 40 OK.
  Next: batch 2 (stop starting Agent Hub, delete Python), then the live and packaged checks.

Batch 2 = contract section 7 B5 (shell, scripts, packagers, deletion); B6/B7 are the live and
packaged checks the user runs. Same build copy rule.

- 2026-12-14 B5 started: tests first (packaged start needs only `Resources/dist`; packagers
  bundle no Python), then `main.rs`, `scripts/mossline-desktop.mjs`, both packagers,
  `package.json`, `git rm -r agent-hub`, docs. Nothing committed.
- 2026-12-14 B5 done (offline): `main.rs` `start_packaged_core` (dev guard, `packaged_dist` =
  `Resources/dist` only, key, port, `start_core(.., Some(dist))`, URL), `start_dev_core` binds
  `MOSS_HUB_PORT` only; `HUB_CHILD`, `free_port`, `hub_log_file`, `wait_for_hub`,
  `enriched_path`, `stop_packaged_hub` and its two callers deleted; `HubConfig`/`hub_request`
  renamed `CoreConfig`/`core_request`. Dev launcher: no Python, no 4393, waits for Vite only;
  `--browser` is Vite alone and prints `/?preview` (D2, smoke-tested: 200, port released).
  Packagers (D16): no `agent-hub`/`runtime` resources, no CPython, no uv layer, deb/rpm depend
  only on `xdg-utils`; Mac fails on `bundleLeftovers` (new in `release-lib.mjs`) after
  `tauri build`, Linux on a `find` after both bundles; the bundle-staging wipe and its test
  kept. `test:agent-hub` dropped; `git rm -r agent-hub` (27 files) plus its ignored caches.
  Docs: README, MOSSLINE (D2), `imessage-progress.md` pointer, `gate.ts` comments. Gate:
  cargo test 452 passed, clippy only the known `needless_return`, fmt clean; vitest 1970
  passed, 3 known failures; typecheck 0; Biome clean. Next: B6 live, B7 packaged (user).
