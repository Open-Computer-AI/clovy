import { useSyncExternalStore } from "react";

// Keep one source of truth for the composer, send handlers and sidebar.
// React only redraws subscribers whose own draft changed.
export function createDrafts(
  initial: Record<string, string> = {},
  persist?: (drafts: Record<string, string>) => void,
) {
  const values = { ...initial };
  const listeners = new Set<() => void>();
  return {
    read(key: string) {
      return values[key] ?? "";
    },
    write(key: string, text: string) {
      if ((values[key] ?? "") === text) return;
      values[key] = text;
      persist?.(values);
      for (const listener of listeners) listener();
    },
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
  };
}

export type Drafts = ReturnType<typeof createDrafts>;

export function useDraft(drafts: Drafts, key: string) {
  return useSyncExternalStore(drafts.subscribe, () => drafts.read(key));
}
