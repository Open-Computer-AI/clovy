export const shapes = ["blob", "pebble", "squircle", "tablet", "wedge", "hex", "cloud", "teardrop"];
export const colors = new Map([
  ["brown", "#936439"], ["red", "#ff263c"], ["orange", "#ff6700"], ["yellow", "#ff9800"],
  ["green", "#00c972"], ["cyan", "#00bca6"], ["blue", "#1084fe"], ["violet", "#9159fe"],
  ["magenta", "#ff309b"], ["gray", "#777777"],
]);

// Resolve the documented Grok sidebar defaults. Clovy draws the shapes itself.
// https://ronglecat.github.io/grok-bot-avatar-engine/guide/identity
export function grokAvatar({ agentId, avatarShape, avatarColor }) {
  let hash = 2166136261;
  for (let index = 0; index < agentId.length; index++) {
    hash = Math.imul(hash ^ agentId.charCodeAt(index), 16777619);
  }

  const mixed = Math.imul(hash ^ (hash >>> 16), 73244475);
  const shapeSeed = Math.imul(mixed ^ (mixed >>> 13), 3266489909);
  const shape = shapes.includes(avatarShape)
    ? avatarShape
    : shapes[((shapeSeed ^ (shapeSeed >>> 16)) >>> 0) % shapes.length];

  const seed = (hash + 1831565813) | 0;
  const hashStep = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  const colorSeed = (hashStep + Math.imul(hashStep ^ (hashStep >>> 7), 61 | hashStep)) ^ hashStep;
  const fraction = ((colorSeed ^ (colorSeed >>> 14)) >>> 0) / 4294967296;
  const defaultColor = [...colors.values()][Math.floor(fraction * colors.size)];
  const color = avatarColor === "black" ? "#000" : colors.get(avatarColor) ?? defaultColor;
  return { shape, color };
}
