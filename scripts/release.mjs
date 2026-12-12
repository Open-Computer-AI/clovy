#!/usr/bin/env node
// pnpm release X.Y.Z [--upload-only]
// Builds the macOS and Linux installers on this Mac, then tags the commit and
// publishes them as a GitHub Release on Open-Computer-AI/clovy.
import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  checkVersion,
  installerPaths,
  originIsRepo,
  preflight,
  REPO,
  setVersion,
} from "./release-lib.mjs";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const args = process.argv.slice(2);
const uploadOnly = args.includes("--upload-only");
const version = args.find((arg) => !arg.startsWith("--"));

const UNDO = "The version commit is local only. Undo it with: git reset --hard HEAD~1";

const git = (...gitArgs) => execFileSync("git", gitArgs, { cwd: root, encoding: "utf8" }).trim();

function step(command, commandArgs) {
  console.log(`\n$ ${command} ${commandArgs.join(" ")}`);
  const result = spawnSync(command, commandArgs, { cwd: root, stdio: "inherit" });
  if (result.status !== 0)
    throw new Error(`${command} ${commandArgs[0]} failed (exit ${result.status}).`);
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
    step("gh", ["release", "upload", tag, "--repo", REPO, "--clobber", ...installers]);
  } else {
    step("gh", [
      "release",
      "create",
      tag,
      "--repo",
      REPO,
      "--title",
      `Clovy ${version}`,
      "--generate-notes",
      ...installers,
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
