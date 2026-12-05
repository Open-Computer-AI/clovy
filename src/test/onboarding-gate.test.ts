import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  type GateInput,
  ONBOARDING_VERSION,
  onboardingForced,
  statusSettling,
  onboardingGate,
  useOnboardingGate,
} from "../mossline/onboarding/gate";

const fresh: GateInput = {
  mode: "live",
  forced: false,
  stored: 0,
  statusState: "ready",
  anyConnected: false,
  inProgress: false,
  settling: false,
};

describe("onboarding gate", () => {
  beforeEach(() => localStorage.clear());
  afterEach(() => vi.useRealTimers());

  it("a half-finished onboarding resumes even after an agent connected", () => {
    expect(onboardingGate({ ...fresh, inProgress: true, anyConnected: true })).toBe("show");
  });

  it("a half-finished onboarding still skips when Agent Hub did not answer", () => {
    expect(onboardingGate({ ...fresh, inProgress: true, statusState: "failed" })).toBe("skip");
  });

  it("waits while a status is still settling", () => {
    expect(onboardingGate({ ...fresh, settling: true })).toBe("wait");
  });

  it("someone already connected is marked done even while others settle", () => {
    expect(onboardingGate({ ...fresh, settling: true, anyConnected: true })).toBe("mark-done");
  });

  it("stops waiting on settling statuses after 15 seconds", () => {
    vi.useFakeTimers();
    const { result } = renderHook(() => useOnboardingGate({ ...fresh, settling: true }));
    expect(result.current.phase).toBe("wait");
    act(() => {
      vi.advanceTimersByTime(14_999);
    });
    expect(result.current.phase).toBe("wait");
    act(() => {
      vi.advanceTimersByTime(1);
    });
    expect(result.current.phase).toBe("show");
  });

  it("statuses settle once Agent Hub is past checking and Slack has answered", () => {
    const ready = { label: "Connected", ready: true };
    expect(statusSettling({ grok: { label: "Checking", ready: false } }, true)).toBe(true);
    expect(statusSettling({ dot: { label: "Starting", ready: false } }, true)).toBe(true);
    expect(statusSettling({ dot: { label: "Waiting for Dot", ready: false } }, true)).toBe(true);
    expect(statusSettling({ fo: ready }, false)).toBe(true);
    expect(
      statusSettling({ fo: ready, grok: { label: "Set up Nuncio", ready: false } }, true),
    ).toBe(false);
  });

  it("onboarding flag in the url forces it", () => {
    expect(onboardingForced("?onboarding=1")).toBe(true);
    expect(onboardingForced("?preview&onboarding=1")).toBe(true);
    expect(onboardingForced("?onboarding=0")).toBe(false);
    expect(onboardingForced("")).toBe(false);
  });

  it("version starts at one", () => {
    expect(ONBOARDING_VERSION).toBe(1);
  });

  it("forced shows whatever else is true", () => {
    expect(
      onboardingGate({
        mode: "sample",
        forced: true,
        stored: 1,
        statusState: "failed",
        anyConnected: true,
        inProgress: false,
        settling: true,
      }),
    ).toBe("show");
  });

  it("sample mode never shows", () => {
    expect(onboardingGate({ ...fresh, mode: "sample" })).toBe("skip");
  });

  it("done at this version skips", () => {
    expect(onboardingGate({ ...fresh, stored: 1 })).toBe("skip");
  });

  it("waits for the first status", () => {
    expect(onboardingGate({ ...fresh, statusState: "pending" })).toBe("wait");
  });

  it("failed status skips without marking done", () => {
    expect(onboardingGate({ ...fresh, statusState: "failed" })).toBe("skip");
  });

  it("someone already connected is marked done", () => {
    expect(onboardingGate({ ...fresh, anyConnected: true })).toBe("mark-done");
  });

  it("a fresh install with nothing connected shows", () => {
    expect(onboardingGate(fresh)).toBe("show");
  });

  it("stays up once shown, even when an agent connects", () => {
    const { result, rerender } = renderHook((input: GateInput) => useOnboardingGate(input), {
      initialProps: fresh,
    });
    expect(result.current.phase).toBe("show");
    rerender({ ...fresh, anyConnected: true });
    expect(result.current.phase).toBe("show");
  });

  it("finish saves the version and closes it", () => {
    localStorage.setItem("mossline:onboardingStep", JSON.stringify("agents"));
    const { result } = renderHook(() => useOnboardingGate(fresh));
    act(() => result.current.finish());
    expect(localStorage.getItem("mossline:onboarding")).toBe("1");
    expect(localStorage.getItem("mossline:onboardingStep")).toBeNull();
    expect(result.current.phase).toBe("skip");
  });

  it("marking an existing user done saves the version and skips", () => {
    const { result } = renderHook(() => useOnboardingGate({ ...fresh, anyConnected: true }));
    expect(result.current.phase).toBe("skip");
    expect(localStorage.getItem("mossline:onboarding")).toBe("1");
  });

  it("replay shows it again after finishing", () => {
    const { result } = renderHook(() => useOnboardingGate({ ...fresh, stored: 1 }));
    expect(result.current.phase).toBe("skip");
    act(() => result.current.replay());
    expect(result.current.phase).toBe("show");
  });

  it("replay starts from the welcome screen, not a step left from before", () => {
    localStorage.setItem("mossline:onboardingStep", JSON.stringify("agents"));
    const { result } = renderHook(() => useOnboardingGate({ ...fresh, stored: 1 }));
    act(() => result.current.replay());
    expect(localStorage.getItem("mossline:onboardingStep")).toBeNull();
  });

  it("marking an existing user done forgets a half-finished step", () => {
    localStorage.setItem("mossline:onboardingStep", JSON.stringify("agents"));
    renderHook(() => useOnboardingGate({ ...fresh, anyConnected: true }));
    expect(localStorage.getItem("mossline:onboardingStep")).toBeNull();
  });

  it("a skipped gate does not appear later when a check comes back", () => {
    const { result, rerender } = renderHook((input: GateInput) => useOnboardingGate(input), {
      initialProps: { ...fresh, statusState: "failed" } as GateInput,
    });
    expect(result.current.phase).toBe("skip");
    rerender(fresh);
    expect(result.current.phase).toBe("skip");
  });

  it("a failed first check saves nothing", () => {
    const { result } = renderHook(() => useOnboardingGate({ ...fresh, statusState: "failed" }));
    expect(result.current.phase).toBe("skip");
    expect(localStorage.getItem("mossline:onboarding")).toBeNull();
  });
});
