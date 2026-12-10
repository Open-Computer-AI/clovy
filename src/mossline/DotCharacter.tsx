import { useEffect, useId, useMemo, useRef, useState } from "react";
import type { DotPresetCharacter } from "./model";
import {
  encodeOrbitAppearance,
  OrbitActivityKind,
  type OrbitActivityKindValue,
} from "./orbitState";

export type OrbitCharacterEntry = {
  available: boolean;
  frameUrl: string | null;
  characters: DotPresetCharacter[];
  appearances: Record<string, Record<string, unknown>>;
};

const emptyEntry: OrbitCharacterEntry = {
  available: false,
  frameUrl: null,
  characters: [],
  appearances: {},
};

let cachedEntry: OrbitCharacterEntry | null = null;
let inflightEntry: Promise<OrbitCharacterEntry> | null = null;

export function loadOrbitCharacterEntry(): Promise<OrbitCharacterEntry> {
  if (cachedEntry) return Promise.resolve(cachedEntry);
  if (inflightEntry) return inflightEntry;
  inflightEntry = fetch("/api/dot-character/entry", { credentials: "same-origin" })
    .then(async (response) => {
      if (!response.ok) return emptyEntry;
      const body = (await response.json()) as Partial<OrbitCharacterEntry>;
      const entry: OrbitCharacterEntry = {
        available: Boolean(body.available && typeof body.frameUrl === "string"),
        frameUrl: typeof body.frameUrl === "string" ? body.frameUrl : null,
        characters: Array.isArray(body.characters) ? body.characters : [],
        appearances:
          body.appearances && typeof body.appearances === "object" ? body.appearances : {},
      };
      if (entry.available) cachedEntry = entry;
      return entry;
    })
    .catch(() => emptyEntry)
    .finally(() => {
      inflightEntry = null;
    });
  return inflightEntry;
}

export function useOrbitCharacterEntry(): OrbitCharacterEntry {
  const [entry, setEntry] = useState<OrbitCharacterEntry>(() => cachedEntry ?? emptyEntry);
  useEffect(() => {
    if (cachedEntry) return;
    let active = true;
    void loadOrbitCharacterEntry().then((loaded) => {
      if (active) setEntry(loaded);
    });
    return () => {
      active = false;
    };
  }, []);
  return entry;
}

function useReducedMotion() {
  const [reduced, setReduced] = useState(() =>
    typeof window !== "undefined" && typeof window.matchMedia === "function"
      ? window.matchMedia("(prefers-reduced-motion: reduce)").matches
      : false,
  );
  useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
    const media = window.matchMedia("(prefers-reduced-motion: reduce)");
    const update = () => setReduced(media.matches);
    media.addEventListener("change", update);
    return () => media.removeEventListener("change", update);
  }, []);
  return reduced;
}

const HEADER_MOTION = {
  keyboard: { focused: false, motions: [] as string[], gaze: false, caret: null as number | null },
  cycle: {
    restMs: [2500, 5500] as [number, number],
    excluded: [] as string[],
    gentleFloat: true,
  },
};

export function DotCharacter({
  appearance,
  avatarSrc,
  fallbackSrc,
  activityKind = OrbitActivityKind.None,
  presentation = "avatar",
  live = true,
  interactive = false,
  dataAgent,
  dataResponding,
}: {
  appearance?: Record<string, unknown> | null;
  avatarSrc?: string;
  fallbackSrc: string;
  activityKind?: OrbitActivityKindValue;
  presentation?: "avatar" | "editor";
  live?: boolean;
  interactive?: boolean;
  dataAgent?: string;
  dataResponding?: boolean;
}) {
  const entry = useOrbitCharacterEntry();
  const reducedMotion = useReducedMotion();
  const ownerId = useId();
  const iframeRef = useRef<HTMLIFrameElement>(null);
  const leasedRef = useRef<string | null>(null);
  const [loaded, setLoaded] = useState(false);
  const [ready, setReady] = useState(false);
  const [failed, setFailed] = useState(false);

  // Deduplicate appearance by value so periodic /api/status polls with identical
  // JSON never re-encode or re-post state to the running WebGL frame.
  const appearanceKey = useMemo(() => (appearance ? JSON.stringify(appearance) : ""), [appearance]);
  const state = useMemo(
    () => (appearanceKey ? encodeOrbitAppearance(JSON.parse(appearanceKey)) : null),
    [appearanceKey],
  );
  const mountFrame = Boolean(live && entry.available && entry.frameUrl && state && !failed);

  // Reset frame lifecycle state when the frame unmounts or its source changes.
  useEffect(() => {
    if (!mountFrame) {
      leasedRef.current = null;
      setLoaded(false);
      setReady(false);
    }
  }, [mountFrame]);

  useEffect(() => {
    if (!mountFrame) return;
    const onMessage = (event: MessageEvent<Record<string, unknown>>) => {
      const target = iframeRef.current?.contentWindow;
      if (
        !target ||
        event.source !== target ||
        event.origin !== window.location.origin ||
        !event.data ||
        event.data.type !== "orbit-character"
      ) {
        return;
      }
      if (event.data.status === "loaded") {
        leasedRef.current = null;
        setLoaded(true);
        return;
      }
      if (event.data.ownerId !== ownerId) return;
      if (event.data.status === "ready" || event.data.status === "presented") {
        setReady(true);
      } else if (event.data.status === "failed") {
        setFailed(true);
      }
    };
    window.addEventListener("message", onMessage);
    return () => {
      window.removeEventListener("message", onMessage);
    };
  }, [mountFrame, ownerId]);

  const effectiveActivityKind =
    interactive && activityKind === OrbitActivityKind.None ? OrbitActivityKind.Ready : activityKind;

  useEffect(() => {
    if (!mountFrame || !loaded || !state) return;
    const target = iframeRef.current?.contentWindow;
    if (!target) return;
    // Only send requestReady: true when acquiring a new (ownerId, presentation) lease.
    // Sending requestReady: true on subsequent updates makes presentation.mjs drop
    // canvas.classList.remove("ready") and flicker.
    const leaseKey = `${ownerId}:${presentation}`;
    const isNewLease = leasedRef.current !== leaseKey;
    leasedRef.current = leaseKey;
    target.postMessage(
      {
        type: "orbit-character",
        ownerId,
        presentation,
        requestReady: isNewLease,
        active: true,
        reducedMotion,
        framing: "content",
        state,
        activity: { kind: effectiveActivityKind, turnId: null },
        ...(interactive && presentation === "avatar" ? { headerMotion: HEADER_MOTION } : {}),
      },
      window.location.origin,
    );
  }, [
    mountFrame,
    loaded,
    ownerId,
    presentation,
    reducedMotion,
    state,
    effectiveActivityKind,
    interactive,
  ]);

  // Forward window pointer movement to the active header Dot so its eyes follow
  // the cursor, then release gaze after a short pause so idle motions resume.
  // Throttled to ~30 Hz with cached iframe bounds and a 2px deadzone because
  // Orbit smooths gaze natively in C++.
  useEffect(() => {
    if (!mountFrame || !ready || !interactive || presentation !== "avatar" || reducedMotion) return;
    let raf = 0;
    let idleTimer: ReturnType<typeof setTimeout> | undefined;
    let latest: { clientX: number; clientY: number } | null = null;
    let lastSent: { clientX: number; clientY: number; at: number } | null = null;
    let cachedRect: DOMRect | null = null;
    let rectAt = 0;
    let hovering = false;

    const refreshRect = () => {
      cachedRect = iframeRef.current?.getBoundingClientRect() ?? null;
      rectAt = performance.now();
    };

    const release = () => {
      clearTimeout(idleTimer);
      idleTimer = undefined;
      if (!hovering) return;
      hovering = false;
      lastSent = null;
      iframeRef.current?.contentWindow?.postMessage(
        { type: "orbit-character-pointer-cancel", ownerId },
        window.location.origin,
      );
    };

    const flush = (now: number) => {
      raf = 0;
      const point = latest;
      const target = iframeRef.current?.contentWindow;
      if (!point || !target) return;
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
        cachedRect = iframeRef.current?.getBoundingClientRect() ?? null;
        rectAt = now;
      }
      const rect = cachedRect;
      if (!rect || rect.width <= 0 || rect.height <= 0) return;
      hovering = true;
      lastSent = { clientX: point.clientX, clientY: point.clientY, at: now };
      const reach = Math.max(rect.width * 6, 320);
      const cx = rect.left + rect.width / 2;
      const cy = rect.top + rect.height / 2;
      target.postMessage(
        {
          type: "orbit-character-pointer",
          ownerId,
          x: Math.max(-0.5, Math.min(1.5, 0.5 + (point.clientX - cx) / reach)),
          y: Math.max(-0.5, Math.min(1.5, 0.5 + (point.clientY - cy) / reach)),
        },
        window.location.origin,
      );
      clearTimeout(idleTimer);
      idleTimer = setTimeout(release, 2200);
    };

    const onMove = (event: PointerEvent) => {
      latest = { clientX: event.clientX, clientY: event.clientY };
      if (!raf) raf = requestAnimationFrame(flush);
    };

    refreshRect();
    const resizeObserver =
      typeof ResizeObserver !== "undefined" && iframeRef.current
        ? new ResizeObserver(refreshRect)
        : null;
    if (resizeObserver && iframeRef.current) resizeObserver.observe(iframeRef.current);

    window.addEventListener("pointermove", onMove, { passive: true });
    window.addEventListener("resize", refreshRect, { passive: true });
    document.addEventListener("pointerleave", release);
    window.addEventListener("blur", release);
    return () => {
      if (raf) cancelAnimationFrame(raf);
      clearTimeout(idleTimer);
      resizeObserver?.disconnect();
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("resize", refreshRect);
      document.removeEventListener("pointerleave", release);
      window.removeEventListener("blur", release);
    };
  }, [mountFrame, ready, interactive, presentation, reducedMotion, ownerId]);

  const stillSrc = avatarSrc || fallbackSrc;

  if (!mountFrame) {
    return (
      <img
        className="mossline-avatar mossline-dot-avatar"
        data-agent={dataAgent}
        src={stillSrc}
        data-responding={dataResponding || undefined}
        onError={(event) => {
          if (event.currentTarget.getAttribute("src") === avatarSrc) {
            event.currentTarget.src = fallbackSrc;
          }
        }}
        alt=""
        draggable={false}
      />
    );
  }

  return (
    <span
      className="mossline-avatar mossline-dot-avatar mossline-dot-3d"
      data-agent={dataAgent}
      data-ready={ready || undefined}
      data-presentation={presentation}
      aria-hidden="true"
    >
      <img
        className="mossline-dot-fallback"
        src={stillSrc}
        onError={(event) => {
          if (event.currentTarget.getAttribute("src") === avatarSrc) {
            event.currentTarget.src = fallbackSrc;
          }
        }}
        alt=""
        draggable={false}
      />
      <iframe
        ref={iframeRef}
        className="mossline-dot-frame"
        src={entry.frameUrl ?? undefined}
        title="Dot character"
        tabIndex={-1}
        aria-hidden="true"
      />
    </span>
  );
}
