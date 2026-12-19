import { describe, expect, it } from "vitest";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  bundleLeftovers,
  checkVersion,
  installerPaths,
  isNewer,
  releaseVersion,
  unsafeUpdateEntries,
  originIsRepo,
  preflight,
  setVersion,
  updateFiles,
  updateManifest,
} from "../../scripts/release-lib.mjs";

const clean = {
  branch: "main",
  dirty: false,
  behind: 0,
  ahead: 0,
  tagExists: false,
  tagAtHead: false,
  uploadOnly: false,
  originOk: true,
  ghReady: true,
  version: "0.2.0",
  current: "0.1.0",
};

describe("pnpm release", () => {
  it("accepts only X.Y.Z versions", () => {
    expect(() => checkVersion("0.2")).toThrow(/X\.Y\.Z/);
    expect(() => checkVersion("v0.2.0")).toThrow(/X\.Y\.Z/);
    expect(() => checkVersion("0.2.0")).not.toThrow();
  });

  it("refuses unless the checkout matches what will be released", () => {
    expect(preflight(clean)).toEqual([]);
    expect(preflight({ ...clean, branch: "dev" })).toHaveLength(1);
    expect(preflight({ ...clean, dirty: true })).toHaveLength(1);
    expect(preflight({ ...clean, behind: 2 })).toHaveLength(1);
    expect(preflight({ ...clean, tagExists: true })).toHaveLength(1);
    expect(preflight({ ...clean, branch: "dev", dirty: true })).toHaveLength(2);
  });

  it("refuses a version that is not higher, unpushed commits, another origin or no gh", () => {
    expect(preflight({ ...clean, version: "0.1.0" })).toEqual([
      expect.stringMatching(/higher than 0\.1\.0/),
    ]);
    expect(preflight({ ...clean, version: "0.0.9" })).toHaveLength(1);
    expect(preflight({ ...clean, ahead: 1 })).toEqual([expect.stringMatching(/not on GitHub/)]);
    expect(preflight({ ...clean, originOk: false })).toEqual([
      expect.stringMatching(/Open-Computer-AI\/clovy/),
    ]);
    expect(preflight({ ...clean, ghReady: false })).toEqual([
      expect.stringMatching(/gh auth login/),
    ]);
  });

  it("compares versions by number", () => {
    expect(isNewer("0.10.0", "0.9.9")).toBe(true);
    expect(isNewer("1.0.0", "1.0.0")).toBe(false);
    expect(isNewer("0.1.9", "0.2.0")).toBe(false);
  });

  it("knows the Clovy origin in its usual spellings", () => {
    for (const url of [
      "https://github.com/Open-Computer-AI/clovy.git",
      "https://github.com/Open-Computer-AI/clovy",
      "git@github.com:Open-Computer-AI/clovy.git",
    ]) {
      expect(originIsRepo(url)).toBe(true);
    }
    expect(originIsRepo("https://github.com/open-software-network/os-clovy.git")).toBe(false);
  });

  it("lets --upload-only resume only from the tagged commit", () => {
    const resume = {
      ...clean,
      uploadOnly: true,
      tagExists: true,
      tagAtHead: true,
      version: "0.1.0",
    };
    expect(preflight({ ...resume, ahead: 1 })).toEqual([]);
    expect(preflight({ ...resume, tagAtHead: false })).toEqual([
      expect.stringMatching(/check out v0\.1\.0/i),
    ]);
  });

  it("lets --upload-only finish a release whose tag already exists", () => {
    expect(preflight({ ...clean, tagExists: true, tagAtHead: true, uploadOnly: true })).toEqual([]);
    expect(preflight({ ...clean, uploadOnly: true })).toEqual([expect.stringMatching(/no tag v/i)]);
  });

  it("changes only the version lines", () => {
    const tauriConf =
      '{\n  "productName": "Clovy",\n  "version": "0.1.0",\n  "identifier": "x"\n}\n';
    const cargoToml =
      '[package]\nname = "mossline-desktop"\nversion = "0.1.0"\n\n[dependencies]\ntauri = { version = "2.0.0" }\n';
    const cargoLock =
      '[[package]]\nname = "serde"\nversion = "0.1.0"\n\n[[package]]\nname = "mossline-desktop"\nversion = "0.1.0"\n';
    const next = setVersion({ tauriConf, cargoToml, cargoLock }, "0.2.0");
    expect(next.tauriConf).toBe(tauriConf.replace('"version": "0.1.0"', '"version": "0.2.0"'));
    expect(next.cargoToml).toBe(cargoToml.replace('version = "0.1.0"', 'version = "0.2.0"'));
    expect(next.cargoLock).toBe(
      cargoLock.replace(
        'name = "mossline-desktop"\nversion = "0.1.0"',
        'name = "mossline-desktop"\nversion = "0.2.0"',
      ),
    );
    expect(setVersion({ tauriConf, cargoToml }, "0.2.0").cargoLock).toBeUndefined();
  });

  it("names the Mac installer after the Mac's chip", () => {
    expect(installerPaths("/r", "0.2.0", "x64")[0]).toBe(
      "/r/.mossline/release/dmg/Clovy_0.2.0_x64.dmg",
    );
  });

  it("never hard-codes a version in the packaging scripts", () => {
    for (const file of ["scripts/package-linux-docker.mjs", "scripts/package-desktop.mjs"]) {
      expect(readFileSync(file, "utf8")).not.toMatch(/Clovy_\d+\.\d+\.\d+_/);
    }
  });

  it("empties the Linux bundle staging before Tauri reuses the cached target", () => {
    // The target dir lives on a Docker volume shared by every release, and
    // Tauri copies into an existing AppDir without emptying it, so runtimes
    // removed long ago (Node, the Go dots binary, Synapse) kept shipping.
    const source = readFileSync("scripts/package-linux-docker.mjs", "utf8");
    const wipe = source.indexOf(
      '"rm -rf /tmp/target/release/bundle/deb /tmp/target/release/bundle/appimage_deb /tmp/target/release/bundle/appimage/Clovy.AppDir /tmp/target/release/bundle/appimage/*.AppImage"',
    );
    expect(wipe).toBeGreaterThan(-1);
    expect(wipe).toBeLessThan(
      source.indexOf('"tauri build --config /work/tauri.conf.json --bundles deb"'),
    );
  });

  it("bundles no Python, no runtime and no Agent Hub", () => {
    // Clovy is one Rust process: the packaged app ships only its window files.
    for (const file of ["scripts/package-linux-docker.mjs", "scripts/package-desktop.mjs"]) {
      const source = readFileSync(file, "utf8");
      expect(source).not.toContain('"resources/agent-hub"');
      expect(source).not.toContain('"resources/runtime"');
      expect(source).not.toContain("copyCleanAgentHub");
      expect(source).not.toContain("clovy-runtime");
      expect(source).not.toContain("uv python install");
      expect(source).not.toContain("MOSS_PYTHON_HOME");
      expect(source).not.toContain("MOSS_RUNTIME_SOURCE");
      expect(source).not.toMatch(/depends:\s*\[[^\]]*"python3"/);
      expect(source).toContain('"resources/dist": "dist"');
    }
  });

  it("bundles GStreamer for native and Docker AppImages, including the fallback", () => {
    const docker = readFileSync("scripts/package-linux-docker.mjs", "utf8");
    for (const source of [docker, readFileSync("scripts/package-desktop.mjs", "utf8")]) {
      expect(source).toMatch(/appimage:\s*\{\s*bundleMediaFramework: true/);
    }
    expect(docker).toContain("--plugin gtk --plugin gstreamer --output appimage");
    for (const source of [docker, readFileSync(".github/workflows/release-desktop.yml", "utf8")]) {
      expect(source).toContain("gstreamer1.0-plugins-base");
      expect(source).toContain("gstreamer1.0-plugins-good");
      expect(source).toContain("gstreamer1.0-plugins-bad");
      expect(source).toContain("gstreamer1.0-nice");
    }
  });

  it("never disables WebKitGTK GPU compositing in the packaging layer", () => {
    // Issue 41: setting WEBKIT_DISABLE_DMABUF_RENDERER=1 for every Linux user
    // (as 0.2.11 did from the app) stops WebKitGTK compositing on GPU machines,
    // so typing lags everywhere. The app now sets it only where /dev/dri has no
    // usable render node; packaging must not re-impose it (or the stronger
    // WEBKIT_DISABLE_COMPOSITING_MODE) on the AppImage or .deb.
    for (const file of [
      "scripts/package-linux-docker.mjs",
      "scripts/package-desktop.mjs",
      ".github/workflows/release-desktop.yml",
    ]) {
      const source = readFileSync(file, "utf8");
      expect(source).not.toContain("WEBKIT_DISABLE_DMABUF_RENDERER");
      expect(source).not.toContain("WEBKIT_DISABLE_COMPOSITING_MODE");
    }
  });

  it("fails a build whose bundle still holds Python or Agent Hub", () => {
    const mac = readFileSync("scripts/package-desktop.mjs", "utf8");
    const check = mac.indexOf("bundleLeftovers(");
    expect(check).toBeGreaterThan(mac.indexOf("await run(tauriBin"));
    expect(check).toBeLessThan(mac.indexOf("await signApp("));
    const linux = readFileSync("scripts/package-linux-docker.mjs", "utf8");
    const leftover = linux.indexOf("Clovy bundle still holds");
    expect(leftover).toBeGreaterThan(linux.indexOf("--bundles appimage; then"));
    expect(leftover).toBeLessThan(linux.indexOf('"ls -lh /out/"'));
  });

  it("finds Python, a runtime and Agent Hub anywhere in a bundle", () => {
    const app = mkdtempSync(join(tmpdir(), "clovy-bundle-"));
    try {
      mkdirSync(join(app, "Contents", "Resources", "dist", "assets"), { recursive: true });
      writeFileSync(join(app, "Contents", "Resources", "dist", "index.html"), "");
      writeFileSync(join(app, "Contents", "Resources", "dist", "assets", "runtime-x.js"), "");
      expect(bundleLeftovers(app)).toEqual([]);
      mkdirSync(join(app, "Contents", "Resources", "agent-hub"));
      mkdirSync(join(app, "Contents", "Resources", "runtime", "python", "bin"), {
        recursive: true,
      });
      writeFileSync(
        join(app, "Contents", "Resources", "runtime", "python", "bin", "Python3.13"),
        "",
      );
      expect(bundleLeftovers(app)).toEqual([
        "Contents/Resources/agent-hub",
        "Contents/Resources/runtime",
        "Contents/Resources/runtime/python/bin/Python3.13",
      ]);
    } finally {
      rmSync(app, { recursive: true, force: true });
    }
  });

  it("names the five installers", () => {
    expect(installerPaths("/r", "0.2.0")).toEqual([
      "/r/.mossline/release/dmg/Clovy_0.2.0_aarch64.dmg",
      "/r/.mossline/release/linux-arm64/Clovy_0.2.0_arm64.deb",
      "/r/.mossline/release/linux-arm64/Clovy_0.2.0_aarch64.AppImage",
      "/r/.mossline/release/linux-amd64/Clovy_0.2.0_amd64.deb",
      "/r/.mossline/release/linux-amd64/Clovy_0.2.0_amd64.AppImage",
    ]);
  });
});

describe("app updates", () => {
  it("signs the Mac app archive and both AppImages", () => {
    expect(updateFiles("/repo", "0.3.0", "arm64")).toEqual([
      {
        platform: "darwin-aarch64",
        file: "/repo/.mossline/release/macos/Clovy_0.3.0_aarch64.app.tar.gz",
      },
      {
        platform: "linux-aarch64",
        file: "/repo/.mossline/release/linux-arm64/Clovy_0.3.0_aarch64.AppImage",
      },
      {
        platform: "linux-x86_64",
        file: "/repo/.mossline/release/linux-amd64/Clovy_0.3.0_amd64.AppImage",
      },
    ]);
  });

  it("points latest.json at this release's files with their signatures", () => {
    const manifest = updateManifest({
      version: "0.3.0",
      date: new Date("2026-12-13T10:00:00Z"),
      signed: [
        {
          platform: "darwin-aarch64",
          file: "/x/Clovy_0.3.0_aarch64.app.tar.gz",
          signature: "SIG-MAC",
        },
        { platform: "linux-x86_64", file: "/x/Clovy_0.3.0_amd64.AppImage", signature: "SIG-LINUX" },
      ],
    });
    expect(manifest).toEqual({
      version: "0.3.0",
      notes: "https://github.com/Open-Computer-AI/clovy/releases/tag/v0.3.0",
      pub_date: "2026-12-13T10:00:00.000Z",
      platforms: {
        "darwin-aarch64": {
          signature: "SIG-MAC",
          url: "https://github.com/Open-Computer-AI/clovy/releases/download/v0.3.0/Clovy_0.3.0_aarch64.app.tar.gz",
        },
        "linux-x86_64": {
          signature: "SIG-LINUX",
          url: "https://github.com/Open-Computer-AI/clovy/releases/download/v0.3.0/Clovy_0.3.0_amd64.AppImage",
        },
      },
    });
  });

  it("refuses an unsigned file", () => {
    expect(() =>
      updateManifest({
        version: "0.3.0",
        date: new Date(),
        signed: [{ platform: "linux-x86_64", file: "/x/a.AppImage", signature: "" }],
      }),
    ).toThrow(/signature/);
  });

  it("points the app at the latest release on GitHub, with the release key", () => {
    const conf = JSON.parse(readFileSync("desktop/tauri.conf.json", "utf8"));
    expect(conf.plugins.updater.endpoints).toEqual([
      "https://github.com/Open-Computer-AI/clovy/releases/latest/download/latest.json",
    ]);
    expect(conf.plugins.updater.pubkey).toMatch(/^[A-Za-z0-9+/=]{100,}$/);
  });
});

describe("choosing the version", () => {
  it("uses the next patch version when none is given", () => {
    expect(releaseVersion(undefined, "0.2.1", false)).toBe("0.2.2");
    expect(releaseVersion(undefined, "1.9.9", false)).toBe("1.9.10");
  });

  it("uses the given version as is", () => {
    expect(releaseVersion("0.3.0", "0.2.1", false)).toBe("0.3.0");
  });

  it("finishes the current version's upload when none is given with --upload-only", () => {
    expect(releaseVersion(undefined, "0.2.1", true)).toBe("0.2.1");
  });
});

describe("the Mac update archive", () => {
  it("accepts an archive of Clovy.app alone", () => {
    expect(unsafeUpdateEntries(["Clovy.app/", "Clovy.app/Contents/Info.plist"])).toEqual([]);
  });

  it("rejects macOS metadata files, which the updater cannot unpack", () => {
    expect(
      unsafeUpdateEntries(["Clovy.app/", "._Clovy.app", "Clovy.app/Contents/._Info.plist"]),
    ).toEqual(["._Clovy.app", "Clovy.app/Contents/._Info.plist"]);
  });

  it("rejects anything outside Clovy.app", () => {
    expect(unsafeUpdateEntries(["Clovy.app/", "notes.txt"])).toEqual(["notes.txt"]);
  });

  it("rejects an empty archive", () => {
    expect(unsafeUpdateEntries([])).toEqual(["(no Clovy.app)"]);
  });
});
