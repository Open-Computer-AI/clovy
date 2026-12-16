import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Connections, FoState } from "../mossline/model";
import type { ConnectInput } from "../mossline/onboarding/connected";
import { pretendPlatform } from "./pretend-platform";

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  request: vi.fn(),
  local: '{"linked": false}',
  grokSource: "none",
}));

vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke, isTauri: () => true }));
vi.mock("../mossline/useInbox", () => ({ inboxRequest: mocks.request }));

import { AgentsStep } from "../mossline/onboarding/AgentsStep";

const imessageFo: FoState = { route: "imessage", signedIn: false, account: "", chats: [] };
const unlinked = { label: "Needs setup", ready: false, canLink: true };
const ready = { label: "Connected", ready: true };
const nothing = {
  fo: unlinked,
  instinct: unlinked,
  boardy: unlinked,
  dot: { label: "Sign in", ready: false },
  grok: { label: "Sign in", ready: false },
} as unknown as Connections;

function setup(
  connections: Connections = nothing,
  extra: Partial<ConnectInput> = {},
  props: Partial<Parameters<typeof AgentsStep>[0]> = {},
) {
  const handlers = { onBack: vi.fn(), onContinue: vi.fn(), onDeferSlack: vi.fn() };
  const view = render(
    <AgentsStep
      input={{ connections, fo: imessageFo, slackReady: false, ...extra }}
      face={(id) => <span data-face={id} />}
      recheck={vi.fn()}
      slackDeferred={false}
      {...handlers}
      {...props}
    />,
  );
  return { ...view, ...handlers };
}

async function settle() {
  await act(async () => {
    for (let i = 0; i < 4; i++) await Promise.resolve();
  });
}

/** A row's own button: "Connect Boardy" while closed, "Close Boardy" while open. */
function head(name: string) {
  return screen.getByRole("button", { name: new RegExp(`^(Connect|Close) ${name}$`) });
}

describe("AgentsStep", () => {
  let restorePlatform = () => {};
  afterEach(() => restorePlatform());
  beforeEach(() => {
    restorePlatform = pretendPlatform("MacIntel");
    mocks.local = '{"linked": false}';
    mocks.grokSource = "none";
    mocks.invoke
      .mockReset()
      .mockImplementation(async (command: string) =>
        command === "dot_local_account" ? mocks.local : "{}",
      );
    mocks.request
      .mockReset()
      .mockImplementation(async (path: string) =>
        path === "/api/grok/signin/account"
          ? { source: mocks.grokSource }
          : path === "/api/grok/signin/status"
            ? { state: "idle", canReopen: false }
            : {},
      );
  });

  it("lists the five agents in order", async () => {
    const { container } = setup();
    await settle();
    expect(
      [...container.querySelectorAll(".mossline-onboarding-agent-name")].map((n) => n.textContent),
    ).toEqual(["Fo", "Dot", "Grok Bot", "Instinct", "Boardy"]);
    expect(screen.getByText("Your agents")).toBeTruthy();
    expect(
      screen.getByText("Tap the ones you use. You can add the rest from Settings."),
    ).toBeTruthy();
  });

  it("found note names chatgpt and a grok login", async () => {
    mocks.local = '{"email": "me@example.com", "linked": false}';
    mocks.grokSource = "app";
    setup();
    await settle();
    expect(screen.getByText("Found on this Mac: ChatGPT and a Grok login.")).toBeTruthy();
    expect(screen.queryByText(/me@example.com/)).toBeNull();
  });

  it("found note names only chatgpt", async () => {
    mocks.local = '{"email": "me@example.com", "linked": false}';
    setup();
    await settle();
    expect(screen.getByText("Found on this Mac: ChatGPT.")).toBeTruthy();
  });

  it("found note says this computer off the Mac", async () => {
    restorePlatform();
    restorePlatform = pretendPlatform("Linux x86_64");
    mocks.grokSource = "cli";
    setup();
    await settle();
    expect(screen.getByText("Found on this computer: a Grok login.")).toBeTruthy();
  });

  it("found note names only a grok login", async () => {
    mocks.grokSource = "cli";
    setup();
    await settle();
    expect(screen.getByText("Found on this Mac: a Grok login.")).toBeTruthy();
  });

  it("no note when nothing was found", async () => {
    mocks.local = '{"email": "me@example.com", "linked": true}';
    setup();
    await settle();
    expect(screen.queryByText(/Found on this Mac/)).toBeNull();
  });

  it("found note leaves out a connected grok", async () => {
    mocks.grokSource = "cli";
    setup({ ...nothing, grok: ready } as Connections);
    await settle();
    expect(screen.queryByText(/Found on this Mac/)).toBeNull();
  });

  it("a connected row shows its route and does not expand", async () => {
    setup({ ...nothing, "grok-abc": ready } as Connections);
    await settle();
    expect(screen.getByText("Connected · Grok sign-in")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Grok Bot$/ })).toBeNull();
  });

  it("each row's action is a real button that says what it controls", async () => {
    setup();
    await settle();
    const button = screen.getByRole("button", { name: "Connect Boardy" });
    expect(button.textContent).toBe("Connect");
    expect(button.classList.contains("primary-action")).toBe(true);
    expect(button.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(button);
    const open = screen.getByRole("button", { name: "Close Boardy" });
    expect(open.textContent).toBe("Close");
    expect(open.getAttribute("aria-expanded")).toBe("true");
    const body = document.getElementById(open.getAttribute("aria-controls") ?? "");
    expect(body?.contains(screen.getByLabelText("Boardy’s iMessage contact"))).toBe(true);
  });

  it("Dot accounts in onboarding can be removed but not opened", async () => {
    setup({ ...nothing, dot: { ...ready, canRemove: true } } as Connections);
    await settle();
    fireEvent.click(screen.getByRole("button", { name: "Add a ChatGPT account" }));
    expect(screen.getByRole("button", { name: "Remove Account 1" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Open" })).toBeNull();
  });

  it("a connected Dot can still add another ChatGPT account", async () => {
    setup({ ...nothing, dot: ready } as Connections);
    await settle();
    expect(screen.getByText("Connected · ChatGPT")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Add a ChatGPT account" }));
    expect(head("Dot").textContent).toBe("Close");
    expect(screen.getByText("Sign in with ChatGPT")).toBeTruthy();
    fireEvent.click(head("Dot"));
    expect(screen.getByRole("button", { name: "Add a ChatGPT account" }).textContent).toBe(
      "Add account",
    );
    expect(screen.queryByText("Sign in with ChatGPT")).toBeNull();
  });

  it("counts Dot's ChatGPT accounts once there is more than one", async () => {
    setup({ ...nothing, dot: ready, [`dot-${"a".repeat(24)}`]: ready } as Connections);
    await settle();
    expect(screen.getByText("Connected · 2 ChatGPT accounts")).toBeTruthy();
  });

  it("the Dot row stays open when its first account connects", async () => {
    const { rerender } = setup();
    await settle();
    fireEvent.click(head("Dot"));
    rerender(
      <AgentsStep
        input={{
          connections: { ...nothing, dot: ready } as Connections,
          fo: imessageFo,
          slackReady: false,
        }}
        face={(id) => <span data-face={id} />}
        recheck={vi.fn()}
        slackDeferred={false}
        onBack={vi.fn()}
        onContinue={vi.fn()}
        onDeferSlack={vi.fn()}
      />,
    );
    await settle();
    expect(screen.getByText("Connected · ChatGPT")).toBeTruthy();
    expect(screen.getByText("Sign in with ChatGPT")).toBeTruthy();
  });

  it("opening one row closes the other", async () => {
    setup();
    await settle();
    fireEvent.click(head("Boardy"));
    expect(screen.getByLabelText("Boardy’s iMessage contact")).toBeTruthy();
    fireEvent.click(head("Instinct"));
    expect(screen.queryByLabelText("Boardy’s iMessage contact")).toBeNull();
    expect(screen.getByRole("button", { name: "Slack" })).toBeTruthy();
  });

  it("fo row shows the messages link on the imessage route", async () => {
    setup();
    await settle();
    fireEvent.click(head("Fo"));
    expect(screen.getByText("Fo account")).toBeTruthy();
    expect(screen.getByLabelText("Fo’s iMessage contact")).toBeTruthy();
  });

  it("instinct over imessage shows its messages link", async () => {
    setup();
    await settle();
    fireEvent.click(head("Instinct"));
    fireEvent.click(screen.getByRole("button", { name: "iMessage" }));
    expect(screen.getByLabelText("Instinct’s iMessage contact")).toBeTruthy();
  });

  it("instinct slack defers and the row says so", async () => {
    const view = setup();
    await settle();
    fireEvent.click(head("Instinct"));
    fireEvent.click(screen.getByRole("button", { name: "Slack" }));
    expect(screen.getByText("Set up after you finish. It takes a few minutes.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Set up Slack after" }));
    expect(view.onDeferSlack).toHaveBeenCalledTimes(1);
    view.unmount();
    setup(nothing, {}, { slackDeferred: true });
    await settle();
    expect(screen.getByText("Slack after setup")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Continue" })).toBeTruthy();
  });

  it("skip for now when nothing is connected", async () => {
    const view = setup();
    await settle();
    fireEvent.click(screen.getByRole("button", { name: "Skip for now" }));
    expect(view.onContinue).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole("button", { name: "Back" }));
    expect(view.onBack).toHaveBeenCalledTimes(1);
  });

  it("continue once an agent is connected", async () => {
    setup({ ...nothing, boardy: ready } as Connections);
    await settle();
    expect(screen.getByRole("button", { name: "Continue" })).toBeTruthy();
  });

  it("offers Add account on Fo, Dot, and Grok Bot when connected and shows multi-account counts", async () => {
    const multiFo: FoState = {
      route: "account",
      signedIn: true,
      account: "Alice",
      accounts: [
        { id: "primary", account: "Alice", signedIn: true, chatCount: 2, canRemove: true },
        { id: "acct-2", account: "Bob", signedIn: true, chatCount: 1, canRemove: true },
      ],
      chats: [],
    };
    setup(
      {
        ...nothing,
        dot: ready,
        "dot-2": ready,
        grok: ready,
      } as unknown as Connections,
      {
        fo: multiFo,
        grokAccounts: [
          { id: "default", label: "Account 1", ready: true, botsCount: 1, canRemove: false },
          { id: "acct-2", label: "Account 2", ready: true, botsCount: 2, canRemove: true },
        ],
      },
    );
    await settle();
    expect(screen.getAllByText("Add account")).toHaveLength(3);
    expect(screen.getByRole("button", { name: "Add a Fo account" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Add a ChatGPT account" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Add a Grok account" })).toBeTruthy();
    expect(screen.getByText(/2 Fo accounts/)).toBeTruthy();
    expect(screen.getByText(/2 ChatGPT accounts/)).toBeTruthy();
    expect(screen.getByText(/2 Grok accounts/)).toBeTruthy();
  });
});
