// Helpers for scripts/release.mjs and the packagers, kept apart so they can be tested.
import { existsSync, readdirSync } from "node:fs";
import { join } from "node:path";

export const REPO = "Open-Computer-AI/clovy";

export function checkVersion(version) {
  if (!/^\d+\.\d+\.\d+$/.test(version ?? "")) {
    throw new Error(`Give the version as X.Y.Z, for example 0.2.0 (got "${version ?? ""}").`);
  }
}

/**
 * Entries of the Mac update archive that the updater would unpack wrongly. It
 * drops the first path part of every entry, so anything outside Clovy.app, and
 * the "._" metadata files macOS tar adds, land on the unpack folder itself.
 */
export function unsafeUpdateEntries(names) {
  if (!names.some((name) => name === "Clovy.app" || name === "Clovy.app/"))
    return ["(no Clovy.app)"];
  return names.filter((name) => {
    const inside = name === "Clovy.app" || name.startsWith("Clovy.app/");
    const base = name.replace(/\/$/, "").split("/").pop();
    return !inside || base.startsWith("._");
  });
}

/**
 * The version to release: the one given, or else the next patch after the
 * current one (--upload-only with none given finishes the current version).
 */
export function releaseVersion(given, current, uploadOnly) {
  if (given) return given;
  if (uploadOnly) return current;
  const [major, minor, patch] = current.split(".").map(Number);
  return `${major}.${minor}.${patch + 1}`;
}

/** True when version a is higher than version b (both X.Y.Z). */
export function isNewer(a, b) {
  const [x, y] = [a, b].map((v) => v.split(".").map(Number));
  for (let i = 0; i < 3; i++) if (x[i] !== y[i]) return x[i] > y[i];
  return false;
}

/** True when a git remote URL points at REPO. */
export function originIsRepo(url) {
  const path = url
    .trim()
    .replace(/^(https:\/\/github\.com\/|git@github\.com:)/, "")
    .replace(/\.git$/, "");
  return path.toLowerCase() === REPO.toLowerCase();
}

/** Everything that stops a release, as messages. Empty means go. */
export function preflight(facts) {
  const { branch, dirty, behind, ahead, tagExists, tagAtHead, uploadOnly } = facts;
  const { originOk, ghReady, version, current } = facts;
  const tag = `v${version}`;
  const problems = [];
  if (branch !== "main")
    problems.push(`Switch to main first (you are on ${branch || "no branch"}).`);
  if (dirty) problems.push("Commit or stash your changes first, so the release matches a commit.");
  if (behind > 0) problems.push(`Pull first: main is ${behind} commit(s) behind origin/main.`);
  if (!originOk) problems.push(`The origin remote must be github.com/${REPO}.`);
  if (!ghReady) problems.push(`Run gh auth login with an account that can see ${REPO}.`);
  if (uploadOnly) {
    if (!tagExists) problems.push(`There is no tag ${tag} yet; run without --upload-only.`);
    else if (!tagAtHead)
      problems.push(`Check out ${tag} first: --upload-only publishes the tagged commit.`);
  } else {
    if (tagExists) {
      problems.push(
        "That tag already exists. Use a new version, or --upload-only to finish its upload.",
      );
    } else if (!isNewer(version, current)) {
      problems.push(`Use a version higher than ${current}.`);
    }
    if (ahead > 0)
      problems.push(
        `Push first: ${ahead} local commit(s) are not on GitHub and would ship unreviewed.`,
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

/** The five installers; macArch is the build Mac's chip (process.arch). */
export function installerPaths(root, version, macArch = "arm64") {
  const release = join(root, ".mossline", "release");
  const dmgArch = macArch === "arm64" ? "aarch64" : macArch;
  return [
    join(release, "dmg", `Clovy_${version}_${dmgArch}.dmg`),
    join(release, "linux-arm64", `Clovy_${version}_arm64.deb`),
    join(release, "linux-arm64", `Clovy_${version}_aarch64.AppImage`),
    join(release, "linux-amd64", `Clovy_${version}_amd64.deb`),
    join(release, "linux-amd64", `Clovy_${version}_amd64.AppImage`),
  ];
}

/**
 * The files the app's updater downloads, one per platform it can update on.
 * macOS updates from a .tar.gz of Clovy.app; Linux only from the AppImage
 * (a .deb install cannot update itself).
 */
export function updateFiles(root, version, macArch = "arm64") {
  const release = join(root, ".mossline", "release");
  const macTarget = macArch === "arm64" ? "aarch64" : "x86_64";
  const dmgArch = macArch === "arm64" ? "aarch64" : macArch;
  return [
    {
      platform: `darwin-${macTarget}`,
      file: join(release, "macos", `Clovy_${version}_${dmgArch}.app.tar.gz`),
    },
    {
      platform: "linux-aarch64",
      file: join(release, "linux-arm64", `Clovy_${version}_aarch64.AppImage`),
    },
    {
      platform: "linux-x86_64",
      file: join(release, "linux-amd64", `Clovy_${version}_amd64.AppImage`),
    },
  ];
}

/** latest.json for the app's updater: where each platform's signed file is. */
export function updateManifest({ version, date, signed }) {
  const base = `https://github.com/${REPO}/releases`;
  const platforms = {};
  for (const { platform, file, signature } of signed) {
    if (!signature) throw new Error(`${file} has no update signature.`);
    const name = file.split(/[\\/]/).pop();
    platforms[platform] = { signature, url: `${base}/download/v${version}/${name}` };
  }
  return {
    version,
    notes: `${base}/tag/v${version}`,
    pub_date: date.toISOString(),
    platforms,
  };
}

/**
 * What a built bundle must not hold now that Clovy is one Rust process: an
 * `agent-hub` or `runtime` folder, or anything named `python3*`, anywhere
 * under `dir`. Paths are relative to `dir`, in walk order; symlinks are not
 * followed. A missing `dir` holds nothing.
 */
export function bundleLeftovers(dir) {
  const found = [];
  if (!existsSync(dir)) return found;
  const walk = (folder, prefix) => {
    const entries = readdirSync(folder, { withFileTypes: true }).sort((a, b) =>
      a.name < b.name ? -1 : a.name > b.name ? 1 : 0,
    );
    for (const entry of entries) {
      const path = prefix ? `${prefix}/${entry.name}` : entry.name;
      if (entry.name === "agent-hub" || entry.name === "runtime" || /^python3/i.test(entry.name))
        found.push(path);
      if (entry.isDirectory()) walk(join(folder, entry.name), path);
    }
  };
  walk(dir, "");
  return found;
}
