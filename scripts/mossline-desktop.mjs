import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { cp, mkdir, access, rm } from "node:fs/promises";
import { createServer } from "node:net";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));
const scratch = join(root, ".mossline", "native");
const target = join(root, ".mossline", "target");
const site = "http://127.0.0.1:1421";
const api = "http://127.0.0.1:4391";
/** Agent Hub's own port in the desktop app, behind Clovy's core on 4391. */
const hubPort = 4393;
const python = process.env.MOSS_PYTHON || "python3";
const service = resolve(root, process.env.MOSS_SERVICE || "agent-hub/inbox_server.py");
const vite = join(root, "node_modules", "vite", "bin", "vite.js");
const children = new Set();
let ending = false;

function managed(command, args, env = process.env) {
  const child = spawn(command, args, { cwd: root, env, stdio: "inherit" });
  const finished = new Promise((resolveExit, reject) => {
    child.once("error", reject);
    child.once("exit", (code, signal) => resolveExit(code ?? (signal ? 1 : 0)));
  });
  finished.catch(() => {});
  children.add(child);
  child.once("close", () => children.delete(child));
  return finished;
}

function cleanup() {
  ending = true;
  for (const child of children) {
    try {
      child.kill("SIGTERM");
    } catch {
      /* Child already exited. */
    }
  }
  if (children.size > 0) {
    const force = setTimeout(() => {
      for (const child of children) {
        try {
          child.kill("SIGKILL");
        } catch {
          /* Child already exited. */
        }
      }
    }, 2500);
    force.unref();
  }
}

async function checkPort(port) {
  await new Promise((ready, fail) => {
    const listener = createServer();
    listener.once("error", () => fail(new Error(`Loopback port ${port} is already in use.`)));
    listener.listen(port, "127.0.0.1", () => listener.close(ready));
  });
}

async function ready(url) {
  const expires = Date.now() + 15000;
  while (!ending && Date.now() < expires) {
    try {
      const response = await fetch(url, { signal: AbortSignal.timeout(750) });
      if (response.ok) {
        await response.body?.cancel();
        return;
      }
    } catch {
      /* The child is still binding its loopback listener. */
    }
    await new Promise((wait) => setTimeout(wait, 150));
  }
  throw new Error(`Local startup did not finish for ${url}`);
}

async function desktopExecutable() {
  const source = join(target, "debug", "mossline-desktop");
  if (process.platform !== "darwin") return source;
  const contents = join(root, ".mossline", "Clovy.app", "Contents");
  const executable = join(contents, "MacOS", "mossline-desktop");
  const resources = join(contents, "Resources");
  await mkdir(join(contents, "MacOS"), { recursive: true });
  await mkdir(resources, { recursive: true });
  await cp(join(root, "desktop", "Info.plist"), join(contents, "Info.plist"));
  await cp(join(root, "src-tauri", "icons", "icon.icns"), join(resources, "Clovy.icns"));
  await cp(source, executable);
  return executable;
}

async function run() {
  await access(vite);
  await access(service);
  await checkPort(1421);
  await checkPort(4391);
  if (!process.argv.includes("--browser")) {
    await mkdir(scratch, { recursive: true });
    // A copy only adds files: clear the staged source so a moved or deleted
    // module (slack.rs becoming slack/mod.rs) cannot linger and break the build.
    await rm(join(scratch, "src"), { recursive: true, force: true });
    await cp(join(root, "desktop"), scratch, { recursive: true });
    const lock = join(scratch, "Cargo.lock");
    try {
      await access(lock);
    } catch {
      await cp(join(root, "src-tauri", "Cargo.lock"), lock);
    }
    const env = {
      ...process.env,
      CARGO_TARGET_DIR: target,
      CARGO_BUILD_JOBS: process.env.CARGO_BUILD_JOBS || "1",
    };
    const built = await managed(
      "cargo",
      ["build", "--manifest-path", join(scratch, "Cargo.toml")],
      env,
    );
    if (built || ending) return built || 1;
  }
  const browser = process.argv.includes("--browser");
  const env = browser
    ? process.env
    : {
        ...process.env,
        MOSS_DOT_NATIVE_KEY: randomBytes(32).toString("hex"),
        // Clovy's core takes 4391 in front of Agent Hub on its own port.
        MOSS_HUB_PORT: "4391",
        MOSS_CORE_HUB_PORT: String(hubPort),
        // The core answers Dot and takes writes from Vite too.
        MOSS_FRONTEND_ORIGIN: site,
      };
  // Dot lives in Clovy's core, so the browser preview (Agent Hub alone) has no Dot.
  if (!browser) await checkPort(hubPort);
  const hubArgs = browser
    ? ["--port", "4391"]
    : ["--port", String(hubPort), "--public-port", "4391"];
  // CLOVY_IMESSAGE_CORE=1 moves Apple Messages into Clovy's core, so Agent Hub does not read it.
  const macMessages = !browser && process.env.CLOVY_IMESSAGE_CORE === "1" ? [] : ["--mac-messages"];
  const serve = managed(
    python,
    ["-B", service, ...hubArgs, "--frontend-origin", site, ...macMessages],
    env,
  );
  const preview = managed(process.execPath, [
    vite,
    "--host",
    "127.0.0.1",
    "--port",
    "1421",
    "--strictPort",
  ]);
  const services = Promise.race([serve, preview]).then((code) => {
    if (!ending) throw new Error(`A local service exited before Clovy (${code}).`);
    return code;
  });
  const hub = browser ? api : `http://127.0.0.1:${hubPort}`;
  await Promise.race([services, Promise.all([ready(site), ready(`${hub}/api/session`)])]);
  if (process.argv.includes("--browser")) {
    console.log(`Clovy in-app browser preview: ${site}`);
    return services;
  }
  return Promise.race([services, managed(await desktopExecutable(), [], env)]);
}

for (const signal of ["SIGINT", "SIGTERM"]) process.on(signal, cleanup);
try {
  process.exitCode = await run();
} catch (error) {
  console.error(error instanceof Error ? error.message : error);
  process.exitCode = 1;
} finally {
  cleanup();
}
