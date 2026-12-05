import { beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({ invoke: vi.fn() }));

vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }));

import {
  cancelDevice,
  deviceLine,
  deviceStatus,
  importLocal,
  localAccount,
  needsSignInSoon,
  openDevicePage,
  startDevice,
} from "../mossline/dotSignIn";

describe("Dot sign-in copy", () => {
  it("tells the person what to do at each step", () => {
    expect(deviceLine({ state: "pending", code: "ABCD-1234" })).toBe(
      "Enter this code on the OpenAI page. Waiting for you to approve.",
    );
    expect(deviceLine({ state: "expired" })).toBe("The code expired. Start again.");
    expect(deviceLine({ state: "failed", detail: "Could not reach ChatGPT." })).toBe(
      "Could not reach ChatGPT.",
    );
    expect(deviceLine({ state: "failed" })).toBe("ChatGPT sign-in did not finish. Try again.");
    expect(deviceLine({ state: "linked", added: true })).toBe(
      "That was a different ChatGPT account, so Clovy added it as a new account.",
    );
    expect(deviceLine({ state: "linked", added: false })).toBe("");
    expect(deviceLine({ state: "idle" })).toBe("");
  });

  it("keeps copy free of dashes and capitals runs", () => {
    for (const status of [
      { state: "pending" },
      { state: "expired" },
      { state: "linked", added: true },
    ] as const) {
      const copy = deviceLine(status).replace(/ChatGPT|OpenAI/g, "");
      expect(copy).not.toMatch(/[–—]|[A-Z]{3,}/);
    }
  });

  it("spots an account Clovy could not renew", () => {
    expect(needsSignInSoon("Sign in again soon. Clovy could not renew this ChatGPT sign-in.")).toBe(
      true,
    );
    expect(needsSignInSoon("Syncing through the local Dots bridge.")).toBe(false);
    expect(needsSignInSoon(undefined)).toBe(false);
  });
});

describe("Dot sign-in commands", () => {
  beforeEach(() => mocks.invoke.mockReset());

  it("asks the desktop shell and reads its JSON", async () => {
    mocks.invoke.mockResolvedValueOnce('{"email": "me@example.com", "linked": false}');
    expect(await localAccount()).toEqual({ email: "me@example.com", linked: false });
    expect(mocks.invoke).toHaveBeenLastCalledWith("dot_local_account");

    mocks.invoke.mockResolvedValueOnce('{"loginId": "l", "added": true}');
    expect(await importLocal()).toEqual({ added: true });
    expect(mocks.invoke).toHaveBeenLastCalledWith("dot_import");

    mocks.invoke.mockResolvedValueOnce(
      '{"code": "ABCD-1234", "url": "https://auth.openai.com/codex/device"}',
    );
    expect(await startDevice()).toEqual({
      code: "ABCD-1234",
      url: "https://auth.openai.com/codex/device",
    });
    expect(mocks.invoke).toHaveBeenLastCalledWith("dot_device_start");

    mocks.invoke.mockResolvedValueOnce('{"state": "pending", "code": "ABCD-1234"}');
    expect(await deviceStatus()).toEqual({ state: "pending", code: "ABCD-1234" });
    expect(mocks.invoke).toHaveBeenLastCalledWith("dot_device_status");

    mocks.invoke.mockResolvedValueOnce('{"state": "pending", "code": "ABCD-1234"}');
    await openDevicePage();
    expect(mocks.invoke).toHaveBeenLastCalledWith("dot_device_open");

    mocks.invoke.mockResolvedValueOnce('{"state": "idle"}');
    await cancelDevice();
    expect(mocks.invoke).toHaveBeenLastCalledWith("dot_device_cancel");
  });

  it("treats a missing local account as none", async () => {
    mocks.invoke.mockResolvedValueOnce("{}");
    expect(await localAccount()).toEqual({});
    mocks.invoke.mockRejectedValueOnce("The local Dot service is unavailable.");
    expect(await localAccount()).toEqual({});
  });

  it("passes the shell's reason through as an error", async () => {
    mocks.invoke.mockRejectedValueOnce(
      "ChatGPT did not accept this sign-in. Try Sign in another way.",
    );
    await expect(importLocal()).rejects.toThrow(
      "ChatGPT did not accept this sign-in. Try Sign in another way.",
    );
  });
});
