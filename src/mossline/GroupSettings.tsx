import { IconDotGrid2x3 } from "central-icons/IconDotGrid2x3";
import { IconPencil } from "central-icons/IconPencil";
import { IconTrashCan } from "central-icons/IconTrashCan";
import { type PointerEvent as ReactPointerEvent, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { ConfirmDialog } from "../components/ui/ConfirmDialog";
import { type AgentGroup, deleteGroup, moveGroup, renameGroup } from "./groups";

const EASE = "cubic-bezier(0.32, 0.72, 0, 1)";

function reducedMotion() {
  return window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ?? false;
}

/** Glide each row from where it was to where React put it (FLIP). */
function settle(list: HTMLElement | null, before: Map<string, number>, skip?: string) {
  if (!list || reducedMotion()) return;
  for (const row of list.querySelectorAll<HTMLElement>("[data-group-row]")) {
    const id = row.dataset.groupRow as string;
    const was = before.get(id);
    if (id === skip || was === undefined) continue;
    const dy = was - row.getBoundingClientRect().top;
    if (Math.abs(dy) < 0.5) continue;
    row.animate([{ transform: `translateY(${dy}px)` }, { transform: "none" }], {
      duration: 240,
      easing: EASE,
    });
  }
}

function tops(list: HTMLElement | null) {
  const map = new Map<string, number>();
  for (const row of list?.querySelectorAll<HTMLElement>("[data-group-row]") ?? []) {
    map.set(row.dataset.groupRow as string, row.getBoundingClientRect().top);
  }
  return map;
}

/**
 * Your sidebar groups, in one place: rename, delete, put them in order, or go
 * back to the default view. Deleting a group never removes an agent; its
 * members return to their service's group.
 */
export function GroupSettings({
  groups,
  setGroups,
}: {
  groups: AgentGroup[];
  setGroups: (next: AgentGroup[]) => void;
}) {
  const list = useRef<HTMLDivElement>(null);
  const [editing, setEditing] = useState<string | null>(null);
  const [resetting, setResetting] = useState(false);
  const [held, setHeld] = useState<string | null>(null);
  // `home` is where the held row's slot was when you took it, in layout terms,
  // so animations on the other rows never shift the math.
  const drag = useRef<{ id: string; pointer: number; startY: number; home: number } | null>(null);
  const cancelled = useRef(false);

  /** Change the order, gliding the other rows out of the way. */
  function reorder(id: string, index: number) {
    const before = tops(list.current);
    flushSync(() => setGroups(moveGroup(groups, id, index)));
    settle(list.current, before, drag.current?.id);
  }

  function grab(event: ReactPointerEvent<HTMLButtonElement>, id: string) {
    if (event.button !== 0) return;
    const row = event.currentTarget.closest<HTMLElement>("[data-group-row]");
    if (!row) return;
    try {
      // Moves keep coming to the grip even when the hand leaves it.
      event.currentTarget.setPointerCapture(event.pointerId);
    } catch {
      // A pointer the browser no longer tracks; the drag still works while over the grip.
    }
    drag.current = { id, pointer: event.pointerId, startY: event.clientY, home: row.offsetTop };
    setHeld(id);
  }

  function follow(event: ReactPointerEvent<HTMLButtonElement>) {
    const current = drag.current;
    if (!current || current.pointer !== event.pointerId) return;
    const row = list.current?.querySelector<HTMLElement>(
      `[data-group-row="${CSS.escape(current.id)}"]`,
    );
    if (!row) return;
    const moved = event.clientY - current.startY;
    // The others make room as the held row's middle passes theirs.
    const middle = current.home + moved + row.offsetHeight / 2;
    const index = [...(list.current?.querySelectorAll<HTMLElement>("[data-group-row]") ?? [])]
      .filter((each) => each !== row)
      .filter((each) => middle > each.offsetTop + each.offsetHeight / 2).length;
    if (index !== groups.findIndex((group) => group.id === current.id)) reorder(current.id, index);
    // Its slot may have moved; it stays under the hand all the same.
    row.style.transform = `translateY(${current.home + moved - row.offsetTop}px)`;
  }

  function drop(event: ReactPointerEvent<HTMLButtonElement>) {
    const current = drag.current;
    if (!current || current.pointer !== event.pointerId) return;
    drag.current = null;
    setHeld(null);
    const row = list.current?.querySelector<HTMLElement>(
      `[data-group-row="${CSS.escape(current.id)}"]`,
    );
    if (!row) return;
    const from = row.style.transform;
    row.style.transform = "";
    if (from && !reducedMotion())
      row.animate([{ transform: from }, { transform: "none" }], { duration: 200, easing: EASE });
  }

  return (
    <>
      <h2 className="settings-group-heading">Sidebar groups</h2>
      <div className="settings-card settings-rows" ref={list}>
        {groups.length === 0 ? (
          <div className="settings-row">
            <div className="settings-row-info">
              <h3 className="settings-row-title">No groups yet</h3>
              <p className="settings-row-description">
                Choose New group at the top of the sidebar, or drag an agent onto it.
              </p>
            </div>
          </div>
        ) : (
          groups.map((group, index) => (
            <div
              key={group.id}
              className="settings-row mossline-group-setting"
              data-group-row={group.id}
              data-held={held === group.id || undefined}
            >
              <button
                type="button"
                className="mossline-group-grip"
                aria-label={`Move ${group.name}`}
                title="Drag to reorder"
                onPointerDown={(event) => grab(event, group.id)}
                onPointerMove={follow}
                onPointerUp={drop}
                onPointerCancel={drop}
                onKeyDown={(event) => {
                  const step = event.key === "ArrowUp" ? -1 : event.key === "ArrowDown" ? 1 : 0;
                  if (!step) return;
                  event.preventDefault();
                  const target = index + step;
                  if (target >= 0 && target < groups.length) reorder(group.id, target);
                }}
              >
                <IconDotGrid2x3 size={14} aria-hidden />
              </button>
              <div className="settings-row-info">
                {editing === group.id ? (
                  <input
                    className="mossline-group-name mossline-group-setting-name"
                    aria-label="Group name"
                    defaultValue={group.name}
                    maxLength={40}
                    spellCheck={false}
                    // biome-ignore lint/a11y/noAutofocus: the rename button opens this field to type in.
                    autoFocus
                    onFocus={(event) => event.currentTarget.select()}
                    onKeyDown={(event) => {
                      if (event.key === "Enter") event.currentTarget.blur();
                      if (event.key === "Escape") {
                        cancelled.current = true;
                        event.currentTarget.blur();
                      }
                    }}
                    onBlur={(event) => {
                      if (!cancelled.current)
                        setGroups(renameGroup(groups, group.id, event.currentTarget.value));
                      cancelled.current = false;
                      setEditing(null);
                    }}
                  />
                ) : (
                  <h3 className="settings-row-title">{group.name}</h3>
                )}
                <p className="settings-row-description">
                  {group.members.length === 0
                    ? "Empty"
                    : `${group.members.length} ${group.members.length === 1 ? "agent" : "agents"}`}
                </p>
              </div>
              <div className="settings-row-control">
                <button
                  type="button"
                  className="icon-button"
                  aria-label={`Rename ${group.name}`}
                  onClick={() => setEditing(group.id)}
                >
                  <IconPencil size={14} />
                </button>
                <button
                  type="button"
                  className="icon-button"
                  aria-label={`Delete ${group.name}`}
                  onClick={() => {
                    const before = tops(list.current);
                    flushSync(() => setGroups(deleteGroup(groups, group.id)));
                    settle(list.current, before);
                  }}
                >
                  <IconTrashCan size={14} />
                </button>
              </div>
            </div>
          ))
        )}
        <div className="settings-row">
          <div className="settings-row-info">
            <h3 className="settings-row-title">Default view</h3>
            <p className="settings-row-description">
              Group agents by service again, like Dot and Grok.
            </p>
          </div>
          <div className="settings-row-control">
            <button
              type="button"
              className="btn btn-secondary"
              disabled={groups.length === 0}
              onClick={() => setResetting(true)}
            >
              Reset
            </button>
          </div>
        </div>
      </div>
      <ConfirmDialog
        open={resetting}
        onClose={() => setResetting(false)}
        onConfirm={() => setGroups([])}
        title="Go back to the default view?"
        description="Your groups are removed and every agent returns to its service's group. No agents or chats are removed."
        confirmLabel="Reset"
        destructive
      />
    </>
  );
}
