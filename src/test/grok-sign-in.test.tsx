import { act, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Connections } from "../mossline/model";
import { pretendPlatform } from "./pretend-platform";

const mocks = vi.hoisted(() => ({ request: vi.fn() }));

vi.mock("../mossline/useInbox", () => ({ inboxRequest: mocks.request }));

import { checkGrok, GrokSignIn } from "../mossline/GrokSignIn";

const signedOut = {
  grok: { label: "Sign in", ready: false, detail: "Sign in to Grok to reconnect Grok Bot." },
} as unknown as Connections;
const connected = {
  grok: { label: "Connected", ready: true, detail: "Using your existing Grok sign-in." },
} as unknown as Connections;

let status: { state: string; canReopen: boolean; detail?: string };
let account: { source: string };

function calls(path: string) {
  return mocks.request.mock.calls.filter(([called]) => called === path);
}

async function settle() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
}

describe("Grok sign-in", () => {
  let restorePlatform = () => {};
  beforeEach(() => {
    restorePlatform = pretendPlatform("MacIntel");
    vi.useFakeTimers();
    status = { state: "pending", canReopen: true };
    account = { source: "cli" };
    mocks.request.mockReset();
    mocks.request.mockImplementation(async (path: string) => {
      if (path === "/api/grok/signin/start") return { state: "pending", canReopen: false };
      if (path === "/api/grok/signin/cancel") return { state: "idle", canReopen: false };
      if (path === "/api/grok/signin/account") return account;
      return status;
    });
  });
  afterEach(() => {
    vi.useRealTimers();
    restorePlatform();
  });

  it("words where sign-ins live for Linux, not the Mac", async () => {
    restorePlatform();
    restorePlatform = pretendPlatform("Linux x86_64");
    const view = render(<GrokSignIn connections={signedOut} recheck={() => {}} />);
    await settle();
    expect(
      screen.getByText(
        "Connect as many Grok accounts as you want. Each sign-in stays in a private file on this computer.",
      ),
    ).toBeTruthy();
    expect(view.container.textContent).not.toMatch(/Mac|Keychain/);
    view.unmount();
    render(<GrokSignIn connections={connected} recheck={() => {}} />);
    await settle();
    expect(screen.getByText("Signed in on this computer")).toBeTruthy();
  });

  it("offers sign out instead of sign in while Grok is connected", () => {
    render(<GrokSignIn connections={connected} recheck={() => {}} />);
    expect(screen.queryByRole("button", { name: /Sign in with Grok/ })).toBeNull();
    expect(screen.getByRole("button", { name: "Sign out of Grok" })).toBeTruthy();
  });

  it("lays the signed-in row out like the other account rows, actions last", () => {
    render(<GrokSignIn connections={connected} recheck={() => {}} />);
    const row = screen.getByText("Signed in on this Mac").closest("li");
    const parts = Array.from(row?.children ?? []).map((part) => part.className);
    expect(parts).toEqual([
      "mossline-account-face",
      "mossline-account-text",
      "mossline-account-actions",
    ]);
  });

  it("shows Grok's own avatar, the one the sidebar shows, not a stock picture", () => {
    render(
      <GrokSignIn
        connections={connected}
        recheck={() => {}}
        face={<span data-testid="grok-face" />}
      />,
    );
    const face = screen.getByTestId("grok-face");
    expect(face.parentElement?.className).toBe("mossline-account-face");
    expect(document.querySelector('img[src="/agent-icons/grok.png"]')).toBeNull();
  });

  it("asks before signing out, then checks Grok again", async () => {
    const recheck = vi.fn();
    mocks.request.mockResolvedValue({ state: "idle", canReopen: false, removed: true });
    render(<GrokSignIn connections={connected} recheck={recheck} />);
    await act(async () => {
      screen.getByRole("button", { name: "Sign out of Grok" }).click();
    });
    expect(calls("/api/grok/signin/signout")).toHaveLength(0);
    await act(async () => {
      screen.getByRole("button", { name: "Cancel" }).click();
    });
    expect(screen.queryByRole("button", { name: "Sign out" })).toBeNull();
    await act(async () => {
      screen.getByRole("button", { name: "Sign out of Grok" }).click();
    });
    await act(async () => {
      screen.getByRole("button", { name: "Sign out" }).click();
    });
    await settle();
    expect(calls("/api/grok/signin/signout")).toEqual([["/api/grok/signin/signout", {}]]);
    expect(recheck).toHaveBeenCalled();
  });

  it("says when the Grok Bot app keeps Grok signed in", async () => {
    mocks.request.mockResolvedValue({ state: "idle", canReopen: false, removed: false });
    render(<GrokSignIn connections={connected} recheck={() => {}} />);
    await act(async () => {
      screen.getByRole("button", { name: "Sign out of Grok" }).click();
    });
    await act(async () => {
      screen.getByRole("button", { name: "Sign out" }).click();
    });
    await settle();
    expect(
      screen.getByText(
        "Grok uses the Grok Bot app's sign-in on this Mac. Sign out in that app to remove it.",
      ),
    ).toBeTruthy();
  });

  it("starts the sign-in, which opens the page, then waits for it", async () => {
    render(<GrokSignIn connections={signedOut} recheck={() => {}} />);
    await act(async () => {
      screen.getByRole("button", { name: /Sign in with Grok/ }).click();
    });
    await settle();
    expect(calls("/api/grok/signin/start")).toEqual([["/api/grok/signin/start", {}]]);
    expect(
      screen.getByText("Finish signing in on the page that opened in your browser."),
    ).toBeTruthy();
    await act(async () => {
      vi.advanceTimersByTime(2000);
    });
    await settle();
    await act(async () => {
      screen.getByRole("button", { name: "Open the page again" }).click();
    });
    expect(calls("/api/grok/signin/open")).toHaveLength(1);
    await act(async () => {
      screen.getByRole("button", { name: "Cancel" }).click();
    });
    await settle();
    expect(calls("/api/grok/signin/cancel")).toHaveLength(1);
    expect(screen.getByRole("button", { name: /Sign in with Grok/ })).toBeTruthy();
  });

  it("checks the connection again once the sign-in finishes", async () => {
    const recheck = vi.fn();
    render(<GrokSignIn connections={signedOut} recheck={recheck} />);
    await act(async () => {
      screen.getByRole("button", { name: /Sign in with Grok/ }).click();
    });
    await settle();
    status = { state: "linked", canReopen: false };
    await act(async () => {
      vi.advanceTimersByTime(2000);
    });
    await settle();
    expect(recheck).toHaveBeenCalled();
  });

  it("shows why a sign-in failed and lets the person start again", async () => {
    render(<GrokSignIn connections={signedOut} recheck={() => {}} />);
    await act(async () => {
      screen.getByRole("button", { name: /Sign in with Grok/ }).click();
    });
    await settle();
    status = {
      state: "failed",
      canReopen: false,
      detail: "Grok sign-in did not finish. Try again.",
    };
    await act(async () => {
      vi.advanceTimersByTime(2000);
    });
    await settle();
    expect(screen.getByText("Grok sign-in did not finish. Try again.")).toBeTruthy();
    expect(screen.getByRole("button", { name: /Sign in with Grok/ })).toBeTruthy();
  });

  it("says which login on this Mac Grok is using", async () => {
    const view = render(<GrokSignIn connections={connected} recheck={() => {}} />);
    await settle();
    expect(screen.getByText("Signed in on this Mac")).toBeTruthy();
    account = { source: "app" };
    view.unmount();
    render(<GrokSignIn connections={connected} recheck={() => {}} />);
    await settle();
    expect(screen.getByText("Using the Grok Bot app's login on this Mac")).toBeTruthy();
  });

  it("tells the person when a Grok Bot app login was found but no longer works", async () => {
    account = { source: "app" };
    render(<GrokSignIn connections={signedOut} recheck={() => {}} />);
    await settle();
    expect(
      screen.getByText(
        "Found a Grok Bot app login on this Mac, but it no longer works. Sign in to continue.",
      ),
    ).toBeTruthy();
    expect(screen.getByRole("button", { name: /Sign in with Grok/ })).toBeTruthy();
  });

  it("lets a signed-in person switch to another Grok account", async () => {
    render(<GrokSignIn connections={connected} recheck={() => {}} />);
    await settle();
    await act(async () => {
      screen.getByRole("button", { name: "Use another account" }).click();
    });
    await settle();
    expect(calls("/api/grok/signin/start")).toEqual([["/api/grok/signin/start", {}]]);
    expect(screen.getByText("Waiting for Grok")).toBeTruthy();
  });

  it("Check again asks Agent Hub to run Grok's check, then refreshes", async () => {
    const recheck = vi.fn();
    await checkGrok(recheck);
    expect(calls("/api/grok/signin/check")).toEqual([["/api/grok/signin/check", {}]]);
    expect(recheck).toHaveBeenCalledTimes(1);
    mocks.request.mockRejectedValueOnce(new Error("The local inbox service is unavailable."));
    await checkGrok(recheck);
    expect(recheck).toHaveBeenCalledTimes(2);
  });
});
