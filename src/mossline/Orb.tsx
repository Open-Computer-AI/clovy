import { useEffect, useRef } from "react";
import { MODE_DRAWS, resolvePreset } from "./orbs/engine.es.js";

export function Orb({ motion, dark }: { motion: string; dark: boolean }) {
  const ref = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    const canvas = ref.current;
    const ctx = canvas?.getContext("2d");
    if (!canvas || !ctx) return;
    const target = canvas;
    const context = ctx;
    const size = 20;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    target.width = target.height = Math.round(size * dpr);
    context.scale(dpr, dpr);
    const preset = resolvePreset(motion, size);
    const media = matchMedia("(prefers-reduced-motion: reduce)");
    const started = performance.now();
    let frame = 0;
    let last = -Infinity;
    let visible = true;
    function draw(now: number) {
      frame = 0;
      if (!visible || document.hidden) return;
      if (media.matches || now - last >= 1000 / 28) {
        context.clearRect(0, 0, size, size);
        const elapsed = media.matches
          ? 0
          : ((now - started) / 1000) * preset.speed * (motion === "breathing" ? 0.72 : 0.9);
        MODE_DRAWS[preset.mode](context, size, elapsed, dark, preset.opts);
        last = now;
      }
      if (!media.matches) frame = requestAnimationFrame(draw);
    }
    function resume() {
      cancelAnimationFrame(frame);
      if (visible && !document.hidden) frame = requestAnimationFrame(draw);
    }
    const observer = new IntersectionObserver(([entry]) => {
      visible = entry.isIntersecting;
      resume();
    });
    observer.observe(target);
    media.addEventListener("change", resume);
    document.addEventListener("visibilitychange", resume);
    resume();
    return () => {
      cancelAnimationFrame(frame);
      observer.disconnect();
      media.removeEventListener("change", resume);
      document.removeEventListener("visibilitychange", resume);
    };
  }, [dark, motion]);
  return <canvas ref={ref} className="mossline-orb" data-motion={motion} />;
}
