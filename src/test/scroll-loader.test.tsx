import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ScrollLoader } from "../mossline/ScrollLoader";

type Watcher = { callback: IntersectionObserverCallback; nodes: Element[] };
let watchers: Watcher[] = [];

/** Bring the loader into view, as scrolling to the edge of the list would. */
function scrollIntoView() {
  for (const watcher of watchers) {
    if (!watcher.nodes.length) continue;
    watcher.callback(
      watcher.nodes.map((target) => ({ target, isIntersecting: true })) as never,
      {} as IntersectionObserver,
    );
  }
}

beforeEach(() => {
  watchers = [];
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      watcher: Watcher;
      constructor(callback: IntersectionObserverCallback) {
        this.watcher = { callback, nodes: [] };
        watchers.push(this.watcher);
      }
      observe(node: Element) {
        this.watcher.nodes.push(node);
      }
      disconnect() {
        this.watcher.nodes = [];
      }
      unobserve() {}
      takeRecords() {
        return [];
      }
    },
  );
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("ScrollLoader", () => {
  it("loads once when scrolled into view, not before", () => {
    const load = vi.fn();
    render(<ScrollLoader onLoad={load} loading={false} label="Loading older replies" />);
    expect(load).not.toHaveBeenCalled();
    act(() => scrollIntoView());
    act(() => scrollIntoView());
    expect(load).toHaveBeenCalledTimes(1);
  });

  it("shows a spinner while loading and watches again once the page lands", () => {
    const load = vi.fn();
    const { rerender } = render(
      <ScrollLoader onLoad={load} loading label="Loading older replies" />,
    );
    expect(screen.getByRole("status")).toHaveTextContent("Loading older replies");
    expect(document.querySelector(".dot-spinner")).not.toBeNull();
    act(() => scrollIntoView());
    expect(load).not.toHaveBeenCalled();
    rerender(<ScrollLoader onLoad={load} loading={false} label="Loading older replies" />);
    act(() => scrollIntoView());
    expect(load).toHaveBeenCalledTimes(1);
  });

  it("stops and offers a retry after a failed load", () => {
    const load = vi.fn();
    render(
      <ScrollLoader
        onLoad={load}
        loading={false}
        error="Dot did not answer"
        label="Loading older messages"
      />,
    );
    act(() => scrollIntoView());
    expect(load).not.toHaveBeenCalled();
    expect(screen.getByText("Dot did not answer")).toBeVisible();
    act(() => screen.getByRole("button", { name: "Try again" }).click());
    expect(load).toHaveBeenCalledTimes(1);
  });
});
