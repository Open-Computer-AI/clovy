import { renderHook, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useInbox } from "../mossline/useInbox";

function json(data: unknown) {
  return new Response(JSON.stringify(data), { headers: { "content-type": "application/json" } });
}

describe("useInbox first status", () => {
  beforeEach(() => localStorage.clear());
  afterEach(() => vi.unstubAllGlobals());

  it("is ready after the first status answers", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (path: string) =>
        String(path).startsWith("/api/session")
          ? json({ service: "agent-hub" })
          : String(path).startsWith("/api/status")
            ? json({ statuses: {}, beeper: "unauthorized" })
            : json({}),
      ),
    );
    const { result, unmount } = renderHook(() => useInbox("instinct", null));
    expect(result.current.statusState).toBe("pending");
    await waitFor(() => expect(result.current.statusState).toBe("ready"));
    unmount();
  });

  it("is failed when Agent Hub does not answer", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("down", { status: 502 })),
    );
    const { result, unmount } = renderHook(() => useInbox("instinct", null));
    await waitFor(() => expect(result.current.statusState).toBe("failed"));
    unmount();
  });
});
