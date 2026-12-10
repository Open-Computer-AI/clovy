import {
  type MouseEvent as ReactMouseEvent,
  type PointerEvent as ReactPointerEvent,
  type RefObject,
  useCallback,
  useEffect,
  useRef,
  useState,
} from "react";
import { flushSync } from "react-dom";
import type { AgentId } from "./model";

/**
 * Dragging agents between sidebar groups. Pointer events, not HTML drag and
 * drop: the desktop shell takes native drags for dropped files, and a pointer
 * drag lets the row lift, follow the hand, and land where it belongs.
 *
 * The DOM speaks in attributes: a row's button carries `data-agent-row`, a
 * group of yours is a section with `data-group`, and while a drag is on, the
 * "new group" slot above the list carries `data-drop="new"`. Anything else in
 * the list sends the agent back to its service's group.
 */
export type DropTarget =
  /** Into a group of yours, before `before` (or at its end). */
  { kind: "group"; group: string; before?: AgentId } | { kind: "new" } | { kind: "out" };

const THRESHOLD = 4;
const SETTLE_MS = 320;
const EASE = "cubic-bezier(0.32, 0.72, 0, 1)";
const EDGE = 32;

function reducedMotion() {
  return window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ?? false;
}

/** Where every row and header sits now, keyed so the same thing can be found after React moves it. */
function snapshot(list: HTMLElement) {
  const rects = new Map<string, DOMRect>();
  for (const element of list.querySelectorAll<HTMLElement>("[data-flip]")) {
    rects.set(element.dataset.flip as string, element.getBoundingClientRect());
  }
  return rects;
}

/** Glide everything from where it was to where it is now (FLIP). */
function settle(list: HTMLElement, before: Map<string, DOMRect>, skip?: string) {
  if (reducedMotion()) return;
  for (const element of list.querySelectorAll<HTMLElement>("[data-flip]")) {
    const key = element.dataset.flip as string;
    if (key === skip) continue;
    const was = before.get(key);
    const now = element.getBoundingClientRect();
    if (!was) {
      element.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 220, easing: "ease-out" });
      continue;
    }
    const dx = was.left - now.left;
    const dy = was.top - now.top;
    if (Math.abs(dx) < 0.5 && Math.abs(dy) < 0.5) continue;
    element.animate(
      [{ transform: `translate(${dx}px, ${dy}px)` }, { transform: "translate(0, 0)" }],
      { duration: SETTLE_MS, easing: EASE },
    );
  }
}

type Drag = {
  id: AgentId;
  pointer: number;
  startX: number;
  startY: number;
  source: HTMLElement;
  offsetX: number;
  offsetY: number;
  ghost?: HTMLElement;
  active: boolean;
};

export function useAgentDrag({
  list,
  canDrag,
  groupOf,
  drop,
}: {
  list: RefObject<HTMLElement | null>;
  canDrag: (id: AgentId) => boolean;
  /** The group of yours the agent is in now, if any. */
  groupOf: (id: AgentId) => string | undefined;
  /** Commit the move. Runs inside flushSync, so the DOM is final when it returns. */
  drop: (id: AgentId, target: DropTarget) => void;
}) {
  const [dragging, setDragging] = useState<AgentId | null>(null);
  const [target, setTarget] = useState<DropTarget | null>(null);
  const drag = useRef<Drag | null>(null);
  const targetRef = useRef<DropTarget | null>(null);
  const swallowClick = useRef(false);
  const handlers = useRef({ canDrag, groupOf, drop });
  handlers.current = { canDrag, groupOf, drop };

  const aim = useCallback(
    (x: number, y: number) => {
      const current = drag.current;
      const element = document.elementFromPoint(x, y) as HTMLElement | null;
      const inside = list.current?.contains(element) ?? false;
      let next: DropTarget | null = null;
      // The new-group slot sits above the list, so it counts wherever it is.
      if (current && element?.closest('[data-drop="new"]')) next = { kind: "new" };
      else if (current && inside && element) {
        const section = element.closest<HTMLElement>("[data-group]");
        if (section) {
          const group = section.dataset.group as string;
          const rows = [...section.querySelectorAll<HTMLElement>("[data-row]:not([data-hidden])")];
          // Rows of a folded group are hidden, so it takes the agent at its end.
          const below = rows.find((row) => {
            const box = row.getBoundingClientRect();
            return y < box.top + box.height / 2;
          });
          const before = below?.dataset.row as AgentId | undefined;
          next = before ? { kind: "group", group, before } : { kind: "group", group };
        } else if (handlers.current.groupOf(current.id)) next = { kind: "out" };
      }
      const previous = targetRef.current;
      if (JSON.stringify(previous) !== JSON.stringify(next)) {
        targetRef.current = next;
        setTarget(next);
      }
    },
    [list],
  );

  const finish = useCallback(
    (commit: boolean) => {
      const current = drag.current;
      drag.current = null;
      if (!current) return;
      if (!current.active) return;
      // A release away from the row sends no click; don't let the flag eat the next real one.
      setTimeout(() => {
        swallowClick.current = false;
      });
      const chosen = commit ? targetRef.current : null;
      targetRef.current = null;
      document.documentElement.removeAttribute("data-mossline-dragging");
      const container = list.current;
      const before = container ? snapshot(container) : new Map<string, DOMRect>();
      flushSync(() => {
        setDragging(null);
        setTarget(null);
        if (chosen) handlers.current.drop(current.id, chosen);
      });
      const ghost = current.ghost;
      const landing = container?.querySelector<HTMLElement>(
        `[data-agent-row="${CSS.escape(current.id)}"]`,
      );
      if (container) settle(container, before, `row:${current.id}`);
      if (!ghost) return;
      if (!landing || reducedMotion()) {
        ghost.remove();
        return;
      }
      // The lifted row sets down on its new spot, then hands over to the real one.
      landing.style.visibility = "hidden";
      const to = landing.getBoundingClientRect();
      const glide = ghost.animate(
        [
          { transform: ghost.style.transform || "none", scale: "1.03" },
          {
            // From its own anchor (left/top) straight to the row's box.
            transform: `translate(${to.left - Number.parseFloat(ghost.style.left)}px, ${to.top - Number.parseFloat(ghost.style.top)}px)`,
            scale: "1",
            boxShadow: "0 0 0 0 transparent",
          },
        ],
        { duration: SETTLE_MS, easing: EASE, fill: "forwards" },
      );
      const done = () => {
        landing.style.visibility = "";
        ghost.remove();
      };
      glide.onfinish = done;
      glide.oncancel = done;
      // Finish events wait for a frame; a window in the background may never
      // paint one, and the real row must not stay hidden.
      setTimeout(done, SETTLE_MS + 80);
    },
    [list],
  );

  useEffect(() => {
    function move(event: PointerEvent) {
      const current = drag.current;
      if (!current || event.pointerId !== current.pointer) return;
      const dx = event.clientX - current.startX;
      const dy = event.clientY - current.startY;
      if (!current.active) {
        if (Math.hypot(dx, dy) < THRESHOLD) return;
        current.active = true;
        swallowClick.current = true;
        const box = current.source.getBoundingClientRect();
        current.offsetX = current.startX - box.left;
        current.offsetY = current.startY - box.top;
        const ghost = current.source.cloneNode(true) as HTMLElement;
        ghost.removeAttribute("data-agent-row");
        ghost.removeAttribute("data-flip");
        ghost.removeAttribute("id");
        for (const frameNode of ghost.querySelectorAll("iframe")) frameNode.remove();
        for (const withId of ghost.querySelectorAll("[id]")) withId.removeAttribute("id");
        ghost.classList.add("mossline-drag-ghost");
        ghost.setAttribute("aria-hidden", "true");
        Object.assign(ghost.style, {
          left: `${box.left}px`,
          top: `${box.top}px`,
          width: `${box.width}px`,
          height: `${box.height}px`,
        });
        document.body.append(ghost);
        current.ghost = ghost;
        document.documentElement.setAttribute("data-mossline-dragging", "");
        setDragging(current.id);
      }
      const ghost = current.ghost;
      if (ghost) {
        const box = current.source.getBoundingClientRect();
        const x = event.clientX - current.offsetX - box.left;
        const y = event.clientY - current.offsetY - box.top;
        // The source row may have moved (scrolling), so the ghost follows the hand, not the row.
        ghost.style.left = `${box.left}px`;
        ghost.style.top = `${box.top}px`;
        ghost.style.transform = `translate(${x}px, ${y}px)`;
      }
      const container = list.current;
      if (container) {
        const bounds = container.getBoundingClientRect();
        if (event.clientY < bounds.top + EDGE) container.scrollTop -= 6;
        else if (event.clientY > bounds.bottom - EDGE) container.scrollTop += 6;
      }
      aim(event.clientX, event.clientY);
    }
    function up(event: PointerEvent) {
      if (drag.current && event.pointerId === drag.current.pointer) finish(true);
    }
    function cancel(event: PointerEvent) {
      if (drag.current && event.pointerId === drag.current.pointer) finish(false);
    }
    function key(event: KeyboardEvent) {
      if (event.key === "Escape" && drag.current?.active) {
        event.preventDefault();
        finish(false);
      }
    }
    function blur() {
      if (drag.current) finish(false);
    }
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", cancel);
    window.addEventListener("blur", blur);
    window.addEventListener("keydown", key, true);
    return () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", cancel);
      window.removeEventListener("blur", blur);
      window.removeEventListener("keydown", key, true);
      if (drag.current) {
        drag.current.ghost?.remove();
        drag.current = null;
        document.documentElement.removeAttribute("data-mossline-dragging");
      }
    };
  }, [aim, finish, list]);

  /** Spread on an agent row's button. */
  const rowProps = (id: AgentId) => ({
    onPointerDown(event: ReactPointerEvent<HTMLElement>) {
      if (event.button !== 0 || !handlers.current.canDrag(id) || drag.current) return;
      drag.current = {
        id,
        pointer: event.pointerId,
        startX: event.clientX,
        startY: event.clientY,
        source: event.currentTarget,
        offsetX: 0,
        offsetY: 0,
        active: false,
      };
    },
    onClickCapture(event: ReactMouseEvent) {
      // The press that ended a drag is not a click on the row.
      if (swallowClick.current) {
        swallowClick.current = false;
        event.preventDefault();
        event.stopPropagation();
      }
    },
  });

  /** Commit a change without a drag, still gliding rows to their new places. */
  const rearrange = useCallback(
    (change: () => void) => {
      const container = list.current;
      const before = container ? snapshot(container) : new Map<string, DOMRect>();
      flushSync(change);
      if (container) settle(container, before);
    },
    [list],
  );

  return { dragging, target, rowProps, rearrange };
}
