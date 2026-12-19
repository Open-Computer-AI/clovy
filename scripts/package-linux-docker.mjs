#!/usr/bin/env node
/**
 * Builds standalone Linux (.deb + .AppImage) packages for Clovy using Docker
 * (ubuntu:24.04) so macOS hosts can produce Linux installers locally. Clovy is
 * one Rust process: the packages hold no Python, runtime or Agent Hub, and the
 * build fails if they do.
 *
 * Usage:
 *   node scripts/package-linux-docker.mjs arm64
 *   node scripts/package-linux-docker.mjs amd64
 */
import { spawn } from "node:child_process";
import { access, cp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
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
  await cp(join(root, "dist"), join(stage, "resources", "dist"), { recursive: true });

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
        "resources/dist": "dist",
      },
      linux: {
        appimage: { bundleMediaFramework: true },
        deb: {
          depends: [
            "xdg-utils",
            "gstreamer1.0-plugins-good",
            "gstreamer1.0-plugins-bad",
            "gstreamer1.0-nice",
          ],
        },
      },
    },
  };
  await writeFile(join(stage, "tauri.conf.json"), `${JSON.stringify(linuxConfig, null, 2)}\n`);

  const nodeArch = arch === "amd64" ? "x64" : "arm64";
  const dockerfile = `FROM ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \\
    ca-certificates curl git xz-utils build-essential pkg-config file patchelf \\
    gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-nice \\
    libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev \\
    librsvg2-dev libssl-dev libxdo-dev libsoup-3.0-dev \\
    && rm -rf /var/lib/apt/lists/*
RUN curl -fsSL "https://nodejs.org/dist/v22.22.0/node-v22.22.0-linux-${nodeArch}.tar.xz" \\
    | tar -xJ -C /usr/local --strip-components=1
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal
ENV PATH="/root/.local/bin:/root/.cargo/bin:\${PATH}"
RUN npm install -g @tauri-apps/cli@^2.10
RUN rustc -vV && cargo --version && tauri --version && node --version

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
    "export CARGO_TARGET_DIR=/tmp/target",
    "export APPIMAGE_EXTRACT_AND_RUN=1",
    "export NO_STRIP=true",
    // The target dir is a Docker volume reused by every release. Tauri copies
    // into its existing staging (appimage_deb, then the AppDir) without
    // emptying it, so empty both here; keep bundle/appimage/tools, the cached
    // linuxdeploy downloads.
    "rm -rf /tmp/target/release/bundle/deb /tmp/target/release/bundle/appimage_deb /tmp/target/release/bundle/appimage/Clovy.AppDir /tmp/target/release/bundle/appimage/*.AppImage",
    "tauri build --config /work/tauri.conf.json --bundles deb",
    "cp -a /tmp/target/release/bundle/deb/*.deb /out/",
    "if ! tauri build --config /work/tauri.conf.json --bundles appimage; then",
    "  TOOLS=/tmp/target/release/bundle/appimage/tools",
    '  for f in "$TOOLS"/*.AppImage; do dd if=/dev/zero of="$f" bs=1 count=3 seek=8 conv=notrunc 2>/dev/null || true; done',
    `  LDAI_OUTPUT="/out/Clovy_${baseConfig.version}_${appImageArch}.AppImage" "$TOOLS"/linuxdeploy-[0-9a-f]*-*.AppImage --appimage-extract-and-run --verbosity 1 --appdir /tmp/target/release/bundle/appimage/Clovy.AppDir --plugin gtk --plugin gstreamer --output appimage`,
    "else",
    "  cp -a /tmp/target/release/bundle/appimage/*.AppImage /out/",
    "fi",
    // Clovy is one Rust process: fail rather than ship Python or Agent Hub.
    "LEFT=$(find /tmp/target/release/bundle/deb /tmp/target/release/bundle/appimage/Clovy.AppDir \\( -name agent-hub -o -path '*/usr/lib/Clovy/runtime' -o -iname 'python3*' \\) -print || true)",
    'if [ -n "$LEFT" ]; then echo "Clovy bundle still holds Python or Agent Hub:"; echo "$LEFT"; exit 1; fi',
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
