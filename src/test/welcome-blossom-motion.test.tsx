import { act, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const fake = {
  setOpen: vi.fn(),
  draw: vi.fn(),
  dispose: vi.fn(),
  setFlow: vi.fn(),
  size: vi.fn(),
};
const mount = vi.fn((): typeof fake | null => fake);

vi.mock("../mossline/onboarding/blossom", () => ({
  ICON_TIME: 3.89,
  LOOP_SECONDS: 14,
  mountBlossom: () => mount(),
}));

import { WelcomeBlossom } from "../mossline/onboarding/WelcomeBlossom";

let queue = new Map<number, FrameRequestCallback>();
let nextId = 1;
let clock = 0;
const realMatchMedia = window.matchMedia;

/** Runs the frames waiting at `now`, as the browser would on its next paint. */
function paint(now: number) {
  clock = now;
  const due = queue;
  queue = new Map();
  act(() => {
    for (const cb of due.values()) cb(now);
  });
}
function setHidden(hidden: boolean, now: number) {
  clock = now;
  Object.defineProperty(document, "hidden", { configurable: true, get: () => hidden });
  act(() => {
    document.dispatchEvent(new Event("visibilitychange"));
  });
}
const lastOpen = () => fake.setOpen.mock.calls.at(-1)?.[0];

describe("welcome blossom motion", () => {
  beforeEach(() => {
    queue = new Map();
    nextId = 1;
    clock = 0;
    for (const f of Object.values(fake)) f.mockClear();
    mount.mockReset();
    mount.mockImplementation(() => fake);
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
      queue.set(nextId, cb);
      return nextId++;
    });
    vi.stubGlobal("cancelAnimationFrame", (id: number) => queue.delete(id));
    vi.spyOn(performance, "now").mockImplementation(() => clock);
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    window.matchMedia = realMatchMedia;
    Object.defineProperty(document, "hidden", { configurable: true, get: () => false });
  });

  it("opens from the bud over the bloom", () => {
    render(<WelcomeBlossom />);
    expect(lastOpen()).toBe(0);
    paint(1000);
    paint(1016);
    expect(lastOpen()).toBeGreaterThan(0);
    expect(lastOpen()).toBeLessThan(0.1);
    paint(3000);
    expect(lastOpen()).toBe(1);
  });

  it("still blooms when the window was hidden before the first frame", () => {
    render(<WelcomeBlossom />);
    setHidden(true, 100_000);
    setHidden(false, 105_000);
    paint(105_016);
    paint(105_032);
    expect(lastOpen()).toBeLessThan(0.1);
  });

  it("runs one loop when shown without having been hidden", () => {
    render(<WelcomeBlossom />);
    paint(1000);
    setHidden(false, 1010);
    expect(queue.size).toBe(1);
  });

  it("stops drawing and frees the GPU when it unmounts mid-bloom", () => {
    const { unmount } = render(<WelcomeBlossom />);
    paint(1000);
    unmount();
    expect(fake.dispose).toHaveBeenCalledTimes(1);
    expect(queue.size).toBe(0);
  });

  it("falls back to the Clovy tile when the renderer fails to start", () => {
    mount.mockImplementation(() => {
      throw new Error("blossom shader: bad driver");
    });
    const { container } = render(<WelcomeBlossom />);
    expect(container.querySelector("canvas")).toBeNull();
    expect(container.querySelector(".clovy-app-tile")).not.toBeNull();
  });

  it("shows the Clovy tile and stops drawing if the GPU drops the canvas", () => {
    const { container } = render(<WelcomeBlossom />);
    paint(1000);
    act(() => {
      container.querySelector("canvas")?.dispatchEvent(new Event("webglcontextlost"));
    });
    expect(container.querySelector(".clovy-app-tile")).not.toBeNull();
    expect(queue.size).toBe(0);
  });

  it("with reduced motion draws the open flower once", () => {
    window.matchMedia = vi.fn().mockImplementation((query: string) => ({
      matches: query.includes("reduce"),
      media: query,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    })) as unknown as typeof window.matchMedia;
    const { container } = render(<WelcomeBlossom />);
    expect(fake.setOpen).toHaveBeenCalledWith(1, 1);
    expect(fake.draw).toHaveBeenCalledWith(3.89);
    expect(queue.size).toBe(0);
    expect(container.querySelector("[data-bloom]")).toBeNull();
  });
});
