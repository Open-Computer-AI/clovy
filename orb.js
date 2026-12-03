'use strict';

// The unchanged upstream CommonJS engine writes to this object when loaded
// as a classic script. Inbox startup captures it and clears the temporary shim.
globalThis.exports = {};

function waitMotion(id, elapsed) {
  if (elapsed < 700) return '';
  if (elapsed >= 35000) return 'breathing';
  const motions = ['working', 'solving', 'breathing'];
  const seed = Array.from(id).reduce((value, char) => (value * 31 + char.charCodeAt(0)) >>> 0, 0);
  return motions[(seed % motions.length + (elapsed >= 12000 ? 1 : 0)) % motions.length];
}

function createOrb(canvas, engine) {
  const size = 20;
  const media = matchMedia('(prefers-reduced-motion: reduce)');
  const ctx = canvas.getContext('2d');
  let mode = '';
  let frame = 0;
  let started = 0;
  let lastDraw = -Infinity;
  let visible = true;

  function draw(time) {
    frame = 0;
    if (!engine?.resolvePreset || !ctx || !mode || !visible || document.hidden) return;
    const preset = engine.resolvePreset(mode, size);
    if (media.matches || time - lastDraw >= 1000 / 28) {
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      if (canvas.width !== size * dpr) canvas.width = canvas.height = size * dpr;
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, size, size);
      const dark = document.documentElement.dataset.theme === 'dark';
      const speed = mode === 'breathing' ? .72 : .9;
      const tick = media.matches ? 0 : (time - started) / 1000 * preset.speed * speed;
      engine.MODE_DRAWS[preset.mode](ctx, size, tick, dark, preset.opts);
      lastDraw = time;
    }
    if (!media.matches) frame = requestAnimationFrame(draw);
  }

  function refresh() {
    cancelAnimationFrame(frame);
    frame = 0;
    lastDraw = -Infinity;
    if (mode && visible && !document.hidden) frame = requestAnimationFrame(draw);
  }

  const observer = new IntersectionObserver(([entry]) => {
    visible = entry.isIntersecting;
    refresh();
  });
  observer.observe(canvas);
  media.addEventListener('change', refresh);
  document.addEventListener('visibilitychange', refresh);
  return {
    set(nextMode) {
      if (mode === nextMode) return;
      mode = nextMode;
      if (mode) started = performance.now();
      canvas.hidden = !mode || !engine?.resolvePreset;
      canvas.dataset.motion = mode;
      refresh();
    },
    refresh,
  };
}
