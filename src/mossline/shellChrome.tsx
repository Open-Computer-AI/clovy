import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { createPortal } from "react-dom";
import {
  positionSidebarContextMenu,
  sidebarContextMenuAnchorIsVisible,
  sidebarContextMenuGeometryFromStyles,
} from "../components/sidebar/sidebar-context-menu";
import { useScrollFade } from "../lib/use-scroll-fade";

export const SIDEBAR_DEFAULT_WIDTH = 240;
export const SIDEBAR_MIN_WIDTH = 188;
export const SIDEBAR_MAX_WIDTH = 320;
export const SIDEBAR_COLLAPSE_WIDTH = 160;
const MAIN_PANEL_MIN_WIDTH = 420;

export function sidebarMaxWidth() {
  return Math.max(
    SIDEBAR_MIN_WIDTH,
    Math.min(SIDEBAR_MAX_WIDTH, window.innerWidth - MAIN_PANEL_MIN_WIDTH),
  );
}

export function SidebarToggleGlyph() {
  return (
    <svg
      className="sidebar-toggle-glyph"
      width={18}
      height={18}
      viewBox="0 0 24 24"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
      aria-hidden
    >
      <title>Toggle sidebar</title>
      <path
        d="M3 8C3 6.34315 4.34315 5 6 5H18C19.6569 5 21 6.34315 21 8V16C21 17.6569 19.6569 19 18 19H6C4.34315 19 3 17.6569 3 16V8Z"
        stroke="currentColor"
        strokeWidth={2}
        strokeLinejoin="round"
      />
      <line
        className="sidebar-toggle-divider"
        x1={9}
        y1={5}
        x2={9}
        y2={19}
        stroke="currentColor"
        strokeWidth={2}
        strokeLinecap="round"
      />
    </svg>
  );
}

export function handleTitlebarPointerDown(event: ReactPointerEvent<HTMLDivElement>) {
  if (event.button !== 0 || event.detail > 1) return;
  event.preventDefault();
  void getCurrentWindow()
    .startDragging()
    // biome-ignore lint/suspicious/noConsole: surfacing a drag failure is a deliberate diagnostic
    .catch((error: unknown) => console.warn("Failed to start window drag", error));
}

export function SidebarContextMenu({
  anchor,
  children,
  onClose,
}: {
  anchor: HTMLElement;
  children: ReactNode;
  onClose: () => void;
}) {
  const menuRef = useRef<HTMLDivElement>(null);
  const scrollerRef = useRef<HTMLDivElement>(null);
  const fade = useScrollFade(scrollerRef);
  const [position, setPosition] = useState<{ right: number; top: number } | null>(null);

  useLayoutEffect(() => {
    const sidebar = anchor.closest<HTMLElement>(".sidebar");
    const appShell = anchor.closest<HTMLElement>(".app-shell");

    function updatePosition() {
      const menu = menuRef.current;
      if (!menu) return;
      if (
        !anchor.isConnected ||
        sidebar?.dataset.collapsed === "true" ||
        appShell?.dataset.sidebar === "collapsed" ||
        appShell?.dataset.sidebarPreview === "collapsed"
      ) {
        onClose();
        return;
      }
      const viewport = { width: window.innerWidth, height: window.innerHeight };
      const anchorRect = anchor.getBoundingClientRect();
      const scrollport = anchor.closest<HTMLElement>(".notes-nav");
      const clippingBoundaries = scrollport ? [scrollport.getBoundingClientRect()] : [];
      if (!sidebarContextMenuAnchorIsVisible(anchorRect, viewport, clippingBoundaries)) {
        onClose();
        return;
      }
      const { width, height } = menu.getBoundingClientRect();
      const geometry = sidebarContextMenuGeometryFromStyles(
        window.getComputedStyle(document.documentElement),
      );
      const next = positionSidebarContextMenu(anchorRect, { width, height }, viewport, geometry);
      setPosition((current) =>
        current?.right === next.right && current.top === next.top ? current : next,
      );
    }

    updatePosition();
    window.addEventListener("resize", updatePosition);
    window.addEventListener("scroll", updatePosition, true);
    const ownerObserver = new MutationObserver(updatePosition);
    if (sidebar) {
      ownerObserver.observe(sidebar, {
        attributes: true,
        attributeFilter: ["data-collapsed"],
        childList: true,
        subtree: true,
      });
    }
    if (appShell) {
      ownerObserver.observe(appShell, {
        attributes: true,
        attributeFilter: ["data-sidebar", "data-sidebar-preview", "style"],
      });
    }
    const resizeObserver =
      typeof ResizeObserver === "undefined" ? undefined : new ResizeObserver(updatePosition);
    if (sidebar) resizeObserver?.observe(sidebar);
    return () => {
      window.removeEventListener("resize", updatePosition);
      window.removeEventListener("scroll", updatePosition, true);
      ownerObserver.disconnect();
      resizeObserver?.disconnect();
    };
  }, [anchor, onClose]);

  return createPortal(
    <div
      ref={menuRef}
      className="context-menu sidebar-context-menu scroll-fade"
      role="menu"
      {...fade.props}
      onClick={(event) => event.stopPropagation()}
      onKeyDown={(event) => {
        if (event.key === "Enter" || event.key === " ") event.stopPropagation();
      }}
      style={
        position
          ? { right: position.right, top: position.top }
          : {
              right: 0,
              top: 0,
              visibility: "hidden",
            }
      }
    >
      <div ref={scrollerRef} className="sidebar-context-menu-scroll">
        {children}
      </div>
    </div>,
    document.body,
  );
}
