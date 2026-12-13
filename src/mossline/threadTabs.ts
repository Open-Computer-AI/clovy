import { useCallback, useEffect, useMemo, useState } from "react";
import { localValue, saveValue } from "./model";

/**
 * Tabs over one place's threads (Slack's threads, Fo's chats), in the way
 * browser tabs work: each tab holds one thread, or the place's list when its
 * target is null. A new tab opens on the list; picking a thread there turns
 * that tab into the thread.
 */
export type ThreadTab = { id: string; target: string | null; title?: string };
export type ThreadTabs = { tabs: ThreadTab[]; active: string };

let made = 0;
function tabId() {
  made += 1;
  return `tab-${Date.now().toString(36)}-${made}`;
}

export function blankTabs(): ThreadTabs {
  const id = tabId();
  return { tabs: [{ id, target: null }], active: id };
}

export function activeTab(state: ThreadTabs): ThreadTab {
  return state.tabs.find((tab) => tab.id === state.active) ?? (state.tabs[0] as ThreadTab);
}

function after(state: ThreadTabs, tab: ThreadTab): ThreadTab[] {
  const index = state.tabs.findIndex((item) => item.id === state.active);
  const next = [...state.tabs];
  next.splice(index < 0 ? next.length : index + 1, 0, tab);
  return next;
}

/**
 * Show a thread. One already open is switched to (and an empty list tab it was
 * picked from closes), the list tab you are on becomes it, and otherwise it
 * opens in a new tab just right of the current one.
 */
export function openTarget(state: ThreadTabs, target: string, title?: string): ThreadTabs {
  const current = activeTab(state);
  const named = (tab: ThreadTab): ThreadTab => (title ? { ...tab, title } : tab);
  const open = state.tabs.find((tab) => tab.target === target);
  if (open) {
    const tabs = state.tabs
      .filter((tab) => !(tab.id === current.id && tab.target === null && tab.id !== open.id))
      .map((tab) => (tab.id === open.id ? named(tab) : tab));
    return { tabs, active: open.id };
  }
  if (current.target === null) {
    return {
      tabs: state.tabs.map((tab) => (tab.id === current.id ? named({ id: tab.id, target }) : tab)),
      active: current.id,
    };
  }
  const tab = named({ id: tabId(), target });
  return { tabs: after(state, tab), active: tab.id };
}

/** "+": the place's list, in a new tab beside the current one, or the empty one you have. */
export function newTab(state: ThreadTabs): ThreadTabs {
  const empty = state.tabs.find((tab) => tab.target === null);
  if (empty) return { ...state, active: empty.id };
  const tab = { id: tabId(), target: null };
  return { tabs: after(state, tab), active: tab.id };
}

/** Closing the current tab lands on its right neighbor, else its left; never on none. */
export function closeTab(state: ThreadTabs, id: string): ThreadTabs {
  const index = state.tabs.findIndex((tab) => tab.id === id);
  if (index < 0) return state;
  const tabs = state.tabs.filter((tab) => tab.id !== id);
  if (!tabs.length) return blankTabs();
  if (id !== state.active) return { ...state, tabs };
  const neighbor = tabs[index] ?? tabs[index - 1];
  return { tabs, active: (neighbor as ThreadTab).id };
}

export function closeOtherTabs(state: ThreadTabs, id: string): ThreadTabs {
  const keep = state.tabs.find((tab) => tab.id === id);
  return keep ? { tabs: [keep], active: keep.id } : state;
}

export function activateTab(state: ThreadTabs, id: string): ThreadTabs {
  return state.active === id || !state.tabs.some((tab) => tab.id === id)
    ? state
    : { ...state, active: id };
}

/** ⌘] and ⌘[: the next or previous tab, wrapping around. */
export function cycleTabs(state: ThreadTabs, step: 1 | -1): ThreadTabs {
  const index = state.tabs.findIndex((tab) => tab.id === state.active);
  const next = state.tabs[(index + step + state.tabs.length) % state.tabs.length] as ThreadTab;
  return { ...state, active: next.id };
}

/** The strip's new order after a drag; any tab the drag did not name keeps its place at the end. */
export function reorderTabs(state: ThreadTabs, ids: string[]): ThreadTabs {
  const byId = new Map(state.tabs.map((tab) => [tab.id, tab]));
  const ordered = ids.flatMap((id) => (byId.has(id) ? [byId.get(id) as ThreadTab] : []));
  const rest = state.tabs.filter((tab) => !ids.includes(tab.id));
  return { ...state, tabs: [...ordered, ...rest] };
}

/** Tabs keep the thread's latest name; unchanged titles keep the same state object. */
export function retitleTabs(
  state: ThreadTabs,
  titleOf: (target: string) => string | undefined,
): ThreadTabs {
  let changed = false;
  const tabs = state.tabs.map((tab) => {
    const title = tab.target ? titleOf(tab.target) : undefined;
    if (!title || title === tab.title) return tab;
    changed = true;
    return { ...tab, title };
  });
  return changed ? { ...state, tabs } : state;
}

/** Saved tabs as they were, or a fresh list tab when what was saved is unreadable. */
export function readTabs(value: unknown): ThreadTabs {
  if (!value || typeof value !== "object") return blankTabs();
  const { tabs, active } = value as { tabs?: unknown; active?: unknown };
  if (!Array.isArray(tabs) || !tabs.length) return blankTabs();
  const valid = tabs.every(
    (tab) =>
      tab &&
      typeof tab === "object" &&
      typeof (tab as ThreadTab).id === "string" &&
      ((tab as ThreadTab).target === null || typeof (tab as ThreadTab).target === "string") &&
      ((tab as ThreadTab).title === undefined || typeof (tab as ThreadTab).title === "string"),
  );
  if (!valid) return blankTabs();
  const list = tabs as ThreadTab[];
  const current = list.some((tab) => tab.id === active)
    ? (active as string)
    : (list[0] as ThreadTab).id;
  return { tabs: list, active: current };
}

/** One place's tabs, saved so they come back after a restart. */
export function useThreadTabs(place: string) {
  const key = `threadTabs:${place}`;
  const [state, setState] = useState<ThreadTabs>(() => readTabs(localValue<unknown>(key, null)));
  useEffect(() => saveValue(key, state), [key, state]);
  const open = useCallback(
    (target: string, title?: string) => setState((s) => openTarget(s, target, title)),
    [],
  );
  const add = useCallback(() => setState(newTab), []);
  const close = useCallback((id: string) => setState((s) => closeTab(s, id)), []);
  const closeOthers = useCallback((id: string) => setState((s) => closeOtherTabs(s, id)), []);
  const activate = useCallback((id: string) => setState((s) => activateTab(s, id)), []);
  const reorder = useCallback((ids: string[]) => setState((s) => reorderTabs(s, ids)), []);
  const retitle = useCallback(
    (titleOf: (target: string) => string | undefined) => setState((s) => retitleTabs(s, titleOf)),
    [],
  );
  const cycle = useCallback((step: 1 | -1) => setState((s) => cycleTabs(s, step)), []);
  const current = useMemo(() => activeTab(state), [state]);
  return {
    state,
    set: setState,
    current,
    open,
    add,
    close,
    closeOthers,
    activate,
    reorder,
    retitle,
    cycle,
  };
}
export type ThreadTabsApi = ReturnType<typeof useThreadTabs>;
