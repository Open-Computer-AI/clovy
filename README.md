<p align="center">
  <img src="public/app-icon.png" alt="Clovy" width="84">
</p>

<h1 align="center">Clovy</h1>

<p align="center">
  A local-first desktop inbox for all your AI agents — ChatGPT Dot, Grok Bot, Fo, Slack, and iMessage — running natively on macOS and Linux.
</p>

<p align="center">
  <a href="https://github.com/Open-Computer-AI/clovy/releases/latest">
    <img alt="Latest Release" src="https://img.shields.io/github/v/release/Open-Computer-AI/clovy?label=download">
  </a>
  <img alt="Platforms" src="https://img.shields.io/badge/platforms-macOS%20%7C%20Linux%20(x86%20%26%20ARM)-1a4d36">
  <a href="LICENSE">
    <img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue">
  </a>
</p>

---

## Features

- **Unified agent inbox** — Talk to multiple ChatGPT Dots, Grok Bots, Fo chats, Slack DMs, and iMessage contacts (Instinct / Boardy) in one fast native desktop app.
- **Live animated avatars** — Interactive 3D ChatGPT Dot characters (with preset character picker, idle animations, working reactions, and cursor gaze) and live Grok Bot SVG avatars.
- **Rich attachments & file opening** — Send and receive files (`.xlsx`, `.csv`, `.pdf`, images, code, etc.) across Dot, Grok, and iMessage with one-click local download & open.
- **Guided first-run onboarding** — Connects your accounts cleanly on a fresh machine without terminal setup.
- **100% standalone desktop installers** — Bundles the native Tauri shell and the React frontend. One Rust process serves the window, ChatGPT Dots, Grok, Fo, Slack and iMessage, with no Python, Node.js or other runtime.

---

## Download & Install (No Setup Required)

Grab the latest standalone installer from **[Releases](https://github.com/Open-Computer-AI/clovy/releases/latest)**:

| Platform | Architecture | Installer |
|---|---|---|
| **macOS** | Apple Silicon (`arm64`) | `Clovy_<version>_aarch64.dmg` |
| **Linux** | `x86_64` (`amd64`) | `Clovy_<version>_amd64.deb` · `Clovy_<version>_amd64.AppImage` |
| **Linux** | `ARM64` (`aarch64`) | `Clovy_<version>_arm64.deb` · `Clovy_<version>_aarch64.AppImage` |

### macOS first launch
Clovy isn't notarized by Apple yet, so the first time you open it macOS says it can't verify Clovy. To open it:

1. Drag **Clovy** to **Applications** and open it. When the warning appears, press **Done**.
2. Open **System Settings → Privacy & Security**, scroll down to **Security**, and press **Open Anyway** next to the Clovy message. Confirm with your password or Touch ID.

You only do this once per Mac. Updates from inside Clovy install without it. If you'd rather use Terminal, `xattr -dr com.apple.quarantine /Applications/Clovy.app` does the same.

### Linux first launch
- **`.deb`:** `sudo apt install ./Clovy_<version>_amd64.deb` (or `arm64.deb`)
- **`.AppImage`:** `chmod +x Clovy_<version>_amd64.AppImage && ./Clovy_<version>_amd64.AppImage`

Clovy asks before using your microphone for a call or dictation. Choose **Cancel** to deny the request. Camera and screen capture are not requested by this permission dialog.

WebRTC calls require a WebKitGTK 4.1 build with peer connections enabled, plus the GStreamer Opus, ICE, DTLS and SRTP plugins. The standard AppImage uses its bundled WebKitGTK. If that runtime lacks WebRTC, use the native package or the system WebKit AppImage on a compatible host. Installing plugins alone cannot enable peer connections in a WebKit build that omitted them.

---

## Run From Source

### Prerequisites
- **Node.js** 22+ and **pnpm** (`corepack enable`)
- **Rust** toolchain (`rustup`) — for native Tauri builds
- **Linux build libs** (if building natively on Linux): `libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev libssl-dev libxdo-dev libsoup-3.0-dev patchelf`

### Start in development mode

```bash
git clone https://github.com/Open-Computer-AI/clovy
cd clovy
pnpm install

# Launch the native Tauri desktop app (builds the shell, starts Vite, then the app;
# the app's Rust core serves the API on 127.0.0.1:4391)
pnpm tauri:dev

# Or preview the UI in a browser tab with sample data (Vite only, no API):
# open http://127.0.0.1:1421/?preview. For live data in a browser tab, run
# pnpm tauri:dev and open http://127.0.0.1:1421 instead.
pnpm mossline:preview
```

### Build & test

```bash
# Typecheck + production frontend build (dist/)
pnpm build

# Frontend tests (Mossline inbox, onboarding, Dot/Grok/Fo/Slack/iMessage)
pnpm test:mossline

# Lint + format check
pnpm check:mossline
```

---

## Packaging Standalone Installers

### macOS (`.app` + `.dmg`)

```bash
pnpm package:desktop
```

Outputs to `.mossline/release/macos/Clovy.app` and `.mossline/release/dmg/Clovy_0.1.0_aarch64.dmg`.

### Linux (`.deb` + `.AppImage`) via Docker

Works directly from macOS or Linux hosts with Docker running:

```bash
# Linux x86_64 (amd64)
node scripts/package-linux-docker.mjs amd64

# Linux ARM64 (aarch64)
node scripts/package-linux-docker.mjs arm64
```

Outputs to `.mossline/release/linux-amd64/` and `.mossline/release/linux-arm64/`. The Debian package declares its desktop and GStreamer dependencies.

To test against a WebRTC-enabled system WebKitGTK, build an optional AppImage from the same Debian package using `dpkg-deb` and `appimagetool`:

```sh
scripts/package-linux-system-webkit.sh .mossline/release/linux-amd64/*.deb Clovy-system-amd64.AppImage
```

This variant relies on the host's GTK, WebKitGTK, app indicator and GStreamer libraries. It is separate from the self-contained release AppImage.

Automated cross-platform builds are also configured in [`.github/workflows/release-desktop.yml`](.github/workflows/release-desktop.yml).

---

## Project Structure

```text
.
├── src/mossline/          # React inbox UI, onboarding, 3D Dot & Grok avatars, agent editor
├── src/components/        # Shared Clovy UI primitives, chat turns, markdown renderer
├── desktop/               # Standalone Tauri 2 Rust shell and local core (Dot, Grok, Fo, Slack, iMessage, and the session, window files and bug report in desktop/src/base/)
├── scripts/               # Dev launcher (mossline-desktop.mjs) and macOS/Linux packagers
├── public/                # App icons, wordmark, static assets
└── .github/workflows/     # Release workflow for macOS and Linux installers
```

---

## License

MIT — see [LICENSE](LICENSE).
