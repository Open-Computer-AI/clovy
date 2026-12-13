import { renderHook, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", async (original) => ({
  ...(await original<typeof import("@tauri-apps/api/core")>()),
  isTauri: () => true,
}));

import { useInbox } from "../mossline/useInbox";

function json(data: unknown) {
  return new Response(JSON.stringify(data), { headers: { "content-type": "application/json" } });
}

/** Records every EventSource the hook opens, so a test can play server events. */
class FakeEventSource {
  static opened: FakeEventSource[] = [];
  listeners = new Map<string, ((event: MessageEvent) => void)[]>();
  constructor(public url: string) {
    FakeEventSource.opened.push(this);
  }
  addEventListener(type: string, listener: (event: MessageEvent) => void) {
    this.listeners.set(type, [...(this.listeners.get(type) ?? []), listener]);
  }
  close() {}
  emit(topic: string) {
    const event = new MessageEvent("update", { data: JSON.stringify({ events: [{ topic }] }) });
    for (const listener of this.listeners.get("update") ?? []) listener(event);
  }
}

describe("useInbox with Clovy's core", () => {
  let hidden = false;
  beforeEach(() => {
    localStorage.clear();
    FakeEventSource.opened = [];
    hidden = false;
    Object.defineProperty(document, "hidden", { configurable: true, get: () => hidden });
    vi.stubGlobal("EventSource", FakeEventSource);
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    Reflect.deleteProperty(document, "hidden");
  });

  it("syncs a hidden window's chats when the core ticks", async () => {
    hidden = true;
    const fetch = vi.fn(async (path: string) =>
      String(path).startsWith("/api/session")
        ? json({ service: "agent-hub" })
        : String(path).startsWith("/api/status")
          ? json({ statuses: { boardy: { ready: true, label: "Connected" } }, beeper: "ready" })
          : json([]),
    );
    vi.stubGlobal("fetch", fetch);
    const { result, unmount } = renderHook(() => useInbox("instinct", null));
    await waitFor(() => expect(result.current.statusState).toBe("ready"));
    const boardy = () =>
      fetch.mock.calls.filter(([path]) => String(path) === "/api/messages/boardy");
    expect(boardy()).toHaveLength(0);

    const core = FakeEventSource.opened.find((source) => source.url === "/api/core/events");
    expect(core).toBeDefined();
    core?.emit("tick");
    await waitFor(() => expect(boardy()).toHaveLength(1));
    unmount();
  });

  it("reads the status again when the core says a Dot account changed", async () => {
    let dotLabel = "Sign in";
    const fetch = vi.fn(async (path: string) =>
      String(path).startsWith("/api/session")
        ? json({ service: "agent-hub" })
        : String(path).startsWith("/api/status")
          ? json({
              statuses: { dot: { ready: false, label: dotLabel, detail: "" } },
              beeper: "ready",
            })
          : json([]),
    );
    vi.stubGlobal("fetch", fetch);
    const { result, unmount } = renderHook(() => useInbox("instinct", null));
    await waitFor(() => expect(result.current.statusState).toBe("ready"));
    const statusReads = () =>
      fetch.mock.calls.filter(([path]) => String(path).startsWith("/api/status")).length;
    const before = statusReads();

    dotLabel = "Waiting for Dot";
    const core = FakeEventSource.opened.find((source) => source.url === "/api/core/events");
    core?.emit("status");
    await waitFor(() => expect(statusReads()).toBe(before + 1));
    unmount();
  });
});
