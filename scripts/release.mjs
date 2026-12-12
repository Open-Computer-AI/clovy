#!/usr/bin/env node
// pnpm release X.Y.Z [--upload-only]
// Builds the macOS and Linux installers on this Mac, then tags the commit and
// publishes them as a GitHub Release on Open-Computer-AI/clovy.
import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { checkVersion, installerPaths, preflight, REPO, setVersion } from "./release-lib.mjs";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const args = process.argv.slice(2);
const uploadOnly = args.includes("--upload-only");
const version = args.find((arg) => !arg.startsWith("--"));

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
  const problems = preflight({
    branch: git("branch", "--show-current"),
    dirty: git("status", "--porcelain") !== "",
    behind: Number(git("rev-list", "--count", "HEAD..origin/main")),
    tagExists: git("tag", "-l", tag) !== "",
    uploadOnly,
  });
  if (problems.length) {
    for (const problem of problems) console.error(`✗ ${problem.replace("v<version>", tag)}`);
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
      console.error(
        "Build failed; the version commit is local only. Undo it with: git reset --hard HEAD~1",
      );
      process.exit(1);
    }
  }

  const installers = installerPaths(root, version);
  const missing = installers.filter((file) => !existsSync(file) || statSync(file).size === 0);
  if (missing.length) {
    console.error(`✗ Missing installers:\n  ${missing.join("\n  ")}`);
    process.exit(1);
  }

  if (!uploadOnly) {
    git("tag", tag);
    step("git", ["push", "origin", "main", tag]);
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
