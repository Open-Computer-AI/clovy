#!/usr/bin/env node
/**
 * Builds a standalone packaged Clovy desktop bundle for the current OS:
 *   - macOS: Clovy.app + .dmg
 *   - Linux: .deb + .AppImage + .rpm
 *
 * Stages desktop/, dist/, and a clean agent-hub/ inside .mossline/package/
 * and invokes `tauri build` without mutating tracked files.
 */
import { spawn } from "node:child_process";
import {
  access,
  chmod,
  cp,
  mkdir,
  readdir,
  readFile,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));
const stage = join(root, ".mossline", "package");
// Use a space-free target dir so rustc proc-macro dylibs resolve cleanly even
// when the workspace path contains spaces (e.g. "Mossline Desktop").
const targetDir =
  process.env.CLOVY_CARGO_TARGET_DIR ||
  (process.platform === "win32"
    ? join(tmpdir(), "clovy-package-target")
    : "/tmp/clovy-package-target");
const outDir = join(root, ".mossline", "release");
const tauriBin = join(root, "node_modules", ".bin", "tauri");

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
  const entries = await readdir(src, { withFileTypes: true });
  for (const entry of entries) {
    const name = entry.name;
    if (
      name === "__pycache__" ||
      name === ".pytest_cache" ||
      name === ".DS_Store" ||
      name === "output" ||
      name === ".gitignore" ||
      name.startsWith("test_") ||
      name.endsWith(".patch") ||
      name.endsWith(".pyc") ||
      name.endsWith(".md")
    ) {
      continue;
    }
    await cp(join(src, name), join(dest, name), { recursive: true });
  }
}

async function main() {
  const args = process.argv.slice(2);
  const skipFrontend = args.includes("--skip-frontend");
  const targetArgIndex = args.indexOf("--bundles");
  const explicitBundles =
    targetArgIndex >= 0 && args[targetArgIndex + 1] ? args[targetArgIndex + 1].split(",") : null;

  if (!skipFrontend) {
    console.log("Building production frontend (dist/)...");
    await run("pnpm", ["build"], { cwd: root });
  }

  console.log("Staging standalone package workspace in .mossline/package/...");
  await rm(stage, { recursive: true, force: true });
  await mkdir(join(stage, "resources"), { recursive: true });
  await cp(join(root, "desktop"), stage, { recursive: true });
  await cp(join(root, "src-tauri", "Cargo.lock"), join(stage, "Cargo.lock"));

  // Tauri's macOS bundler places the icon at Contents/Resources/icon.icns;
  // desktop/Info.plist names it Clovy.icns for the dev launcher, so align it here.
  const infoPlistPath = join(stage, "Info.plist");
  const infoPlist = (await readFile(infoPlistPath, "utf8")).replace(
    "<string>Clovy.icns</string>",
    "<string>icon.icns</string>",
  );
  await writeFile(infoPlistPath, infoPlist);

  // Copy full multi-size icon set (new 5-petal green flower icon)
  for (const icon of [
    "32x32.png",
    "128x128.png",
    "128x128@2x.png",
    "icon.icns",
    "icon.ico",
    "icon.png",
  ]) {
    await cp(join(root, "src-tauri", "icons", icon), join(stage, "icons", icon));
  }

  await copyCleanAgentHub(join(root, "agent-hub"), join(stage, "resources", "agent-hub"));
  await cp(join(root, "dist"), join(stage, "resources", "dist"), { recursive: true });

  // Bundle local connector runtimes (chatgpt-dots-clovy + grokbot) when present
  // so fresh machines work out of the box without manual runtime setup.
  const defaultRuntimeSources =
    process.platform === "darwin"
      ? [
          join(homedir(), "Library", "Application Support", "Mossline", "runtime"),
          "/Applications/Clovy.app/Contents/Resources/runtime",
        ]
      : [join(homedir(), ".local", "share", "mossline", "runtime")];
  const runtimeCandidates = process.env.MOSS_RUNTIME_SOURCE
    ? [process.env.MOSS_RUNTIME_SOURCE, ...defaultRuntimeSources]
    : defaultRuntimeSources;
  let runtimeSource = runtimeCandidates[0];
  for (const candidate of runtimeCandidates) {
    try {
      await access(candidate);
      runtimeSource = candidate;
      break;
    } catch {
      /* Try next candidate. */
    }
  }
  const runtimeDest = join(stage, "resources", "runtime");
  let hasBundledRuntime = false;
  for (const item of ["chatgpt-dots-clovy", "grokbot"]) {
    const srcPath = join(runtimeSource, item);
    try {
      await access(srcPath);
      await mkdir(runtimeDest, { recursive: true });
      const destPath = join(runtimeDest, item);
      await cp(srcPath, destPath, { recursive: true });
      if (item === "grokbot") {
        const binPath = join(destPath, "node_modules", ".bin", "grokbot");
        await rm(binPath, { force: true });
        await writeFile(
          binPath,
          '#!/bin/sh\nexec node "$(dirname "$0")/../grokbotagent-cli/dist/cli.js" "$@"\n',
          "utf8",
        );
        await chmod(binPath, 0o755);
      }
      hasBundledRuntime = true;
    } catch {
      /* Optional runtime not present on this build host. */
    }
  }

  // Bundle portable standalone Python + Synapse site-packages on macOS so fresh
  // machines can run both Agent Hub and the local Dot Matrix bridge out of the box.
  if (process.platform === "darwin") {
    const synapseSrc = join(runtimeSource, "synapse");
    const synapsePythonLink = join(synapseSrc, "bin", "python");
    try {
      const pythonDest = join(runtimeDest, "python");
      const synapseDest = join(runtimeDest, "synapse");
      const prebundledPython = join(runtimeSource, "python");
      let pythonHomeSrc;
      try {
        await access(join(prebundledPython, "bin", "python3"));
        pythonHomeSrc = prebundledPython;
      } catch {
        const realPythonBin = await realpath(synapsePythonLink);
        pythonHomeSrc = resolve(realPythonBin, "..", "..");
      }
      await mkdir(pythonDest, { recursive: true });
      const skipPython = (p) =>
        !p.includes("/__pycache__") &&
        !p.includes("/lib/python3.13/test") &&
        !p.includes("/lib/python3.13/idlelib") &&
        !p.includes("/lib/python3.13/tkinter") &&
        !p.includes("/lib/python3.13/ensurepip") &&
        !p.includes("/lib/python3.13/turtledemo") &&
        !p.endsWith(".pyc");
      await cp(join(pythonHomeSrc, "bin"), join(pythonDest, "bin"), {
        recursive: true,
        filter: skipPython,
      });
      await cp(join(pythonHomeSrc, "lib"), join(pythonDest, "lib"), {
        recursive: true,
        filter: skipPython,
      });
      // Replace any broken/absolute symlinks in python/bin with relative ones
      await mkdir(join(synapseDest, "bin"), { recursive: true });
      await mkdir(join(synapseDest, "lib", "python3.13"), { recursive: true });
      await cp(
        join(synapseSrc, "lib", "python3.13", "site-packages"),
        join(synapseDest, "lib", "python3.13", "site-packages"),
        {
          recursive: true,
          filter: (p) => !p.includes("/__pycache__") && !p.endsWith(".pyc"),
        },
      );
      const synapseLauncher = join(synapseDest, "bin", "python");
      await writeFile(
        synapseLauncher,
        [
          "#!/bin/sh",
          'DIR="$(cd "$(dirname "$0")" && pwd)"',
          'PY_HOME="$(cd "$DIR/../../python" && pwd)"',
          'SITE="$(cd "$DIR/../lib/python3.13/site-packages" && pwd)"',
          'export PYTHONHOME="$PY_HOME"',
          'export PYTHONPATH="$SITE${PYTHONPATH:+:$PYTHONPATH}"',
          'exec "$PY_HOME/bin/python3.13" "$@"',
          "",
        ].join("\n"),
        "utf8",
      );
      await chmod(synapseLauncher, 0o755);
      hasBundledRuntime = true;
    } catch (err) {
      console.warn("Skipping portable Synapse bundle:", err instanceof Error ? err.message : err);
    }

    // Bundle standalone `node` binary as a fallback (placed at the end of PATH)
    // so Grok Bot & Slack live socket work on fresh Macs without Node installed.
    // Prefer the slimmer arch-specific runtimeSource/bin/node (~108 MB) over
    // a fat universal host node binary (~233 MB) when available.
    try {
      const nodeBinDir = join(runtimeDest, "bin");
      await mkdir(nodeBinDir, { recursive: true });
      const nodeDest = join(nodeBinDir, "node");
      const prebundledNode = join(runtimeSource, "bin", "node");
      let nodeSrc = process.execPath;
      try {
        await access(prebundledNode);
        nodeSrc = prebundledNode;
      } catch {
        /* Fall back to host process.execPath. */
      }
      await cp(nodeSrc, nodeDest);
      await chmod(nodeDest, 0o755);
      hasBundledRuntime = true;
    } catch (err) {
      console.warn("Skipping fallback node binary:", err instanceof Error ? err.message : err);
    }
  }

  const baseConfig = JSON.parse(await readFile(join(root, "desktop", "tauri.conf.json"), "utf8"));
  const defaultBundles =
    process.platform === "darwin"
      ? ["app", "dmg"]
      : process.platform === "linux"
        ? ["deb", "appimage", "rpm"]
        : "all";

  const packagedConfig = {
    ...baseConfig,
    build: {
      frontendDist: "resources/dist",
    },
    app: {
      ...baseConfig.app,
      security: {
        csp: "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' data: blob:; worker-src 'self' blob:; font-src 'self'; connect-src 'self' http://127.0.0.1:* ws://127.0.0.1:* wss://api.x.ai; frame-src 'self' http://localhost:*; object-src 'none'; base-uri 'none'; frame-ancestors 'none'",
      },
    },
    bundle: {
      active: true,
      targets: explicitBundles ?? defaultBundles,
      icon: [
        "icons/32x32.png",
        "icons/128x128.png",
        "icons/128x128@2x.png",
        "icons/icon.icns",
        "icons/icon.ico",
      ],
      resources: {
        "resources/agent-hub": "agent-hub",
        "resources/dist": "dist",
        ...(hasBundledRuntime ? { "resources/runtime": "runtime" } : {}),
      },
      macOS: {
        minimumSystemVersion: "13.0",
        signingIdentity: "-",
        entitlements: "entitlements.plist",
      },
      linux: {
        deb: {
          depends: ["python3", "xdg-utils"],
        },
        rpm: {
          depends: ["python3", "xdg-utils"],
        },
      },
    },
  };

  const configPath = join(stage, "tauri.conf.json");
  await writeFile(configPath, `${JSON.stringify(packagedConfig, null, 2)}\n`);

  if (process.platform === "darwin") {
    // Eject any previously mounted Clovy DMG so bundle_dmg.sh never collides with /Volumes/Clovy.
    await run("diskutil", ["eject", "/Volumes/Clovy"], { stdio: "ignore" }).catch(() => {});
  }
  console.log(
    `Running Tauri bundle build for ${process.platform} (${JSON.stringify(packagedConfig.bundle.targets)})...`,
  );
  await run(tauriBin, ["build", "--config", configPath], {
    cwd: stage,
    env: {
      ...process.env,
      CARGO_TARGET_DIR: targetDir,
      CARGO_BUILD_JOBS: process.env.CARGO_BUILD_JOBS || "1",
      CARGO_PROFILE_RELEASE_STRIP: process.env.CARGO_PROFILE_RELEASE_STRIP || "none",
    },
  });

  const bundleDir = resolve(targetDir, "release", "bundle");
  await mkdir(outDir, { recursive: true });
  for (const sub of await readdir(bundleDir)) {
    await rm(join(outDir, sub), { recursive: true, force: true });
    await cp(join(bundleDir, sub), join(outDir, sub), { recursive: true });
  }
  console.log(`\nPackage build complete! Artifacts are in:\n  ${outDir}`);
}

main().catch((error) => {
  console.error(error instanceof Error ? error.message : error);
  process.exitCode = 1;
});
