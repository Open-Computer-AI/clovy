import { useEffect, useRef } from "react";
import { DotSpinner } from "../components/DotSpinner";

/** The nearest ancestor that scrolls, so loading starts a little before the edge. */
function scroller(node: HTMLElement) {
  for (let parent = node.parentElement; parent; parent = parent.parentElement) {
    const { overflowY } = getComputedStyle(parent);
    if (overflowY === "auto" || overflowY === "scroll") return parent;
  }
  return null;
}

/**
 * Sits at the edge of a list and loads the next page when you scroll to it:
 * older replies at the top of a chat, more threads at the bottom of a list.
 * While a page loads it shows the dot spinner. After it lands the loader
 * watches again, so a list still too short to scroll keeps filling. A failed
 * load stops there and offers a retry instead of trying again on its own.
 */
export function ScrollLoader({
  onLoad,
  loading,
  error,
  label,
}: {
  /** Absent when there is nothing more to load. */
  onLoad?: () => void;
  loading: boolean;
  error?: string;
  /** What is loading, for screen readers. */
  label: string;
}) {
  const node = useRef<HTMLDivElement>(null);
  const load = useRef(onLoad);
  load.current = onLoad;
  const armed = Boolean(onLoad) && !loading && !error;
  useEffect(() => {
    const target = node.current;
    if (!armed || !target || typeof IntersectionObserver === "undefined") return;
    const observer = new IntersectionObserver(
      (entries) => {
        if (!entries.some((entry) => entry.isIntersecting)) return;
        observer.disconnect();
        load.current?.();
      },
      { root: scroller(target), rootMargin: "240px 0px" },
    );
    observer.observe(target);
    return () => observer.disconnect();
  }, [armed]);
  return (
    <div ref={node} className="mossline-scroll-loader" role="status">
      {loading && (
        <>
          <DotSpinner />
          <span className="mossline-sr">{label}</span>
        </>
      )}
      {error && !loading && (
        <>
          <span className="settings-row-error">{error}</span>
          {onLoad && (
            <button type="button" className="mossline-subtle" onClick={onLoad}>
              Try again
            </button>
          )}
        </>
      )}
    </div>
  );
}
