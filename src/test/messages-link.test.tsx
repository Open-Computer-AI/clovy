import { act, fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Connection } from "../mossline/model";

const mocks = vi.hoisted(() => ({ request: vi.fn() }));
vi.mock("../mossline/useInbox", () => ({ inboxRequest: mocks.request }));

import { MessagesLink } from "../mossline/MessagesLink";

const noAccess: Connection = {
  label: "Needs setup",
  ready: false,
  detail:
    "Allow Full Disk Access for the app that launched Clovy in System Settings, then check again.",
  needsAccess: true,
};
const unlinked: Connection = {
  label: "Needs setup",
  ready: false,
  detail: "Link the existing iMessage chat in Connections.",
  canLink: true,
};

async function settle() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
}

describe("MessagesLink", () => {
  beforeEach(() => mocks.request.mockReset().mockResolvedValue({}));

  it("asks for full disk access before the contact field", async () => {
    render(<MessagesLink agent="instinct" connection={noAccess} recheck={vi.fn()} />);
    expect(
      screen.getByText("Clovy needs Full Disk Access to read your Messages chats with Instinct."),
    ).toBeTruthy();
    expect(screen.queryByRole("textbox")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Open System Settings" }));
    await settle();
    expect(mocks.request).toHaveBeenCalledWith("/api/system/full-disk-access", {});
  });

  it("names the app that needs access, as Agent Hub reports it", () => {
    render(<MessagesLink agent="boardy" connection={noAccess} recheck={vi.fn()} />);
    expect(
      screen.getByText(
        "Allow Full Disk Access for the app that launched Clovy in System Settings, then check again.",
      ),
    ).toBeTruthy();
  });

  it("check again rechecks", () => {
    const recheck = vi.fn();
    render(<MessagesLink agent="boardy" connection={noAccess} recheck={recheck} />);
    fireEvent.click(screen.getByRole("button", { name: "Check again" }));
    expect(recheck).toHaveBeenCalledTimes(1);
  });

  it("regaining focus checks again", () => {
    const recheck = vi.fn();
    render(<MessagesLink agent="fo" connection={noAccess} recheck={recheck} />);
    act(() => {
      window.dispatchEvent(new Event("focus"));
    });
    expect(recheck).toHaveBeenCalledTimes(1);
  });

  it("links the chat with the typed contact", async () => {
    const recheck = vi.fn();
    render(<MessagesLink agent="boardy" connection={unlinked} recheck={recheck} />);
    fireEvent.change(screen.getByLabelText("Boardy’s iMessage contact"), {
      target: { value: "+15555550125" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Link chat" }));
    await settle();
    expect(mocks.request).toHaveBeenCalledWith("/api/target/boardy", { contact: "+15555550125" });
    expect(recheck).toHaveBeenCalledTimes(1);
  });

  it("shows the server's reason when linking fails", async () => {
    mocks.request.mockRejectedValueOnce(
      new Error(
        "Open the existing direct chat in Messages and enter its exact phone number or email.",
      ),
    );
    render(<MessagesLink agent="instinct" connection={unlinked} recheck={vi.fn()} />);
    fireEvent.change(screen.getByLabelText("Instinct’s iMessage contact"), {
      target: { value: "nobody@example.com" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Link chat" }));
    await settle();
    expect(
      screen.getByText(
        "Open the existing direct chat in Messages and enter its exact phone number or email.",
      ),
    ).toBeTruthy();
  });

  it("renders nothing once connected", () => {
    const { container } = render(
      <MessagesLink
        agent="fo"
        connection={{ label: "Connected", ready: true }}
        recheck={vi.fn()}
      />,
    );
    expect(container.innerHTML).toBe("");
  });
});
