/**
 * Folding a sidebar family: each agent's avatar flies between its row and the
 * stack of faces on the family's header, shrinking, rounding and taking on the
 * stack's ring as it goes. The rows open and close in CSS at the same pace, so
 * a flying avatar tracks its row's live position every frame and lands exactly
 * where the row settles.
 */

const DURATION = 420;
const STAGGER = 28;
/** Faces the folded header shows; later avatars tuck in behind the last one. */
export const FACES = 3;
const RING = 1.5;

const running = new WeakMap<HTMLElement, () => void>();

/** The CSS curve `cubic-bezier(0.32, 0.72, 0, 1)`, shared with the rows' CSS. */
function ease(t: number) {
  const [x1, y1, x2, y2] = [0.32, 0.72, 0, 1];
  const sample = (a: number, b: number, s: number) =>
    3 * a * s * (1 - s) ** 2 + 3 * b * s * s * (1 - s) + s ** 3;
  let lo = 0;
  let hi = 1;
  for (let step = 0; step < 24; step += 1) {
    const mid = (lo + hi) / 2;
    if (sample(x1, x2, mid) < t) lo = mid;
    else hi = mid;
  }
  return sample(y1, y2, (lo + hi) / 2);
}

const mix = (a: number, b: number, p: number) => a + (b - a) * p;

function radius(element: Element, rect: DOMRect) {
  const value = Number.parseFloat(getComputedStyle(element).borderTopLeftRadius) || 0;
  return Math.min(value, rect.height / 2);
}

function rowAvatar(section: HTMLElement, id: string, visibleOnly: boolean) {
  const row = section.querySelector<HTMLElement>(`[data-row="${CSS.escape(id)}"]`);
  if (!row || (visibleOnly && row.hasAttribute("data-hidden"))) return null;
  return row.querySelector<HTMLElement>(".mossline-avatar");
}

function faceAvatar(section: HTMLElement, index: number) {
  const faces = section.querySelectorAll<HTMLElement>(".mossline-family-faces .mossline-avatar");
  return faces[Math.min(index, faces.length - 1)] ?? null;
}

/**
 * Run `commit` (the React state change that folds or opens the family) with the
 * avatars flying from where they are now to where the new state puts them.
 */
export function flyFamily(
  section: HTMLElement | null,
  ids: string[],
  folding: boolean,
  commit: () => void,
) {
  if (!section || window.matchMedia?.("(prefers-reduced-motion: reduce)").matches) {
    commit();
    return;
  }
  running.get(section)?.();
  const sources = ids.map((id, index) => {
    const element = rowAvatar(section, id, true) ?? faceAvatar(section, index);
    if (!element) return null;
    const rect = element.getBoundingClientRect();
    return {
      element,
      rect,
      radius: radius(element, rect),
      face: element.closest(".mossline-family-faces") !== null,
      hidden: !folding && index >= FACES && element.closest(".mossline-family-faces") !== null,
    };
  });
  section.dataset.flying = "";
  commit();

  // Clones fly inside a window onto the sidebar list, so an avatar headed for
  // a row below the fold slides out of view instead of drawing over the rail.
  const list = section.closest<HTMLElement>(".mossline-agents") ?? section;
  const stage = document.createElement("div");
  stage.setAttribute("aria-hidden", "true");
  Object.assign(stage.style, {
    position: "fixed",
    zIndex: "1000",
    overflow: "hidden",
    pointerEvents: "none",
  });
  const placeStage = () => {
    const bounds = list.getBoundingClientRect();
    Object.assign(stage.style, {
      left: `${bounds.left}px`,
      top: `${bounds.top}px`,
      width: `${bounds.width}px`,
      height: `${bounds.height}px`,
    });
    return bounds;
  };
  document.body.append(stage);
  let frame = 0;
  const finish = () => {
    cancelAnimationFrame(frame);
    stage.remove();
    delete section.dataset.flying;
    running.delete(section);
  };
  running.set(section, finish);

  const start = performance.now();
  frame = requestAnimationFrame(function first() {
    // React has committed: every avatar now has its new home.
    const flights = ids.flatMap((id, index) => {
      const source = sources[index];
      if (!source) return [];
      const target = folding
        ? (rowAvatar(section, id, true) ?? faceAvatar(section, index))
        : rowAvatar(section, id, false);
      if (!target) return [];
      const clone = source.element.cloneNode(true) as HTMLElement;
      clone.removeAttribute("data-responding");
      // Strip live WebGL iframes (show fallback img) and duplicate SVG IDs from clones.
      for (const frameNode of clone.querySelectorAll("iframe")) frameNode.remove();
      for (const withId of clone.querySelectorAll("[id]")) withId.removeAttribute("id");
      clone.removeAttribute("data-ready");
      Object.assign(clone.style, {
        position: "absolute",
        margin: "0",
        pointerEvents: "none",
        boxSizing: "border-box",
        visibility: "visible",
      });
      clone.setAttribute("aria-hidden", "true");
      stage.append(clone);
      const toFace = target.closest(".mossline-family-faces") !== null;
      return [
        {
          clone,
          source,
          target,
          toFace,
          // Avatars past the stack's last face tuck in behind it, or come out from it.
          fade: folding ? toFace && index >= FACES : source.hidden,
          delay: index * STAGGER,
        },
      ];
    });

    const tick = (now: number) => {
      if (!folding) {
        // Follow the opening family down the list, so its avatars land in
        // view, but never scroll its header out of sight.
        const own = section.getBoundingClientRect();
        const view = list.getBoundingClientRect();
        const below = Math.min(own.bottom - view.bottom, own.top - view.top);
        if (below > 0) list.scrollTop += below;
      }
      const bounds = placeStage();
      let done = true;
      for (const flight of flights) {
        const t = Math.min(1, Math.max(0, (now - start - flight.delay) / DURATION));
        if (t < 1) done = false;
        const p = ease(t);
        const to = flight.target.getBoundingClientRect();
        const from = flight.source.rect;
        const width = mix(from.width, to.width, p);
        const height = mix(from.height, to.height, p);
        const ring = mix(flight.source.face ? RING : 0, flight.toFace ? RING : 0, p);
        Object.assign(flight.clone.style, {
          left: `${mix(from.left, to.left, p) - bounds.left}px`,
          top: `${mix(from.top, to.top, p) - bounds.top}px`,
          width: `${width}px`,
          height: `${height}px`,
          borderRadius: `${mix(flight.source.radius, radius(flight.target, to), p)}px`,
          boxShadow: ring ? `0 0 0 ${ring}px var(--sidebar)` : "none",
          opacity: flight.fade
            ? String(folding ? 1 - Math.min(1, p * 1.6) : Math.min(1, p * 1.6))
            : "1",
        });
      }
      if (done) finish();
      else frame = requestAnimationFrame(tick);
    };
    tick(performance.now());
  });
}
