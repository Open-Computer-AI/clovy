import { describe, expect, it } from "vitest";
import {
  activeTab,
  blankTabs,
  closeOtherTabs,
  closeTab,
  newTab,
  openTarget,
  readTabs,
  reorderTabs,
  retitleTabs,
  type ThreadTab,
  type ThreadTabs,
} from "../mossline/threadTabs";

const targets = (state: ThreadTabs) => state.tabs.map((tab) => tab.target);
const at = (state: ThreadTabs, index: number) => state.tabs[index] as ThreadTab;

describe("thread tabs", () => {
  it("starts on one list tab", () => {
    const state = blankTabs();
    expect(targets(state)).toEqual([null]);
    expect(activeTab(state).target).toBeNull();
  });

  it("opens a thread picked from the list in that same tab", () => {
    const state = openTarget(blankTabs(), "t1", "Plan the launch");
    expect(targets(state)).toEqual(["t1"]);
    expect(activeTab(state)).toMatchObject({ target: "t1", title: "Plan the launch" });
  });

  it("switches to a thread already open instead of opening it twice", () => {
    let state = openTarget(blankTabs(), "t1");
    state = newTab(state);
    state = openTarget(state, "t1");
    // The list tab you picked it from goes away rather than lingering empty.
    expect(targets(state)).toEqual(["t1"]);
    expect(activeTab(state).target).toBe("t1");
  });

  it("opens a thread from elsewhere in a new tab beside the current one", () => {
    let state = openTarget(blankTabs(), "t1");
    state = openTarget(state, "t2");
    expect(targets(state)).toEqual(["t1", "t2"]);
    expect(activeTab(state).target).toBe("t2");
  });

  it("puts a new list tab right after the current one, and reuses an empty one", () => {
    let state = openTarget(blankTabs(), "t1");
    state = openTarget(state, "t2");
    state = reorderTabs(state, [at(state, 1).id, at(state, 0).id]);
    expect(targets(state)).toEqual(["t2", "t1"]);
    state = { ...state, active: at(state, 0).id };
    state = newTab(state);
    expect(targets(state)).toEqual(["t2", null, "t1"]);
    const again = newTab({ ...state, active: at(state, 2).id });
    expect(targets(again)).toEqual(["t2", null, "t1"]);
    expect(activeTab(again).target).toBeNull();
  });

  it("closing the current tab moves to its right neighbor, then its left", () => {
    let state = openTarget(blankTabs(), "t1");
    state = openTarget(state, "t2");
    state = openTarget(state, "t3");
    const first = at(state, 0);
    const second = at(state, 1);
    state = closeTab({ ...state, active: second.id }, second.id);
    expect(activeTab(state).target).toBe("t3");
    state = closeTab(state, state.active);
    expect(activeTab(state).target).toBe("t1");
    expect(at(state, 0).id).toBe(first.id);
  });

  it("closing the last tab leaves one list tab", () => {
    const state = openTarget(blankTabs(), "t1");
    const after = closeTab(state, state.active);
    expect(targets(after)).toEqual([null]);
  });

  it("closes every tab but one", () => {
    let state = openTarget(blankTabs(), "t1");
    state = openTarget(state, "t2");
    state = closeOtherTabs(state, at(state, 0).id);
    expect(targets(state)).toEqual(["t1"]);
    expect(activeTab(state).target).toBe("t1");
  });

  it("keeps titles current, and leaves the state alone when nothing changed", () => {
    const state = openTarget(blankTabs(), "t1", "Old");
    const renamed = retitleTabs(state, (target) => (target === "t1" ? "New" : undefined));
    expect(activeTab(renamed).title).toBe("New");
    expect(retitleTabs(renamed, () => "New")).toBe(renamed);
    expect(retitleTabs(renamed, () => undefined)).toBe(renamed);
  });

  it("reads saved tabs back, and starts fresh from anything else", () => {
    const saved = openTarget(blankTabs(), "t1", "Plan");
    expect(readTabs(JSON.parse(JSON.stringify(saved)))).toEqual(saved);
    expect(targets(readTabs(null))).toEqual([null]);
    expect(targets(readTabs({ tabs: [], active: "x" }))).toEqual([null]);
    expect(targets(readTabs({ tabs: [{ id: 3 }], active: 3 }))).toEqual([null]);
    // An active id that names no tab falls back to the first tab.
    const stray = readTabs({ ...saved, active: "gone" });
    expect(activeTab(stray).target).toBe("t1");
  });
});
