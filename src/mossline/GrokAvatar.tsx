import { useEffect, useId, useRef, useState } from "react";
import { bodyFor, client, colorValue, createAvatar, paintOf } from "./grok-avatar/index.mjs";
import type { GrokActivity } from "./model";

type AvatarController = ReturnType<typeof createAvatar>;

function readDarkTheme() {
  if (typeof document === "undefined") return false;
  return document.documentElement.dataset.theme === "dark";
}

function isDarkHexColor(raw: string): boolean {
  const lower = raw.trim().toLowerCase();
  if (lower === "black" || lower === "obsidian" || lower === "charcoal") return true;
  const resolved = (colorValue(lower) ?? lower).trim();
  const hex = resolved.startsWith("#") ? resolved.slice(1) : "";
  let r: number;
  let g: number;
  let b: number;
  if (/^[0-9a-f]{3}$/i.test(hex)) {
    r = Number.parseInt(hex[0] + hex[0], 16) / 255;
    g = Number.parseInt(hex[1] + hex[1], 16) / 255;
    b = Number.parseInt(hex[2] + hex[2], 16) / 255;
  } else if (/^[0-9a-f]{6}$/i.test(hex)) {
    r = Number.parseInt(hex.slice(0, 2), 16) / 255;
    g = Number.parseInt(hex.slice(2, 4), 16) / 255;
    b = Number.parseInt(hex.slice(4, 6), 16) / 255;
  } else {
    return false;
  }
  const lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
  return lum < 0.14;
}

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
  const [isDark, setIsDark] = useState(readDarkTheme);
  const rawId = useId();
  const svgId = `grok-${rawId.replace(/[^a-zA-Z0-9_-]/g, "")}`;
  const state = activity ?? "idle";
  const normalized = color.trim().toLowerCase();
  const isNeutralBlack = isDarkHexColor(normalized);
  // Grok's avatar engine expects a valid hex string (never CSS "currentColor").
  // In dark mode, lift any near-black ink (luminance < 0.14) to crisp silver-white so it never vanishes.
  const lightFallback = normalized === "black" ? "#000000" : (colorValue(normalized) ?? color);
  const ink = isNeutralBlack ? (isDark ? "#e4e4e7" : lightFallback) : color;
  const initialRef = useRef({ shape, ink, state, animate });
  initialRef.current = { shape, ink, state, animate };

  useEffect(() => {
    if (typeof document === "undefined" || typeof MutationObserver === "undefined") return;
    const sync = () => setIsDark(readDarkTheme());
    sync();
    const observer = new MutationObserver(sync);
    observer.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-theme"],
    });
    return () => observer.disconnect();
  }, []);

  // Mount the official Grok Bot SVG engine once per avatar host.
  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    const initial = initialRef.current;
    let controller: AvatarController | null = null;
    try {
      controller = createAvatar(host, {
        id: svgId,
        shape: initial.shape,
        color: initial.ink,
        fill: 0.78,
        state: initial.state,
        isPlaying: initial.animate,
        isStatic: !initial.animate,
      });
      controllerRef.current = controller;
    } catch {
      controllerRef.current = null;
    }
    return () => {
      controllerRef.current = null;
      controller?.destroy();
    };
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
    let rectAt = 0;
    let gazing = false;

    const refreshRect = () => {
      cachedRect = hostRef.current?.getBoundingClientRect() ?? null;
      rectAt = performance.now();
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
      if (!cachedRect || now - rectAt > 250) {
        cachedRect = hostRef.current?.getBoundingClientRect() ?? null;
        rectAt = now;
      }
      const rect = cachedRect;
      if (!rect || rect.width <= 0 || rect.height <= 0) return;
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
      data-ink={ink}
      data-activity={activity ?? undefined}
      data-animate={animate || undefined}
      style={{ color: ink }}
      aria-hidden="true"
    />
  );
}
