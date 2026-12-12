#!/usr/bin/env node
/**
 * Builds standalone Linux (.deb + .AppImage) packages for Clovy using Docker
 * (ubuntu:24.04) so macOS hosts can produce Linux installers locally.
 *
 * Usage:
 *   node scripts/package-linux-docker.mjs arm64
 *   node scripts/package-linux-docker.mjs amd64
 */
import { spawn } from "node:child_process";
import { access, chmod, cp, mkdir, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));
const arch = process.argv[2] === "amd64" ? "amd64" : "arm64";
const platform = `linux/${arch}`;
const stage = join(root, ".mossline", `linux-stage-${arch}`);
const outDir = join(root, ".mossline", "release", `linux-${arch}`);

function run(command, args, options = {}) {
  return new Promise((resolveExit, reject) => {
    const child = spawn(command, args, { stdio: "inherit", ...options });
    child.once("error", reject);
    child.once("exit", (code, signal) => {
      if (code === 0) resolveExit();
      else reject(new Error(`${command} ${args.join(" ")} exited with ${code ?? signal}`));
    });
  });
}

async function copyCleanAgentHub(src, dest) {
  await mkdir(dest, { recursive: true });
  for (const entry of await readdir(src, { withFileTypes: true })) {
    const name = entry.name;
    if (
      name === "__pycache__" ||
      name === "output" ||
      name === ".gitignore" ||
      name.startsWith("test_") ||
      name.endsWith(".patch") ||
      name.endsWith(".md")
    ) {
      continue;
    }
    await cp(join(src, name), join(dest, name), { recursive: true });
  }
}

async function main() {
  // Ensure dist/ exists
  try {
    await access(join(root, "dist", "index.html"));
  } catch {
    await run("pnpm", ["build"], { cwd: root });
  }

  console.log(`Staging Linux (${arch}) workspace in ${stage}...`);
  await rm(stage, { recursive: true, force: true });
  await mkdir(join(stage, "resources"), { recursive: true });
  await cp(join(root, "desktop"), stage, { recursive: true });
  await cp(join(root, "src-tauri", "Cargo.lock"), join(stage, "Cargo.lock"));
  for (const icon of ["32x32.png", "128x128.png", "128x128@2x.png", "icon.png"]) {
    await cp(join(root, "src-tauri", "icons", icon), join(stage, "icons", icon));
  }
  await copyCleanAgentHub(join(root, "agent-hub"), join(stage, "resources", "agent-hub"));
  await cp(join(root, "dist"), join(stage, "resources", "dist"), { recursive: true });

  // Bundle cross-platform grokbot JS runtime if available
  const grokbotSrc = join(
    homedir(),
    "Library",
    "Application Support",
    "Mossline",
    "runtime",
    "grokbot",
  );
  let hasRuntime = false;
  try {
    await access(grokbotSrc);
    const grokbotDest = join(stage, "resources", "runtime", "grokbot");
    await mkdir(join(stage, "resources", "runtime"), { recursive: true });
    await cp(grokbotSrc, grokbotDest, { recursive: true });
    // Replace host-absolute .bin/grokbot symlink with a portable launcher script
    const binPath = join(grokbotDest, "node_modules", ".bin", "grokbot");
    await rm(binPath, { force: true });
    await writeFile(
      binPath,
      '#!/bin/sh\nexec node "$(dirname "$0")/../grokbotagent-cli/dist/cli.js" "$@"\n',
      "utf8",
    );
    await chmod(binPath, 0o755);
    hasRuntime = true;
  } catch {
    /* optional */
  }

  const baseConfig = JSON.parse(await readFile(join(root, "desktop", "tauri.conf.json"), "utf8"));
  const linuxConfig = {
    ...baseConfig,
    build: { frontendDist: "resources/dist" },
    app: {
      ...baseConfig.app,
      security: {
        csp: "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self'; connect-src 'self' http://127.0.0.1:* ws://127.0.0.1:* wss://api.x.ai; frame-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'",
      },
    },
    bundle: {
      active: true,
      targets: ["deb", "appimage"],
      icon: ["icons/32x32.png", "icons/128x128.png", "icons/128x128@2x.png", "icons/icon.png"],
      resources: {
        "resources/agent-hub": "agent-hub",
        "resources/dist": "dist",
        "resources/runtime": "runtime",
      },
      linux: {
        deb: { depends: ["xdg-utils"] },
      },
    },
  };
  await writeFile(join(stage, "tauri.conf.json"), `${JSON.stringify(linuxConfig, null, 2)}\n`);

  const nodeArch = arch === "amd64" ? "x64" : "arm64";
  const dockerfile = `FROM ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \\
    ca-certificates curl git xz-utils build-essential pkg-config file patchelf \\
    golang-go libsqlite3-dev \\
    libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev \\
    librsvg2-dev libssl-dev libxdo-dev libsoup-3.0-dev \\
    && rm -rf /var/lib/apt/lists/*
RUN curl -fsSL "https://nodejs.org/dist/v22.22.0/node-v22.22.0-linux-${nodeArch}.tar.xz" \\
    | tar -xJ -C /usr/local --strip-components=1
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal
ENV PATH="/root/.local/bin:/root/.cargo/bin:\${PATH}"
RUN npm install -g @tauri-apps/cli@^2.10
RUN rustc -vV && cargo --version && tauri --version && node --version

# Build standalone portable Linux runtime (Python 3.13 + Matrix Synapse + fallback node)
RUN curl -LsSf https://astral.sh/uv/install.sh | sh
RUN uv python install 3.13 \\
    && PY_BIN="$(uv python find 3.13)" \\
    && PY_HOME="$(dirname "$(dirname "$(readlink -f "$PY_BIN")")")" \\
    && mkdir -p /opt/clovy-runtime/python /opt/clovy-runtime/synapse/bin /opt/clovy-runtime/synapse/lib/python3.13 /opt/clovy-runtime/bin \\
    && cp -a "$PY_HOME/bin" "$PY_HOME/lib" /opt/clovy-runtime/python/ \\
    && rm -rf /opt/clovy-runtime/python/lib/python3.13/test \\
              /opt/clovy-runtime/python/lib/python3.13/idlelib \\
              /opt/clovy-runtime/python/lib/python3.13/tkinter \\
              /opt/clovy-runtime/python/lib/python3.13/ensurepip \\
              /opt/clovy-runtime/python/lib/python3.13/turtledemo \\
    && find /opt/clovy-runtime/python -name __pycache__ -type d -exec rm -rf {} + \\
    && uv venv --python 3.13 /tmp/synapse-venv \\
    && uv pip install --python /tmp/synapse-venv/bin/python matrix-synapse \\
    && cp -a /tmp/synapse-venv/lib/python3.13/site-packages /opt/clovy-runtime/synapse/lib/python3.13/site-packages \\
    && find /opt/clovy-runtime/synapse -name __pycache__ -type d -exec rm -rf {} + \\
    && rm -rf /tmp/synapse-venv \\
    && printf '#!/bin/sh\\nDIR="$(cd "$(dirname "$0")" && pwd)"\\nPY_HOME="$(cd "$DIR/../../python" && pwd)"\\nSITE="$(cd "$DIR/../lib/python3.13/site-packages" && pwd)"\\nexport PYTHONHOME="$PY_HOME"\\nexport PYTHONPATH="$SITE\${PYTHONPATH:+:$PYTHONPATH}"\\nexec "$PY_HOME/bin/python3.13" "$@"\\n' > /opt/clovy-runtime/synapse/bin/python \\
    && chmod 0755 /opt/clovy-runtime/synapse/bin/python \\
    && cp -f /usr/local/bin/node /opt/clovy-runtime/bin/node \\
    && chmod 0755 /opt/clovy-runtime/bin/node \\
    && env -i PATH=/usr/bin:/bin /opt/clovy-runtime/python/bin/python3 --version \\
    && env -i PATH=/usr/bin:/bin /opt/clovy-runtime/synapse/bin/python -c "import synapse.app.homeserver, sqlite3, ssl; print('LINUX_SYNAPSE_OK')"

RUN GOTOOLCHAIN=auto git clone --depth 1 https://github.com/beeper/chatgpt-dots.git /tmp/chatgpt-dots \\
    && cd /tmp/chatgpt-dots \\
    && GOTOOLCHAIN=auto CGO_ENABLED=1 go build -o /opt/clovy-runtime/chatgpt-dots ./cmd/chatgpt-dots \\
    && chmod 0755 /opt/clovy-runtime/chatgpt-dots \\
    && rm -rf /tmp/chatgpt-dots

WORKDIR /work
`;
  const imageTag = `clovy-linux-builder:${arch}`;
  await writeFile(join(stage, "Dockerfile"), dockerfile);

  console.log(`Building Docker builder image ${imageTag} (${platform})...`);
  await run("docker", [
    "build",
    "--progress=plain",
    "--platform",
    platform,
    "-t",
    imageTag,
    "-f",
    join(stage, "Dockerfile"),
    stage,
  ]);

  await rm(outDir, { recursive: true, force: true });
  await mkdir(outDir, { recursive: true });

  console.log(`Building Clovy Linux (${arch}) .deb + .AppImage inside Docker...`);
  const appImageArch = arch === "amd64" ? "amd64" : "aarch64";
  const buildCmd = [
    "set -euo pipefail",
    "cp -a /src/. /work/",
    "mkdir -p /work/resources/runtime",
    "cp -a /opt/clovy-runtime/. /work/resources/runtime/",
    "export CARGO_TARGET_DIR=/tmp/target",
    "export APPIMAGE_EXTRACT_AND_RUN=1",
    "export NO_STRIP=true",
    "tauri build --config /work/tauri.conf.json --bundles deb",
    "cp -a /tmp/target/release/bundle/deb/*.deb /out/",
    "if ! tauri build --config /work/tauri.conf.json --bundles appimage; then",
    "  TOOLS=/tmp/target/release/bundle/appimage/tools",
    '  for f in "$TOOLS"/*.AppImage; do dd if=/dev/zero of="$f" bs=1 count=3 seek=8 conv=notrunc 2>/dev/null || true; done',
    `  LDAI_OUTPUT="/out/Clovy_${baseConfig.version}_${appImageArch}.AppImage" "$TOOLS"/linuxdeploy-[0-9a-f]*-*.AppImage --appimage-extract-and-run --verbosity 1 --appdir /tmp/target/release/bundle/appimage/Clovy.AppDir --plugin gtk --output appimage`,
    "else",
    "  cp -a /tmp/target/release/bundle/appimage/*.AppImage /out/",
    "fi",
    "ls -lh /out/",
  ].join("\n");

  await run("docker", [
    "run",
    "--rm",
    "--platform",
    platform,
    "-v",
    `${stage}:/src:ro`,
    "-v",
    `${outDir}:/out`,
    "-v",
    `clovy-cargo-target-${arch}:/tmp/target`,
    "-v",
    `clovy-cargo-registry:/root/.cargo/registry`,
    imageTag,
    "bash",
    "-c",
    buildCmd,
  ]);

  console.log(`\nLinux (${arch}) build complete! Artifacts in:\n  ${outDir}`);
}

main().catch((error) => {
  console.error(error instanceof Error ? error.message : error);
  process.exitCode = 1;
});
