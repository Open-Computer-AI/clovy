import { useEffect, useId, useRef } from "react";
import { bodyFor, client, createAvatar, paintOf } from "./grok-avatar/index.mjs";
import type { GrokActivity } from "./model";

type AvatarController = ReturnType<typeof createAvatar>;

export function GrokAvatar({
  shape,
  color,
  activity,
  animate = false,
  interactive = false,
}: {
  shape: string;
  color: string;
  activity?: GrokActivity | null;
  animate?: boolean;
  interactive?: boolean;
}) {
  const hostRef = useRef<HTMLSpanElement>(null);
  const controllerRef = useRef<AvatarController | null>(null);
  const rawId = useId();
  const svgId = `grok-${rawId.replace(/[^a-zA-Z0-9_-]/g, "")}`;
  const state = activity ?? "idle";
  const isNeutralBlack = color === "#000" || color === "#000000" || color === "black";
  const ink = isNeutralBlack ? "currentColor" : color;

  // Mount the official Grok Bot SVG engine once per avatar host.
  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    let controller: AvatarController | null = null;
    try {
      controller = createAvatar(host, {
        id: svgId,
        shape,
        color: ink,
        fill: 0.78,
        state,
        isPlaying: animate,
        isStatic: !animate,
      });
      controllerRef.current = controller;
    } catch {
      controllerRef.current = null;
    }
    return () => {
      controllerRef.current = null;
      controller?.destroy();
    };
    // Initial mount only; subsequent prop changes update the live controller in place.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [svgId]);

  // Update shape, color, state, and play mode smoothly without remounting.
  useEffect(() => {
    const controller = controllerRef.current;
    if (!controller) return;
    controller.update({
      body: bodyFor(shape),
      appearance: paintOf(ink),
      fill: 0.78,
      state,
      isPlaying: animate,
      isStatic: !animate,
    });
  }, [shape, ink, state, animate]);

  // Lightweight ~30 Hz cursor gaze tracking for the active Grok header / editor hero.
  useEffect(() => {
    if (!interactive || !animate) return;
    let raf = 0;
    let idleTimer: ReturnType<typeof setTimeout> | undefined;
    let latest: { clientX: number; clientY: number } | null = null;
    let lastSent: { clientX: number; clientY: number; at: number } | null = null;
    let cachedRect: DOMRect | null = null;
    let gazing = false;

    const refreshRect = () => {
      cachedRect = hostRef.current?.getBoundingClientRect() ?? null;
    };

    const release = () => {
      clearTimeout(idleTimer);
      idleTimer = undefined;
      if (!gazing) return;
      gazing = false;
      lastSent = null;
      controllerRef.current?.gaze(null);
    };

    const flush = (now: number) => {
      raf = 0;
      const point = latest;
      const controller = controllerRef.current;
      if (!point || !controller) return;
      if (lastSent && now - lastSent.at < 33) {
        raf = requestAnimationFrame(flush);
        return;
      }
      if (
        lastSent &&
        Math.hypot(point.clientX - lastSent.clientX, point.clientY - lastSent.clientY) < 2
      ) {
        return;
      }
      const rect = cachedRect ?? hostRef.current?.getBoundingClientRect();
      if (!rect || rect.width <= 0 || rect.height <= 0) return;
      cachedRect = rect;
      gazing = true;
      lastSent = { clientX: point.clientX, clientY: point.clientY, at: now };
      const target = client.fa(rect, { x: point.clientX, y: point.clientY });
      (controller.gaze as (value: unknown) => void)(target);
      clearTimeout(idleTimer);
      idleTimer = setTimeout(release, 2200);
    };

    const onMove = (event: PointerEvent) => {
      latest = { clientX: event.clientX, clientY: event.clientY };
      if (!raf) raf = requestAnimationFrame(flush);
    };

    refreshRect();
    const resizeObserver =
      typeof ResizeObserver !== "undefined" && hostRef.current
        ? new ResizeObserver(refreshRect)
        : null;
    if (resizeObserver && hostRef.current) resizeObserver.observe(hostRef.current);

    window.addEventListener("pointermove", onMove, { passive: true });
    window.addEventListener("resize", refreshRect, { passive: true });
    document.addEventListener("pointerleave", release);
    window.addEventListener("blur", release);
    return () => {
      if (raf) cancelAnimationFrame(raf);
      clearTimeout(idleTimer);
      resizeObserver?.disconnect();
      release();
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("resize", refreshRect);
      document.removeEventListener("pointerleave", release);
      window.removeEventListener("blur", release);
    };
  }, [interactive, animate]);

  return (
    <span
      ref={hostRef}
      className="mossline-avatar mossline-grok-avatar mossline-grok-svg"
      data-shape={shape}
      data-neutral-ink={isNeutralBlack || undefined}
      data-activity={activity ?? undefined}
      data-animate={animate || undefined}
      style={{ color }}
      aria-hidden="true"
    />
  );
}
