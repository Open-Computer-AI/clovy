import { IconCrossSmall } from "central-icons/IconCrossSmall";
import { IconMagnifyingGlass } from "central-icons/IconMagnifyingGlass";
import {
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
  type RefObject,
  useEffect,
  useRef,
} from "react";
import { createPortal } from "react-dom";
import { primaryShortcutLabel } from "../../lib/platform";
import { attachScrollThumbFade } from "../../lib/scroll-thumb-fade";
import { useScrollFade } from "../../lib/use-scroll-fade";

export function SidebarSearch({
  query,
  onQueryChange,
  onOpen,
  inputRef,
}: {
  query: string;
  onQueryChange: (query: string) => void;
  onOpen: () => void;
  inputRef?: RefObject<HTMLInputElement>;
}) {
  return (
    <label
      className="sidebar-search"
      onMouseDown={(event) => {
        event.preventDefault();
        onOpen();
      }}
    >
      <IconMagnifyingGlass size={15} />
      <input
        ref={inputRef}
        type="search"
        value={query}
        onChange={(event) => onQueryChange(event.currentTarget.value)}
        onKeyDown={(event) => {
          if (event.key === "Enter") {
            event.preventDefault();
            onOpen();
          }
        }}
        placeholder="Search"
        aria-label="Search"
        readOnly
      />
      <span className="sidebar-search-kbd" aria-hidden="true">
        {primaryShortcutLabel("K")}
      </span>
    </label>
  );
}

export type CommandPromptItem = {
  id: string;
  label: string;
  meta?: string;
  icon: ReactNode;
  searchText: string;
  action: () => void;
};

export type CommandPromptGroup = {
  title: string;
  items: CommandPromptItem[];
};

export function CommandPrompt({
  placeholder = "Search meeting notes, sessions, or jump to...",
  inputRef,
  query,
  groups,
  items,
  activeIndex,
  onQueryChange,
  onActiveIndexChange,
  onClose,
  onSelect,
}: {
  placeholder?: string;
  inputRef: RefObject<HTMLInputElement>;
  query: string;
  groups: CommandPromptGroup[];
  items: CommandPromptItem[];
  activeIndex: number;
  onQueryChange: (value: string) => void;
  onActiveIndexChange: (index: number) => void;
  onClose: () => void;
  onSelect: (item: CommandPromptItem) => void;
}) {
  const resultsRef = useRef<HTMLDivElement>(null);
  const fade = useScrollFade(resultsRef);
  // Native-overlay scrollbar feel, same as the main content areas: the custom
  // webkit thumb fades in on scroll/hover and back out when idle (see
  // scroll-thumb-fade.ts and the --thumb-alpha rules in app.css).
  useEffect(() => {
    const el = resultsRef.current;
    if (!el) return;
    return attachScrollThumbFade(el);
  }, []);
  // Re-measure the edge fades when the query or result groups change.
  useEffect(() => {
    fade.update();
  }, [fade.update, query, groups]);

  // Escape always closes, from anywhere — the prompt has no focus trap, so a
  // handler bound to the input alone would miss Esc once focus moves to a row,
  // the clear button, or out to the background. A window listener (mounted only
  // while the prompt is open) guarantees there's no way to get stuck in here.
  // It runs in the capture phase and calls stopPropagation so the prompt claims
  // Escape before any earlier-registered window handler (note chat panel, an
  // active agent run) also reacts to it.
  useEffect(() => {
    function onWindowKeyDown(event: KeyboardEvent) {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        onClose();
      }
    }
    window.addEventListener("keydown", onWindowKeyDown, true);
    return () => window.removeEventListener("keydown", onWindowKeyDown, true);
  }, [onClose]);

  // Scroll the active row into view, but only from keyboard navigation — doing
  // it on mouse-hover activation would fight the pointer and cause jumps.
  function moveActive(nextIndex: number) {
    onActiveIndexChange(nextIndex);
    window.requestAnimationFrame(() => {
      document
        .getElementById(`command-prompt-item-${nextIndex}`)
        ?.scrollIntoView({ block: "nearest" });
    });
  }

  function onKeyDown(event: ReactKeyboardEvent<HTMLInputElement>) {
    // Escape is handled by a window listener (see above) so it works no matter
    // where focus is; here we only drive list navigation from the input.
    if (event.key === "ArrowDown") {
      event.preventDefault();
      if (items.length === 0) return;
      moveActive(Math.min(activeIndex + 1, items.length - 1));
      return;
    }
    if (event.key === "ArrowUp") {
      event.preventDefault();
      if (items.length === 0) return;
      moveActive(Math.max(activeIndex - 1, 0));
      return;
    }
    if (event.key === "Enter") {
      event.preventDefault();
      const item = items[activeIndex];
      if (item) onSelect(item);
    }
  }

  let itemIndex = 0;

  // Portal to the document body so the prompt renders above the whole app,
  // never trapped inside the sidebar's DOM subtree. The collapsed sidebar is
  // `display: none` (see .app-shell[data-sidebar="collapsed"] .sidebar), which
  // would otherwise hide this overlay along with it — so ⌘K must open a prompt
  // that lives outside the sidebar to fire regardless of the sidebar state.
  return createPortal(
    <div
      className="command-prompt-backdrop"
      role="presentation"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div className="command-prompt" role="dialog" aria-modal="true" aria-label="Search">
        <label className="command-prompt-search">
          <input
            ref={inputRef}
            type="text"
            value={query}
            onChange={(event) => onQueryChange(event.currentTarget.value)}
            onKeyDown={onKeyDown}
            placeholder={placeholder}
            aria-label="Search"
            aria-activedescendant={
              items[activeIndex] ? `command-prompt-item-${activeIndex}` : undefined
            }
          />
          {query ? (
            <button
              type="button"
              className="command-prompt-clear"
              aria-label="Clear search"
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => {
                onQueryChange("");
                inputRef.current?.focus();
              }}
            >
              <IconCrossSmall size={13} />
            </button>
          ) : null}
        </label>
        <div className="command-prompt-results-wrap scroll-fade" {...fade.props}>
          <div className="command-prompt-results" ref={resultsRef}>
            {groups.length > 0 ? (
              groups.map((group) => (
                <section className="command-prompt-group" key={group.title}>
                  <div className="command-prompt-group-title">{group.title}</div>
                  <div className="command-prompt-group-list">
                    {group.items.map((item) => {
                      const index = itemIndex;
                      itemIndex += 1;
                      return (
                        <button
                          type="button"
                          id={`command-prompt-item-${index}`}
                          className="command-prompt-item"
                          data-active={index === activeIndex}
                          key={item.id}
                          onMouseEnter={() => onActiveIndexChange(index)}
                          onFocus={() => onActiveIndexChange(index)}
                          onClick={() => onSelect(item)}
                        >
                          <span className="command-prompt-item-icon">{item.icon}</span>
                          <span className="command-prompt-item-label">{item.label}</span>
                          {item.meta ? (
                            <span className="command-prompt-item-meta">{item.meta}</span>
                          ) : null}
                        </button>
                      );
                    })}
                  </div>
                </section>
              ))
            ) : (
              <div className="command-prompt-empty">No results for "{query.trim()}"</div>
            )}
          </div>
        </div>
      </div>
    </div>,
    document.body,
  );
}
