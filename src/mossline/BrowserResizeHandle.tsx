import { type PointerEvent, useLayoutEffect, useRef, useState } from "react";
import { localValue, saveValue } from "./model";

const minWidth = 30;
const maxWidth = 58;
const defaultWidth = 42;
const widthPreference = "browserPanelWidth";

function clampWidth(percent: number) {
  return Math.min(maxWidth, Math.max(minWidth, Math.round(percent * 100) / 100));
}

export function BrowserResizeHandle({
  onDragStart,
}: {
  onDragStart: (
    event: PointerEvent<HTMLDivElement>,
    distanceToLimit: number,
  ) => (() => void) | undefined;
}) {
  const handle = useRef<HTMLDivElement>(null);
  const cancelSidebarDrag = useRef<(() => void) | undefined>();
  const drag = useRef<{
    pointer: number;
    startX: number;
    startWidth: number;
    width: number;
  }>();
  const [width, setWidth] = useState(defaultWidth);
  const [dragging, setDragging] = useState(false);

  useLayoutEffect(() => {
    const grip = handle.current;
    const workspace = grip?.parentElement;
    if (!grip || !workspace) return;

    const saved = localValue<unknown>(widthPreference, null);
    if (typeof saved === "number" && Number.isFinite(saved)) {
      const remembered = clampWidth(saved);
      workspace.style.setProperty("--mossline-browser-width", `${remembered}%`);
      setWidth(remembered);
    } else if (typeof saved === "string" && /^\d+\.?(?:\d+)?px$/.test(saved)) {
      workspace.style.setProperty("--mossline-browser-width", saved);
    }

    const sync = () => {
      const layout = workspace.getBoundingClientRect();
      const edge = grip.getBoundingClientRect();
      if (edge.width && layout.width) {
        setWidth(clampWidth((100 * (layout.right - edge.right)) / layout.width));
      }
    };
    sync();
    const observer = typeof ResizeObserver === "function" ? new ResizeObserver(sync) : undefined;
    observer?.observe(workspace);
    return () => {
      observer?.disconnect();
      cancelSidebarDrag.current?.();
      workspace.style.removeProperty("--mossline-browser-width");
    };
  }, []);

  function resize(percent: number) {
    const next = clampWidth(percent);
    handle.current?.parentElement?.style.setProperty("--mossline-browser-width", `${next}%`);
    setWidth(next);
    return next;
  }

  function finish(pointer: number) {
    const active = drag.current;
    if (!active || active.pointer !== pointer) return;
    drag.current = undefined;
    setDragging(false);
    if (active.width !== active.startWidth) {
      saveValue(widthPreference, `${Math.round(active.width)}px`);
    }
  }

  return (
    // biome-ignore lint/a11y/useSemanticElements: This focusable splitter adjusts pane width.
    <div
      className="agent-files-resize-handle mossline-browser-resize"
      ref={handle}
      role="separator"
      tabIndex={0}
      aria-orientation="vertical"
      aria-label="Resize browser panel"
      aria-controls="mossline-browser-panel"
      aria-valuemin={minWidth}
      aria-valuemax={maxWidth}
      aria-valuenow={width}
      aria-valuetext={`${Math.round(width)}% browser width`}
      data-dragging={dragging || undefined}
      onPointerDown={(event) => {
        if (event.button !== 0 || drag.current) return;
        const layout = event.currentTarget.parentElement?.getBoundingClientRect();
        if (!layout?.width) return;
        event.preventDefault();
        const edge = event.currentTarget.getBoundingClientRect();
        const startWidth = Math.max(0, layout.right - edge.right);
        drag.current = {
          pointer: event.pointerId,
          startX: event.clientX,
          startWidth,
          width: startWidth,
        };
        event.currentTarget.setPointerCapture(event.pointerId);
        cancelSidebarDrag.current = onDragStart(
          event,
          Math.max(0, (layout.width * maxWidth) / 100 - startWidth),
        );
        setDragging(true);
      }}
      onPointerMove={(event) => {
        const active = drag.current;
        if (!active || active.pointer !== event.pointerId) return;
        const workspace = event.currentTarget.parentElement;
        const liveWidth = workspace?.getBoundingClientRect().width;
        if (!workspace || !liveWidth) return;
        active.width = Math.max(0, active.startWidth + active.startX - event.clientX);
        workspace.style.setProperty("--mossline-browser-width", `${active.width}px`);
        setWidth(clampWidth((100 * active.width) / liveWidth));
      }}
      onPointerUp={(event) => finish(event.pointerId)}
      onPointerCancel={(event) => finish(event.pointerId)}
      onLostPointerCapture={(event) => finish(event.pointerId)}
      onKeyDown={(event) => {
        let next: number;
        switch (event.key) {
          case "ArrowLeft":
            next = width + 3;
            break;
          case "ArrowRight":
            next = width - 3;
            break;
          case "Home":
            next = minWidth;
            break;
          case "End":
            next = maxWidth;
            break;
          default:
            return;
        }
        event.preventDefault();
        saveValue(widthPreference, resize(next));
      }}
    />
  );
}
