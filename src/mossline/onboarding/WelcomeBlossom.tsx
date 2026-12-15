import { useLayoutEffect, useRef, useState } from "react";
import { ClovyAppTile } from "../../components/brand/ClovyLogo";
import { ICON_TIME, LOOP_SECONDS, mountBlossom } from "./blossom";

/** How long the petals take to open from the bud. The words rise in as it settles (see mossline.css). */
const BLOOM_MS = 1600;
/** Mesh detail while the petals open: the mesh is rebuilt every frame then, so it is lighter until it settles. */
const BLOOM_DETAIL = 0.55;

const easeOut = (t: number) => 1 - (1 - Math.min(1, Math.max(0, t))) ** 3;

function reducedMotion() {
  try {
    return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  } catch {
    return false;
  }
}

/**
 * The Clovy blossom on the welcome screen: it opens from a bud, then its colour keeps flowing. With Reduce Motion it is
 * drawn once, open and still; without WebGL2 the Clovy tile stands in.
 */
export function WelcomeBlossom() {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const [state, setState] = useState<"live" | "still" | "fallback">("live");

  useLayoutEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    let blossom: ReturnType<typeof mountBlossom> = null;
    try {
      blossom = mountBlossom(canvas, { ss: window.devicePixelRatio >= 3 ? 1 : 2 });
    } catch {
      // A driver that can't compile the shaders: show the tile rather than break onboarding.
    }
    if (!blossom) {
      setState("fallback");
      return;
    }
    if (reducedMotion()) {
      setState("still");
      blossom.setOpen(1, 1);
      blossom.draw(ICON_TIME);
      return () => blossom.dispose();
    }

    // The loop clock starts BLOOM_MS before the icon's moment, so the bloom settles exactly on the icon's frame. `start`
    // is set by the first frame; until then (null) there is no clock to move.
    const live = blossom;
    let raf = 0;
    let start: number | null = null;
    let hiddenAt = 0;
    let paused = false;
    const frame = (now: number) => {
      if (start === null) start = now;
      const elapsed = now - start;
      if (elapsed < BLOOM_MS) live.setOpen(easeOut(elapsed / BLOOM_MS), BLOOM_DETAIL);
      else live.setOpen(1, 1);
      live.draw((ICON_TIME - BLOOM_MS / 1000 + elapsed / 1000) % LOOP_SECONDS);
      raf = requestAnimationFrame(frame);
    };
    // Stop drawing while the window is hidden, and pick the clock back up where it was.
    const onVisibility = () => {
      if (document.hidden === paused) return;
      paused = document.hidden;
      if (paused) {
        cancelAnimationFrame(raf);
        hiddenAt = performance.now();
      } else {
        if (start !== null) start += performance.now() - hiddenAt;
        raf = requestAnimationFrame(frame);
      }
    };

    // A GPU reset takes the drawing with it: stop, and let the tile stand in.
    const onLost = () => {
      cancelAnimationFrame(raf);
      document.removeEventListener("visibilitychange", onVisibility);
      setState("fallback");
    };

    blossom.setOpen(0, BLOOM_DETAIL);
    blossom.draw(ICON_TIME - BLOOM_MS / 1000);
    raf = requestAnimationFrame(frame);
    document.addEventListener("visibilitychange", onVisibility);
    canvas.addEventListener("webglcontextlost", onLost);
    return () => {
      cancelAnimationFrame(raf);
      document.removeEventListener("visibilitychange", onVisibility);
      canvas.removeEventListener("webglcontextlost", onLost);
      blossom.dispose();
    };
  }, []);

  return (
    <div
      className="mossline-welcome-blossom"
      data-bloom={state === "live" || undefined}
      aria-hidden="true"
    >
      {state === "fallback" ? (
        <ClovyAppTile className="welcome-brand-mark" />
      ) : (
        <canvas ref={canvasRef} />
      )}
    </div>
  );
}
