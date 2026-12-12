import { act, fireEvent, render, screen } from "@testing-library/react";
import { createElement } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
let progress: ((event: { payload: [number, number | null] }) => void) | undefined;

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: () => true,
  invoke: (...args: unknown[]) => invoke(...args),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (_name: string, handler: typeof progress) => {
    progress = handler;
    return () => {
      progress = undefined;
    };
  },
}));

const { UpdateRow } = await import("../mossline/UpdateRow");

afterEach(() => {
  invoke.mockReset();
  progress = undefined;
});

describe("app updates", () => {
  it("shows nothing when Clovy is up to date", async () => {
    invoke.mockResolvedValueOnce(null);
    const { container } = await act(async () => render(createElement(UpdateRow)));
    expect(invoke).toHaveBeenCalledWith("check_for_update");
    expect(container).toBeEmptyDOMElement();
  });

  it("offers a newer version and installs it with progress", async () => {
    invoke.mockResolvedValueOnce("0.2.1");
    await act(async () => render(createElement(UpdateRow)));
    const button = screen.getByRole("button", { name: "Update to 0.2.1" });

    let finish: () => void = () => {};
    invoke.mockImplementationOnce(() => new Promise<void>((resolve) => (finish = resolve)));
    await act(async () => fireEvent.click(button));
    expect(invoke).toHaveBeenLastCalledWith("install_update");
    await act(async () => progress?.({ payload: [50, 200] }));
    expect(screen.getByRole("button", { name: "Updating 25%" })).toBeDisabled();
    await act(async () => finish());
  });

  it("lets you try again when the install fails", async () => {
    invoke.mockResolvedValueOnce("0.2.1");
    await act(async () => render(createElement(UpdateRow)));
    invoke.mockRejectedValueOnce("signature did not match");
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Update to 0.2.1" })));
    expect(screen.getByRole("button", { name: "Update failed. Try again" })).toBeEnabled();
  });

  it("stays hidden when the check fails", async () => {
    invoke.mockRejectedValueOnce("offline");
    const { container } = await act(async () => render(createElement(UpdateRow)));
    expect(container).toBeEmptyDOMElement();
  });
});
