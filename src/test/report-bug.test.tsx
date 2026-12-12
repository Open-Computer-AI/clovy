import { act, fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({ request: vi.fn() }));
vi.mock("../mossline/useInbox", () => ({ inboxRequest: mocks.request }));

import { ReportBug } from "../mossline/ReportBug";

const preview = {
  version: "0.2.0",
  commit: "abc1234",
  os: "macOS 27.0",
  arch: "arm64",
  agents: ["Dot ×2", "Grok ×1"],
  errors: ["15:02 GET /api/grok/inspector 500"],
};

async function settle() {
  await act(async () => {
    for (let i = 0; i < 4; i++) await Promise.resolve();
  });
}

describe("Report a bug", () => {
  beforeEach(() => {
    mocks.request
      .mockReset()
      .mockImplementation(async (path: string) =>
        path.startsWith("/api/report-bug/details") ? preview : { opened: true },
      );
  });

  function shown(onClose = vi.fn()) {
    render(<ReportBug open onClose={onClose} agents={["Dot", "Grok"]} />);
    return onClose;
  }

  it("needs a description before it opens GitHub", () => {
    shown();
    expect(screen.getByRole("dialog", { name: "Report a bug" })).toBeTruthy();
    const send = screen.getByRole("button", { name: "Open on GitHub" }) as HTMLButtonElement;
    expect(send.disabled).toBe(true);
    fireEvent.change(screen.getByRole("textbox", { name: "What happened?" }), {
      target: { value: "Inspector is blank" },
    });
    expect(send.disabled).toBe(false);
  });

  it("includes details by default and shows exactly what will be sent", async () => {
    shown();
    const include = screen.getByRole("checkbox", {
      name: /Include app details and recent errors/,
    }) as HTMLInputElement;
    expect(include.checked).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Show" }));
    await settle();
    expect(mocks.request).toHaveBeenCalledWith(
      expect.stringMatching(/^\/api\/report-bug\/details\?version=/),
    );
    expect(screen.getByText("15:02 GET /api/grok/inspector 500")).toBeTruthy();
    expect(screen.getByText(/Dot ×2, Grok ×1/)).toBeTruthy();
  });

  it("opens the pre-filled GitHub page and closes", async () => {
    const onClose = shown();
    fireEvent.change(screen.getByRole("textbox", { name: "What happened?" }), {
      target: { value: "Inspector is blank" },
    });
    fireEvent.change(screen.getByRole("combobox", { name: "Which agent?" }), {
      target: { value: "Grok" },
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Open on GitHub" }));
    });
    expect(mocks.request).toHaveBeenCalledWith("/api/report-bug", {
      text: "Inspector is blank",
      agent: "Grok",
      details: true,
      version: expect.any(String),
      commit: expect.any(String),
    });
    expect(onClose).toHaveBeenCalled();
  });

  it("can leave the details out", async () => {
    shown();
    fireEvent.change(screen.getByRole("textbox", { name: "What happened?" }), {
      target: { value: "Something" },
    });
    fireEvent.click(screen.getByRole("checkbox", { name: /Include app details/ }));
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Open on GitHub" }));
    });
    expect(mocks.request).toHaveBeenCalledWith(
      "/api/report-bug",
      expect.objectContaining({ details: false, agent: "" }),
    );
  });

  it("keeps the text and says why when GitHub could not be opened", async () => {
    mocks.request.mockRejectedValueOnce(new Error("Could not open the browser."));
    const onClose = shown();
    fireEvent.change(screen.getByRole("textbox", { name: "What happened?" }), {
      target: { value: "Keep me" },
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Open on GitHub" }));
    });
    expect(screen.getByRole("alert").textContent).toBe("Could not open the browser.");
    expect(
      (screen.getByRole("textbox", { name: "What happened?" }) as HTMLTextAreaElement).value,
    ).toBe("Keep me");
    expect(onClose).not.toHaveBeenCalled();
  });

  it("says why the details could not be shown and lets you try again", async () => {
    mocks.request.mockRejectedValueOnce(new Error("Agent Hub is not running."));
    shown();
    fireEvent.click(screen.getByRole("button", { name: "Show" }));
    await settle();
    expect(screen.getByRole("alert").textContent).toBe("Agent Hub is not running.");
    fireEvent.click(screen.getByRole("button", { name: "Show" }));
    await settle();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByText("15:02 GET /api/grok/inspector 500")).toBeTruthy();
  });

  it("starts fresh each time it opens", async () => {
    mocks.request.mockRejectedValueOnce(new Error("Could not open the browser."));
    const { rerender } = render(<ReportBug open onClose={vi.fn()} agents={["Dot", "Grok"]} />);
    fireEvent.change(screen.getByRole("combobox", { name: "Which agent?" }), {
      target: { value: "Grok" },
    });
    fireEvent.change(screen.getByRole("textbox", { name: "What happened?" }), {
      target: { value: "Draft" },
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Open on GitHub" }));
    });
    rerender(<ReportBug open={false} onClose={vi.fn()} agents={["Dot"]} />);
    rerender(<ReportBug open onClose={vi.fn()} agents={["Dot"]} />);
    expect(screen.queryByRole("alert")).toBeNull();
    expect(
      (screen.getByRole("combobox", { name: "Which agent?" }) as HTMLSelectElement).value,
    ).toBe("");
  });
});
