# Clovy inbox

This Clovy variant is a local Mac inbox for Instinct, Fo, Dot, and Grok Bot. It is based on Clovy at `8fed7acb51622d36bfaaa056f43931015dfd5d72`.

## Product scope

- **Home** is the default. It gives the four conversations a clean Clovy canvas, a clearly addressed composer, and a one-click route to Connections.
- **Threads** use Clovy’s Home wash and expanding composer, upstream activity disclosures, and the local Libraries.dev orb engine. The wait label describes the actual state.
- **Settings** contains Connections and Appearance. A person can try sample setup, confirm just one chat, change appearance, or opt into the existing local connector service.
- **Native development** uses a single Tauri main window with its own identifier and the same Vite UI as the browser preview. The launch script starts the local inbox service and Vite, then stops them when the native process quits.
- **Startup scope** is the inbox. The upstream billing, model and account gates, agent sidecar, meetings, dictation, extensions, updater, and HUDs are outside the active renderer and native entry points. The upstream files remain available in this branch for targeted reuse.

## Local development

Use the inherited pnpm lockfile and one guarded dev stack at a time. From this checkout:

```sh
pnpm install --frozen-lockfile --filter clovy --ignore-scripts
pnpm test:mossline
pnpm check:mossline
pnpm typecheck:mossline
python3 "$HOME/.codex/benchmarks/ram-guard.py" --log "$PWD/.mossline/desktop-memory.csv" -- pnpm tauri:dev
```

For a browser-only review, replace the final command with the same guarded invocation of `pnpm mossline:preview` and use the Codex in-app browser at `http://127.0.0.1:1421`. The native window uses the same local URL. Tauri build state is created under `.mossline/`, and the tracked upstream lockfiles retain their original bytes.

The dev runner uses `agent-hub/inbox_server.py` (Agent Hub, in this repo) by default. Run its tests with `pnpm test:agent-hub`. Set `MOSS_SERVICE` to use a different compatible service. Instinct, Fo and Boardy link to exact direct Apple Messages chats from Settings → Connections → iMessage; Clovy's Rust core (`desktop/src/imessage/`) serves them, not Agent Hub. The dev launcher needs Full Disk Access to read history. macOS can ask for Messages automation permission the first time you send. The UI refreshes both linked chats while visible and shows the latest 100 entries per chat. For an isolated sample view, use `?preview=1`.

Clovy's Rust core (`desktop/src/dot/`) serves ChatGPT Dot itself, talking to ChatGPT with each account's own sign-in; it needs no extra runtime. Use Settings → Connections → ChatGPT Dot → Sign in to ChatGPT. Sign-ins are kept in Keychain, and the core imports the old Dots bridge's sign-ins once on upgrade.

The core (`desktop/src/fo/`) also serves Fo through your Fo account (Wajo), reading the Fo sign-ins and chat data Agent Hub kept, so nobody signs in again. Apple Messages (Instinct, Fo and Boardy over iMessage) is in the core too, reading the linked chats Agent Hub kept; Agent Hub has no connector code left.

The core (`desktop/src/grok/`) serves Grok too, with the Grok Bot app's existing sign-in. It matches the exact existing bot named Grok Bot and sends and reads by its resolved ID. Set `AGENT_HUB_GROK_AGENT` to select a different exact bot name or ID. The core (`desktop/src/slack/`) serves all of Slack too, with the connection Agent Hub kept, so nobody connects again.

## Connector and packaging gates

1. Verify the sample Home, Settings, all three setup paths, and chat flows in the native window. Verify its process tree and clean quit.
2. Wire standalone iMessage for the two existing chat IDs and prove a send, reply, and restart recovery.
3. Verify the linked Dot's first message and reply, later updates, and restart recovery. Verify a new Grok reply using the connected bot.
4. Use all four live conversations locally. Check CPU and RAM at idle, on send, and after wake. Bundle and sign the same Tauri shell after the daily-use pilot.
