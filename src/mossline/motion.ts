import { useEffect, useState } from "react";

/**
 * Clovy's motion language, in one place. Things that open use the spring
 * curve (`--ease-spring`): fast off the mark, long soft landing. Things that
 * leave are quicker than things that arrive, so closing never feels like
 * waiting. The CSS side uses the same names in mossline.css.
 */
export const EXIT_MS = 160;
/** The computer view slides in and out with the chat column easing beside it. */
export const VIEWER_MS = 320;

export function prefersReducedMotion() {
  return Boolean(window.matchMedia?.("(prefers-reduced-motion: reduce)").matches);
}

/**
 * Keeps something on screen for its exit animation after it is told to go.
 * `mounted` says whether to render it; `closing` is true during the exit, for
 * a `data-closing` attribute the CSS animates out.
 */
export function usePresence(open: boolean, exitMs = EXIT_MS) {
  const [lingering, setLingering] = useState(false);
  const [wasOpen, setWasOpen] = useState(open);
  if (open !== wasOpen) {
    setWasOpen(open);
    setLingering(!open && !prefersReducedMotion());
  }
  useEffect(() => {
    if (!lingering) return;
    const timer = window.setTimeout(() => setLingering(false), exitMs);
    return () => window.clearTimeout(timer);
  }, [lingering, exitMs]);
  return { mounted: open || lingering, closing: !open && lingering };
}
