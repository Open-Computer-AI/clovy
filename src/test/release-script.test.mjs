import { describe, expect, it } from "vitest";
import { checkVersion, installerPaths, preflight, setVersion } from "../../scripts/release-lib.mjs";

const clean = { branch: "main", dirty: false, behind: 0, tagExists: false, uploadOnly: false };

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

  it("lets --upload-only finish a release whose tag already exists", () => {
    expect(preflight({ ...clean, tagExists: true, uploadOnly: true })).toEqual([]);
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
