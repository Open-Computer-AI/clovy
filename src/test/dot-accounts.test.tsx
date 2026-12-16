import { act, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AgentId, Connections } from "../mossline/model";
import { pretendPlatform } from "./pretend-platform";

const mocks = vi.hoisted(() => ({ invoke: vi.fn() }));

vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke, isTauri: () => true }));
vi.mock("../mossline/useInbox", () => ({ inboxRequest: vi.fn() }));

import { DotAccounts } from "../mossline/DotAccounts";

const signedOut = {
  dot: { label: "Sign in", ready: false, canRemove: true, dotNumber: 1 },
} as unknown as Connections;

function answer(command: string) {
  switch (command) {
    case "dot_local_account":
      return '{"email": "me@example.com", "linked": false}';
    case "dot_device_start":
      return '{"code": "ABCD-1234", "url": "https://auth.openai.com/codex/device"}';
    case "dot_device_status":
      return '{"state": "pending", "code": "ABCD-1234"}';
    default:
      return "{}";
  }
}

function calls(command: string) {
  return mocks.invoke.mock.calls.filter(([name]) => name === command).length;
}

async function settle() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
}

describe("Dot accounts sign-in", () => {
  let restorePlatform = () => {};
  beforeEach(() => {
    restorePlatform = pretendPlatform("MacIntel");
    vi.useFakeTimers();
    mocks.invoke.mockReset();
    mocks.invoke.mockImplementation(async (command: string) => answer(command));
  });
  afterEach(() => {
    vi.useRealTimers();
    restorePlatform();
  });

  it("offers the ChatGPT account on this computer off the Mac", async () => {
    restorePlatform();
    restorePlatform = pretendPlatform("Linux x86_64");
    const view = render(
      <DotAccounts
        ids={["dot"] as AgentId[]}
        connections={signedOut}
        open={() => {}}
        recheck={() => {}}
      />,
    );
    await settle();
    await act(async () => {
      screen.getByRole("button", { name: "Sign in again" }).click();
    });
    await settle();
    expect(screen.getByText("Use ChatGPT on this computer")).toBeTruthy();
    expect(view.container.textContent).not.toMatch(/Mac/);
  });

  it("asks about the account on this Mac again when Sign in again opens", async () => {
    render(
      <DotAccounts
        ids={["dot"] as AgentId[]}
        connections={signedOut}
        open={() => {}}
        recheck={() => {}}
      />,
    );
    await settle();
    const before = calls("dot_local_account");
    await act(async () => {
      screen.getByRole("button", { name: "Sign in again" }).click();
    });
    await settle();
    expect(calls("dot_local_account")).toBe(before + 1);
    expect(screen.getByText("Use ChatGPT on this Mac")).toBeTruthy();
  });

  it("keeps checking a code sign-in while the app re-renders", async () => {
    const props = {
      ids: ["dot"] as AgentId[],
      connections: signedOut,
      open: () => {},
    };
    const view = render(<DotAccounts {...props} recheck={() => {}} />);
    await settle();
    await act(async () => {
      screen.getByRole("button", { name: /Sign in with ChatGPT/ }).click();
    });
    await settle();
    expect(screen.getByText("ABCD-1234")).toBeTruthy();
    // The inbox hands a new recheck function on every render, faster than the poll.
    for (let tick = 0; tick < 6; tick += 1) {
      view.rerender(<DotAccounts {...props} recheck={() => {}} />);
      await act(async () => {
        vi.advanceTimersByTime(900);
      });
    }
    await settle();
    expect(calls("dot_device_status")).toBeGreaterThanOrEqual(2);
  });
});
