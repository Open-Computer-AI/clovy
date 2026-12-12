import { act, fireEvent, render, screen } from "@testing-library/react";
import { createElement } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
const listeners = new Map<string, (event: { payload: unknown }) => void>();
let appVersion = "0.2.1";

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: () => true,
  invoke: (...args: unknown[]) => invoke(...args),
}));
vi.mock("@tauri-apps/api/app", () => ({ getVersion: async () => appVersion }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (name: string, handler: (event: { payload: unknown }) => void) => {
    listeners.set(name, handler);
    return () => listeners.delete(name);
  },
}));

const { UpdateRow } = await import("../mossline/UpdateRow");

beforeEach(() => {
  appVersion = "0.2.1";
  localStorage.setItem("clovy:seen-version", "0.2.1");
});
afterEach(() => {
  invoke.mockReset();
  listeners.clear();
  localStorage.clear();
});

describe("app updates", () => {
  it("shows nothing when Clovy is up to date", async () => {
    invoke.mockResolvedValueOnce(null);
    const { container } = await act(async () => render(createElement(UpdateRow)));
    expect(invoke).toHaveBeenCalledWith("prepare_update");
    expect(container).toBeEmptyDOMElement();
  });

  it("offers an instant restart once the update is downloaded", async () => {
    invoke.mockResolvedValueOnce("0.2.2");
    await act(async () => render(createElement(UpdateRow)));
    invoke.mockResolvedValueOnce(undefined);
    await act(async () =>
      fireEvent.click(screen.getByRole("button", { name: "Restart to update to 0.2.2" })),
    );
    expect(invoke).toHaveBeenLastCalledWith("restart_to_update");
  });

  it("marks a ready update so it stands out from the other rows", async () => {
    invoke.mockResolvedValueOnce("0.2.2");
    await act(async () => render(createElement(UpdateRow)));
    const row = screen.getByRole("button", { name: "Restart to update to 0.2.2" });
    expect(row).toHaveAttribute("data-ready", "true");
  });

  it("says it is installing while Clovy quits with an update", async () => {
    invoke.mockResolvedValueOnce("0.2.2");
    await act(async () => render(createElement(UpdateRow)));
    await act(async () => listeners.get("update-installing")?.({ payload: "0.2.2" }));
    const dialog = screen.getByRole("alertdialog", { name: "Installing update" });
    expect(dialog).toHaveTextContent(
      "Clovy 0.2.2 is being installed. Clovy closes when it's done.",
    );
    // Drawn over the whole window, not inside the sidebar, whose blur would
    // clip a full-window layer to the sidebar.
    expect(dialog.closest(".dialog-backdrop")?.parentElement).toBe(document.body);
  });

  it("lets you try again when the install fails", async () => {
    invoke.mockResolvedValueOnce("0.2.2");
    await act(async () => render(createElement(UpdateRow)));
    invoke.mockRejectedValueOnce("disk full");
    await act(async () =>
      fireEvent.click(screen.getByRole("button", { name: "Restart to update to 0.2.2" })),
    );
    expect(screen.getByRole("button", { name: "Update failed. Try again" })).toBeEnabled();
  });

  it("stays hidden when the check or download fails", async () => {
    invoke.mockRejectedValueOnce("offline");
    const { container } = await act(async () => render(createElement(UpdateRow)));
    expect(container).toBeEmptyDOMElement();
  });

  it("says what changed after an update, once", async () => {
    appVersion = "0.2.2";
    invoke.mockResolvedValue(null);
    const first = await act(async () => render(createElement(UpdateRow)));
    const link = screen.getByRole("link", { name: "What's new in 0.2.2" });
    expect(link).toHaveAttribute(
      "href",
      "https://github.com/Open-Computer-AI/clovy/releases/tag/v0.2.2",
    );
    first.unmount();
    const { container } = await act(async () => render(createElement(UpdateRow)));
    expect(container).toBeEmptyDOMElement();
  });

  it("does not claim an update on a first install", async () => {
    localStorage.clear();
    invoke.mockResolvedValue(null);
    const { container } = await act(async () => render(createElement(UpdateRow)));
    expect(container).toBeEmptyDOMElement();
  });
});
