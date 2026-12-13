import type { PointerEvent, ReactNode } from "react";
import { type TabItem, TabBar } from "../components/tabs/TabBar";
import type { ThreadTab, ThreadTabs } from "./threadTabs";
import { UnreadCount, unreadLabel } from "./UnreadCount";

/**
 * Clovy's original tab strip, unchanged, over one place's threads: each tab is
 * a thread (or the place's list, on a new tab), named and counted from the
 * place itself.
 */
export function ThreadTabStrip({
  tabs,
  listTitle,
  iconFor,
  unreadFor,
  onActivate,
  onClose,
  onCloseOthers,
  onNew,
  onReorder,
  layoutFrozen,
  onDragRegionPointerDown,
}: {
  tabs: ThreadTabs;
  /** What a tab showing the place's list is called ("Threads", "Chats"). */
  listTitle: string;
  iconFor: (tab: ThreadTab) => ReactNode;
  unreadFor: (target: string) => number;
  onActivate: (id: string) => void;
  onClose: (id: string) => void;
  onCloseOthers: (id: string) => void;
  onNew: () => void;
  onReorder: (ids: string[]) => void;
  layoutFrozen?: boolean;
  onDragRegionPointerDown?: (event: PointerEvent<HTMLDivElement>) => void;
}) {
  const items: TabItem[] = tabs.tabs.map((tab) => {
    const unread = tab.target && tab.id !== tabs.active ? unreadFor(tab.target) : 0;
    return {
      id: tab.id,
      title: tab.target ? tab.title || "Thread" : listTitle,
      icon: iconFor(tab),
      badge: unread ? (
        <>
          <UnreadCount count={unread} />
          <span className="mossline-sr">{unreadLabel(unread)}</span>
        </>
      ) : undefined,
    };
  });
  return (
    <div className="mossline-tab-bar">
      <TabBar
        tabs={items}
        activeTabId={tabs.active}
        onActivate={onActivate}
        onClose={onClose}
        onCloseOthers={onCloseOthers}
        onNew={onNew}
        onReorder={onReorder}
        layoutFrozen={layoutFrozen}
        onDragRegionPointerDown={onDragRegionPointerDown}
      />
    </div>
  );
}
