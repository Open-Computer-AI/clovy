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
  /** The frame the core sends first on every new stream. */
  connect() {
    const event = new MessageEvent("connected", { data: "{}" });
    for (const listener of this.listeners.get("connected") ?? []) listener(event);
  }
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

  it("reads the status again when the event stream connects, so no change is missed", async () => {
    // Grok finished checking after the first read but before the stream was open:
    // its status event went nowhere, and the next timed read is 5 s away.
    let grokLabel = "Checking";
    vi.stubGlobal(
      "fetch",
      vi.fn(async (path: string) =>
        String(path).startsWith("/api/session")
          ? json({ service: "agent-hub" })
          : String(path).startsWith("/api/status")
            ? json({ statuses: { grok: { ready: false, label: grokLabel } }, beeper: "ready" })
            : json([]),
      ),
    );
    const { result, unmount } = renderHook(() => useInbox("instinct", null));
    await waitFor(() => expect(result.current.connections.grok?.label).toBe("Checking"));

    grokLabel = "Sign in";
    FakeEventSource.opened.find((source) => source.url === "/api/events")?.connect();
    await waitFor(() => expect(result.current.connections.grok?.label).toBe("Sign in"));
    unmount();
  });

  it("reads the status again after a read that a status event arrived during", async () => {
    let grokLabel = "Checking";
    let release: () => void = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    let reads = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (path: string) => {
        if (String(path).startsWith("/api/session")) return json({ service: "agent-hub" });
        if (!String(path).startsWith("/api/status")) return json([]);
        reads += 1;
        // The first read is answered as it was when it started.
        const label = grokLabel;
        if (reads === 1) await held;
        return json({ statuses: { grok: { ready: false, label } }, beeper: "ready" });
      }),
    );
    const { result, unmount } = renderHook(() => useInbox("instinct", null));
    await waitFor(() => expect(reads).toBe(1));

    grokLabel = "Sign in";
    FakeEventSource.opened.find((source) => source.url === "/api/events")?.emit("status");
    release();
    await waitFor(() => expect(result.current.connections.grok?.label).toBe("Sign in"));
    unmount();
  });
  it("does not chain a timed check onto a slow read, so reads never run back to back", async () => {
    // The 5 s check is only a fallback: if a read is still in flight when it fires,
    // that read already answers it.
    let tick: () => void = () => {};
    const realSetInterval = globalThis.setInterval;
    vi.spyOn(globalThis, "setInterval").mockImplementation(((handler: () => void, ms?: number) => {
      if (ms !== 5000) return realSetInterval(handler, ms);
      tick = handler;
      return realSetInterval(() => {}, 1_000_000);
    }) as typeof setInterval);
    let release: () => void = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    let reads = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (path: string) => {
        if (String(path).startsWith("/api/session")) return json({ service: "agent-hub" });
        if (!String(path).startsWith("/api/status")) return json([]);
        reads += 1;
        if (reads === 1) await held;
        return json({ statuses: { grok: { ready: false, label: "Sign in" } }, beeper: "ready" });
      }),
    );
    const { result, unmount } = renderHook(() => useInbox("instinct", null));
    await waitFor(() => expect(reads).toBe(1));

    tick();
    release();
    await waitFor(() => expect(result.current.statusState).toBe("ready"));
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(reads).toBe(1);
    unmount();
    vi.restoreAllMocks();
  });
});
