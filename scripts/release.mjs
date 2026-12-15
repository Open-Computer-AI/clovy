#!/usr/bin/env node
// pnpm release [X.Y.Z] [--upload-only]   (no version: the next patch, e.g. 0.2.1 -> 0.2.2)
// Builds the macOS and Linux installers on this Mac, then tags the commit and
// publishes them as a GitHub Release on Open-Computer-AI/clovy.
// It also signs the app update files (Clovy.app as .tar.gz, the AppImages)
// with ~/.tauri/clovy-updater.key and uploads latest.json, which installed
// copies of Clovy read to offer "Update to X.Y.Z".
import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  checkVersion,
  installerPaths,
  originIsRepo,
  releaseVersion,
  unsafeUpdateEntries,
  preflight,
  REPO,
  setVersion,
  updateFiles,
  updateManifest,
} from "./release-lib.mjs";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const args = process.argv.slice(2);
const uploadOnly = args.includes("--upload-only");
const version = releaseVersion(
  args.find((arg) => !arg.startsWith("--")),
  JSON.parse(readFileSync(join(root, "desktop", "tauri.conf.json"), "utf8")).version,
  uploadOnly,
);

const UNDO = "The version commit is local only. Undo it with: git reset --hard HEAD~1";

// The updater key lives outside the repo; its password is in this Mac's Keychain.
const UPDATE_KEY = join(homedir(), ".tauri", "clovy-updater.key");
// Clovy isn't notarized, so macOS blocks a downloaded copy until it is allowed
// once. GitHub puts this above the generated changelog on each release page.
const MAC_FIRST_OPEN = `### Opening Clovy on a Mac for the first time

Clovy isn't notarized by Apple yet, so the first time you open it macOS says it can't verify Clovy.

1. Drag **Clovy** to **Applications** and open it. When the warning appears, press **Done**.
2. Open **System Settings → Privacy & Security**, scroll down to **Security**, and press **Open Anyway** next to the Clovy message. Confirm with your password or Touch ID.

You only do this once per Mac. Updates from inside Clovy install without it.`;

const git = (...gitArgs) => execFileSync("git", gitArgs, { cwd: root, encoding: "utf8" }).trim();

function step(command, commandArgs) {
  console.log(`\n$ ${command} ${commandArgs.join(" ")}`);
  const result = spawnSync(command, commandArgs, { cwd: root, stdio: "inherit" });
  if (result.status !== 0)
    throw new Error(`${command} ${commandArgs[0]} failed (exit ${result.status}).`);
}

/** Pack Clovy.app for the Mac updater, sign every update file, write latest.json. */
function signUpdates() {
  if (!existsSync(UPDATE_KEY)) {
    throw new Error(`The app update key is missing (${UPDATE_KEY}). Releases are signed with it.`);
  }
  const password = execFileSync(
    "/usr/bin/security",
    ["find-generic-password", "-a", "clovy-updater", "-s", "clovy-updater-key", "-w"],
    { encoding: "utf8" },
  ).trim();
  const files = updateFiles(root, version, process.arch);
  const mac = files[0].file;
  const macDir = dirname(mac);
  if (!existsSync(join(macDir, "Clovy.app")))
    throw new Error(`Clovy.app is missing from ${macDir}.`);
  // No macOS metadata ("._" files): the updater cannot unpack them.
  const packed = spawnSync(
    "tar",
    ["--no-mac-metadata", "--no-xattrs", "-czf", mac, "-C", macDir, "Clovy.app"],
    { cwd: root, env: { ...process.env, COPYFILE_DISABLE: "1" }, stdio: "inherit" },
  );
  if (packed.status !== 0) throw new Error("Could not pack Clovy.app for app updates.");
  // macOS tar hides "._" entries when listing, so read the archive with Python.
  const names = execFileSync(
    "/usr/bin/python3",
    ["-I", "-c", "import sys,tarfile;print('\\n'.join(tarfile.open(sys.argv[1]).getnames()))", mac],
    { encoding: "utf8", maxBuffer: 64 * 1024 * 1024 },
  )
    .split("\n")
    .filter(Boolean);
  const unsafe = unsafeUpdateEntries(names);
  if (unsafe.length)
    throw new Error(
      `The Mac update archive has entries the updater cannot unpack: ${unsafe.slice(0, 3).join(", ")}`,
    );
  const signed = files.map(({ platform, file }) => {
    const result = spawnSync(
      join(root, "node_modules", ".bin", "tauri"),
      ["signer", "sign", "-f", UPDATE_KEY, file],
      {
        cwd: root,
        env: { ...process.env, TAURI_SIGNING_PRIVATE_KEY_PASSWORD: password },
        stdio: "ignore",
      },
    );
    if (result.status !== 0) throw new Error(`Could not sign ${file} for app updates.`);
    return { platform, file, signature: readFileSync(`${file}.sig`, "utf8").trim() };
  });
  const manifest = join(root, ".mossline", "release", "latest.json");
  writeFileSync(
    manifest,
    `${JSON.stringify(updateManifest({ version, date: new Date(), signed }), null, 2)}\n`,
  );
  return [mac, manifest];
}

function main() {
  checkVersion(version);
  const tag = `v${version}`;
  git("fetch", "origin", "--tags", "--quiet");
  const tagged = git("tag", "-l", tag) !== "";
  const current = JSON.parse(
    readFileSync(join(root, "desktop", "tauri.conf.json"), "utf8"),
  ).version;
  const problems = preflight({
    branch: git("branch", "--show-current"),
    dirty: git("status", "--porcelain") !== "",
    behind: Number(git("rev-list", "--count", "HEAD..origin/main")),
    ahead: Number(git("rev-list", "--count", "origin/main..HEAD")),
    tagExists: tagged,
    tagAtHead: tagged && git("rev-list", "-n", "1", tag) === git("rev-parse", "HEAD"),
    uploadOnly,
    originOk: originIsRepo(git("remote", "get-url", "origin")),
    ghReady:
      spawnSync("gh", ["repo", "view", REPO, "--json", "name"], { stdio: "ignore" }).status === 0,
    version,
    current,
  });
  if (problems.length) {
    for (const problem of problems) console.error(`✗ ${problem}`);
    process.exit(1);
  }

  if (!uploadOnly) {
    const files = {
      tauriConf: join(root, "desktop", "tauri.conf.json"),
      cargoToml: join(root, "desktop", "Cargo.toml"),
      cargoLock: join(root, "desktop", "Cargo.lock"),
    };
    const hasLock = existsSync(files.cargoLock);
    const next = setVersion(
      {
        tauriConf: readFileSync(files.tauriConf, "utf8"),
        cargoToml: readFileSync(files.cargoToml, "utf8"),
        cargoLock: hasLock ? readFileSync(files.cargoLock, "utf8") : undefined,
      },
      version,
    );
    writeFileSync(files.tauriConf, next.tauriConf);
    writeFileSync(files.cargoToml, next.cargoToml);
    if (hasLock) writeFileSync(files.cargoLock, next.cargoLock);
    git("add", files.tauriConf, files.cargoToml, ...(hasLock ? [files.cargoLock] : []));
    git("commit", "-m", `Release ${tag}`);

    try {
      step(process.execPath, ["scripts/package-desktop.mjs"]);
      step(process.execPath, ["scripts/package-linux-docker.mjs", "arm64"]);
      step(process.execPath, ["scripts/package-linux-docker.mjs", "amd64"]);
    } catch (error) {
      console.error(`\n✗ ${error.message}`);
      console.error(UNDO);
      process.exit(1);
    }
  }

  const installers = installerPaths(root, version, process.arch);
  const missing = installers.filter((file) => !existsSync(file) || statSync(file).size === 0);
  if (missing.length) {
    console.error(`✗ Missing installers:\n  ${missing.join("\n  ")}`);
    if (!uploadOnly) console.error(UNDO);
    process.exit(1);
  }

  let updates;
  try {
    updates = signUpdates();
  } catch (error) {
    console.error(`✗ ${error.message}`);
    if (!uploadOnly) console.error(UNDO);
    process.exit(1);
  }

  if (!uploadOnly) git("tag", tag);
  // main and the tag reach GitHub together or not at all. --upload-only runs
  // this too, so it can finish a release whose push failed.
  try {
    step("git", ["push", "--atomic", "origin", "main", tag]);
  } catch (error) {
    console.error(`\n✗ ${error.message}`);
    console.error(
      `Nothing was pushed. Fix the push, then run: pnpm release ${version} --upload-only`,
    );
    process.exit(1);
  }
  const exists =
    spawnSync("gh", ["release", "view", tag, "--repo", REPO], { stdio: "ignore" }).status === 0;
  if (exists) {
    step("gh", ["release", "upload", tag, "--repo", REPO, "--clobber", ...installers, ...updates]);
  } else {
    step("gh", [
      "release",
      "create",
      tag,
      "--repo",
      REPO,
      "--title",
      `Clovy ${version}`,
      "--notes",
      MAC_FIRST_OPEN,
      "--generate-notes",
      ...installers,
      ...updates,
    ]);
  }
  console.log(`\n✓ Published https://github.com/${REPO}/releases/tag/${tag}`);
}

try {
  main();
} catch (error) {
  console.error(`✗ ${error instanceof Error ? error.message : error}`);
  process.exit(1);
}
