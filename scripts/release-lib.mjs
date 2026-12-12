// Pure helpers for scripts/release.mjs, kept apart so they can be tested.
import { join } from "node:path";

export const REPO = "Open-Computer-AI/clovy";

export function checkVersion(version) {
  if (!/^\d+\.\d+\.\d+$/.test(version ?? "")) {
    throw new Error(`Give the version as X.Y.Z, for example 0.2.0 (got "${version ?? ""}").`);
  }
}

/** Everything that stops a release, as messages. Empty means go. */
export function preflight({ branch, dirty, behind, tagExists, uploadOnly }) {
  const problems = [];
  if (branch !== "main")
    problems.push(`Switch to main first (you are on ${branch || "no branch"}).`);
  if (dirty) problems.push("Commit or stash your changes first, so the release matches a commit.");
  if (behind > 0) problems.push(`Pull first: main is ${behind} commit(s) behind origin/main.`);
  if (uploadOnly && !tagExists)
    problems.push("There is no tag v<version> yet; run without --upload-only.");
  if (!uploadOnly && tagExists) {
    problems.push(
      "That tag already exists. Use a new version, or --upload-only to finish its upload.",
    );
  }
  return problems;
}

function replaceOnce(text, pattern, replacement, what) {
  if (!pattern.test(text)) throw new Error(`Could not find the version in ${what}.`);
  return text.replace(pattern, replacement);
}

/** Set the app version in the desktop config files (text in, text out). */
export function setVersion({ tauriConf, cargoToml, cargoLock }, version) {
  return {
    tauriConf: replaceOnce(
      tauriConf,
      /("version"\s*:\s*")[^"]*(")/,
      `$1${version}$2`,
      "tauri.conf.json",
    ),
    cargoToml: replaceOnce(
      cargoToml,
      /(\[package\][^[]*?\nversion\s*=\s*")[^"]*(")/,
      `$1${version}$2`,
      "Cargo.toml",
    ),
    cargoLock:
      cargoLock === undefined
        ? undefined
        : replaceOnce(
            cargoLock,
            /(name = "mossline-desktop"\nversion = ")[^"]*(")/,
            `$1${version}$2`,
            "Cargo.lock",
          ),
  };
}

export function installerPaths(root, version) {
  const release = join(root, ".mossline", "release");
  return [
    join(release, "dmg", `Clovy_${version}_aarch64.dmg`),
    join(release, "linux-arm64", `Clovy_${version}_arm64.deb`),
    join(release, "linux-arm64", `Clovy_${version}_aarch64.AppImage`),
    join(release, "linux-amd64", `Clovy_${version}_amd64.deb`),
    join(release, "linux-amd64", `Clovy_${version}_amd64.AppImage`),
  ];
}
