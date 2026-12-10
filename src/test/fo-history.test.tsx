import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { FoChat } from "../mossline/model";
import { foSidebarChats } from "../mossline/model";
import { foHistoryDate, foHistoryGroups } from "../mossline/foHistoryDates";

const mocks = vi.hoisted(() => ({ request: vi.fn() }));
vi.mock("../mossline/useInbox", () => ({ inboxRequest: mocks.request }));

import { FoHistory } from "../mossline/FoHistory";

const chat = (id: string, extra: Partial<FoChat> = {}): FoChat => ({
  id: `fo-${id}`,
  name: id,
  pinned: false,
  ...extra,
});

describe("Fo in the sidebar", () => {
  it("shows every pinned chat, then the three newest others", () => {
    const chats = [chat("p1", { pinned: true }), chat("a"), chat("p2", { pinned: true })];
    chats.push(chat("b"), chat("c"), chat("d"));
    expect(foSidebarChats(chats).map((c) => c.id)).toEqual([
      "fo-p1",
      "fo-p2",
      "fo-a",
      "fo-b",
      "fo-c",
    ]);
  });

  it("keeps the open chat listed while it is open", () => {
    const chats = [chat("a"), chat("b"), chat("c"), chat("d"), chat("e")];
    expect(foSidebarChats(chats, "fo-e").map((c) => c.id)).toEqual([
      "fo-a",
      "fo-b",
      "fo-c",
      "fo-e",
    ]);
    expect(foSidebarChats(chats, "fo-b").map((c) => c.id)).toEqual(["fo-a", "fo-b", "fo-c"]);
  });
});

describe("Fo chat history dates", () => {
  // Sunday 6 December 2026, mid-afternoon local time.
  const now = new Date(2026, 11, 6, 15, 0);
  const at = (...parts: [number, number, number]) => new Date(...parts, 12).toISOString();

  it("groups chats the way Fo does", () => {
    const chats = [
      chat("today", { at: at(2026, 11, 6) }),
      chat("monday", { at: at(2026, 11, 1) }),
      chat("lastweek", { at: at(2026, 10, 27) }),
      chat("lastmonth", { at: at(2026, 10, 12) }),
      chat("october", { at: at(2026, 9, 30) }),
      chat("lastyear", { at: at(2025, 9, 30) }),
      chat("undated"),
    ];
    expect(foHistoryGroups(chats, now).map((g) => [g.label, g.chats.map((c) => c.name)])).toEqual([
      ["Today", ["today"]],
      ["This week", ["monday"]],
      ["Last week", ["lastweek"]],
      ["Last month", ["lastmonth"]],
      ["October", ["october"]],
      ["October 2025", ["lastyear"]],
      ["Earlier", ["undated"]],
    ]);
  });

  it("an earlier day this month that is before last week is this month", () => {
    const late = new Date(2026, 11, 28, 9, 0);
    expect(foHistoryGroups([chat("x", { at: at(2026, 11, 3) })], late)[0].label).toBe("This month");
  });

  it("dates read like Fo's", () => {
    expect(foHistoryDate(at(2026, 11, 6), now)).toBe("Dec 6");
    expect(foHistoryDate(at(2025, 9, 30), now)).toBe("Oct 30, 2025");
    expect(foHistoryDate(undefined, now)).toBe("");
  });
});

describe("Fo chat history page", () => {
  const listed = [
    chat("mail", { name: "Term change request", kind: "email", at: "2026-10-30T09:00:00Z" }),
    chat("text", { name: "Casual acknowledgment", kind: "sms", at: "2026-12-05T09:00:00Z" }),
    chat("call", { name: "Daily updates", kind: "call", at: "2026-12-03T09:00:00Z", pinned: true }),
  ];

  beforeEach(() => {
    mocks.request
      .mockReset()
      .mockImplementation(async (path: string, body?: unknown) =>
        path === "/api/fo/history"
          ? { chats: listed }
          : { pinned: (body as { pinned: boolean }).pinned },
      );
  });

  async function shown(open = vi.fn(), changed = vi.fn()) {
    render(<FoHistory open={open} changed={changed} />);
    await act(async () => {
      for (let i = 0; i < 4; i++) await Promise.resolve();
    });
    return { open, changed };
  }

  it("lists every chat with how it reached Fo", async () => {
    await shown();
    expect(screen.getByRole("heading", { name: "Chat history" })).toBeTruthy();
    expect(mocks.request).toHaveBeenCalledWith(
      "/api/fo/history",
      undefined,
      expect.any(AbortSignal),
    );
    const row = screen.getByRole("button", { name: /^Term change request/ });
    expect(within(row).getByText("Email")).toBeTruthy();
    expect(screen.getByRole("button", { name: /^Casual acknowledgment/ }).textContent).toContain(
      "iMessage",
    );
    expect(screen.getByRole("button", { name: /^Daily updates/ }).textContent).toContain("Call");
  });

  it("search narrows the list by title", async () => {
    await shown();
    fireEvent.change(screen.getByRole("searchbox", { name: "Search chats" }), {
      target: { value: "term" },
    });
    expect(screen.getByRole("button", { name: /^Term change request/ })).toBeTruthy();
    expect(screen.queryByRole("button", { name: /^Casual acknowledgment/ })).toBeNull();
    fireEvent.change(screen.getByRole("searchbox", { name: "Search chats" }), {
      target: { value: "nothing like this" },
    });
    expect(screen.getByText("No chats match.")).toBeTruthy();
  });

  it("opens a chat", async () => {
    const { open } = await shown();
    fireEvent.click(screen.getByRole("button", { name: /^Term change request/ }));
    expect(open).toHaveBeenCalledWith(listed[0]);
  });

  it("pins and unpins through Fo", async () => {
    const { changed } = await shown();
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Pin Term change request" }));
    });
    expect(mocks.request).toHaveBeenCalledWith("/api/fo/chats/fo-mail/pin", { pinned: true });
    expect(screen.getByRole("button", { name: "Unpin Term change request" })).toBeTruthy();
    expect(changed).toHaveBeenCalled();
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Unpin Daily updates" }));
    });
    expect(mocks.request).toHaveBeenCalledWith("/api/fo/chats/fo-call/pin", { pinned: false });
  });

  it("says when the history could not load and tries again", async () => {
    mocks.request.mockRejectedValueOnce(new Error("Could not reach Fo. Check your connection."));
    await shown();
    expect(screen.getByText("Could not reach Fo. Check your connection.")).toBeTruthy();
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    });
    expect(screen.getByRole("button", { name: /^Term change request/ })).toBeTruthy();
  });
});
