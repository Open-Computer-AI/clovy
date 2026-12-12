import { act, render, screen } from "@testing-library/react";
import { createElement } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AgentInspector } from "../mossline/AgentInspector";

afterEach(() => vi.unstubAllGlobals());

describe("Dot pause", () => {
  it("is hidden until the real ChatGPT pause request is confirmed", async () => {
    const fetchMock = vi.fn(async (path: string) => {
      if (path === "/api/session") return Response.json({ service: "agent-hub" });
      if (path.includes("/inspector")) return Response.json({ computers: [], paused: false });
      return Response.json({});
    });
    vi.stubGlobal("fetch", fetchMock);
    await act(async () =>
      render(
        createElement(AgentInspector, {
          agentId: "dot",
          name: "Dot",
          avatar: null,
          entries: [],
          mode: "live",
          canComputer: true,
          canEdit: false,
          onOpenComputer: () => {},
          onEdit: () => {},
          onClose: () => {},
          onOpenSettings: () => {},
        }),
      ),
    );
    expect(screen.getByText("This Mac")).toBeVisible();
    expect(screen.queryByRole("switch", { name: "Pause Dot" })).toBeNull();
    expect(fetchMock.mock.calls.some(([path]) => String(path).endsWith("/pause"))).toBe(false);
  });
});
