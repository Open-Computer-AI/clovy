// Clovy's blossom, drawn live with WebGL2: the five-petal Clovy mark, its breathing pose and its Mossline colour flow.
// The mesh is built on the CPU from a handful of shape numbers; the GPU colours every point from a band profile and the
// Mossline ramp, then averages ss x ss samples a pixel. `open` runs the flower from a closed bud (0) to the mark (1).
//
// Every expression keeps the order of operations it was matched in, frame for frame, against the blossom studio the mark
// was designed in: reordering arithmetic here changes pixels. src/test/welcome-blossom.test.ts pins the mesh and motion.

const TAU = Math.PI * 2;
const DEG = Math.PI / 180;
const clamp = (x: number, lo: number, hi: number) => (x < lo ? lo : x > hi ? hi : x);
const lerp = (a: number, b: number, t: number) => (t >= 1 ? b : a + (b - a) * t);
const ease = (t: number) => {
  const c = clamp(t, 0, 1);
  return c * c * (3 - 2 * c);
};

/** The mark's petal, as the Clovy icon draws it. */
const PETAL = {
  length: 0.46,
  width: 0.46,
  widest: 0.62,
  claw: 0.15,
  basePow: 1.75,
  tipPow: 0.5,
  thickness: 0.64,
  clawThickness: 0.45,
  thicknessReach: 0.55,
  cup: 0.42,
  baseAngle: 66,
  tipAngle: 86,
  curl: 0.78,
  clawRadius: 0.058,
  clawHeight: 0.01,
};
/** The closed bud the intro opens from. */
const BUD = { length: 0.3, cup: 0.9, baseAngle: 4, tipAngle: 12, clawRadius: 0.03 };
/** Petals open one after another in this order, each `STAGGER` of the way behind the last, over `SPAN` of the run. */
const OPEN_ORDER = [0, 2, 4, 1, 3];
const STAGGER = 0.06;
const SPAN = 1 - STAGGER * 4;

/** Camera and breathing. */
const POSE = {
  tilt: 22,
  yaw: 180,
  y: -0.03,
  frameHeight: 1.44,
  distance: 7,
  breath: 0.015,
  breaths: 2,
};

/** The Mossline ramp: [height, colour] stops, and how far the colour phase moves per unit of the flow coordinate. */
const MOSSLINE: [number, string][] = [
  [40, "#0b1e16"],
  [56, "#10271d"],
  [72, "#183d2f"],
  [88, "#1e4d30"],
  [104, "#245c2d"],
  [120, "#33702f"],
  [136, "#3f812f"],
  [152, "#5a8e47"],
  [168, "#77a958"],
  [184, "#96c866"],
  [200, "#b1e471"],
  [216, "#c4f979"],
  [232, "#dcfb87"],
  [246.9, "#f3ffbe"],
];
const FLOW = 0.28;
/** The colour flows: how the colour runs over the flower. `radial` is the icon's. */
export const FLOWS = { depth: 0, orbit: 1, spiral: 2, radial: 3 } as const;
export type BlossomFlow = keyof typeof FLOWS;
export const BACKGROUND = "#0b110d";

/** One colour cycle's brightness, 210 samples from 0 to 1. */
const BAND_BYTES =
  "WGt/kqOttr/U5ebLnXtfPScaGSQ4WHOQs9fh3cmwoJOIhIWMmay6spRvTSwhMlNxjqe3vc7j7ezNnn5mVUQ5NC0lHhQLBAYTL1Z2lq+7w8/c59qxh2Q+HxIWJj5banmGlZ+ptsHR2+Tm39LGx9bezKJ6WTQjLUptiqSrppyaoa68zNPV0MjCvsDK2ev1+//88LmCYDwvN1p1karF4O/y6sSYfWldUUhFQ0ZJTE9QTkc6KxsOCBEpUnKNpbTC1uLbtYlnQB0JAQADBwoNDxUaIjFB";
const BAND = Float32Array.from(atob(BAND_BYTES), (ch) => ch.charCodeAt(0) / 255);
const LUT_SIZE = 1024;

/** The motion loop: seconds, frames, and the colour phase as [mean, then cos and sin per harmonic] plus a frame offset. */
export const LOOP_SECONDS = 14;
const FRAMES = 420;
const HARMONICS = [1, 2, 3, 4, 8, 16, 24];
const PHASE_TERMS = [
  -0.026, -1.14, 1.583, -0.594, 0.644, -1.818, 1.32, -1.967, -1.997, -0.98, 0.404, -0.314, 0.605,
  -0.153, -0.353,
];
const PHASE_OFFSET = 322;
/** The moment the Clovy icon shows, in seconds into the loop: the frame its Inner Glow export was cut from. */
export const ICON_TIME = 3.89;

// ---------------------------------------------------------------------------------------------------------------------------
// Mesh

type Vec3 = [number, number, number];

class MeshBuilder {
  positions: number[] = [];
  indices: number[] = [];
  vertex(x: number, y: number, z: number) {
    this.positions.push(x, y, z);
    return this.positions.length / 3 - 1;
  }
  /** Stitches rows of vertex ids, where a one-vertex row is a pole, into triangles. */
  stitch(rows: number[][], across: number) {
    for (let a = 0; a < rows.length - 1; a++) {
      const top = rows[a];
      const bottom = rows[a + 1];
      for (let k = 0; k < across; k++) {
        if (top.length === 1) this.indices.push(top[0], bottom[k], bottom[k + 1]);
        else if (bottom.length === 1) this.indices.push(top[k], bottom[0], top[k + 1]);
        else this.indices.push(top[k], bottom[k], bottom[k + 1], top[k], bottom[k + 1], top[k + 1]);
      }
    }
  }
}

/** The petal's centre line in the (out, up) plane: its angle from the flower axis, integrated along its length from its claw. */
function spine(
  length: number,
  r0: number,
  h0: number,
  angleAt: (s: number) => number,
  steps: number,
) {
  const out = new Float64Array(steps + 1),
    up = new Float64Array(steps + 1),
    angle = new Float64Array(steps + 1);
  out[0] = r0;
  up[0] = h0;
  angle[0] = angleAt(0);
  const ds = length / steps;
  for (let k = 1; k <= steps; k++) {
    angle[k] = angleAt(k / steps);
    const mid = (angle[k] + angle[k - 1]) / 2;
    out[k] = out[k - 1] + Math.sin(mid) * ds;
    up[k] = up[k - 1] + Math.cos(mid) * ds;
  }
  return (s: number): Vec3 => {
    const x = clamp(s, 0, 1) * steps;
    const k = Math.min(steps - 1, Math.floor(x));
    const t = x - k;
    return [
      out[k] + (out[k + 1] - out[k]) * t,
      up[k] + (up[k + 1] - up[k]) * t,
      angle[k] + (angle[k + 1] - angle[k]) * t,
    ];
  };
}

/** One puffy petal: its flat outline inflated like an ellipsoid, laid along its spine and cupped across its width. */
function petal(mesh: MeshBuilder, i: number, opened: number, rows: number, columns: number) {
  const length = lerp(BUD.length, PETAL.length, opened);
  const halfMax = PETAL.width * length,
    widestAt = PETAL.widest * length;
  const cup = lerp(BUD.cup, PETAL.cup, opened);
  const fromAxis = [
    lerp(BUD.baseAngle, PETAL.baseAngle, opened),
    lerp(BUD.tipAngle, PETAL.tipAngle, opened),
  ];
  const centre = spine(
    length,
    lerp(BUD.clawRadius, PETAL.clawRadius, opened),
    PETAL.clawHeight,
    (s: number) => (fromAxis[0] + (fromAxis[1] - fromAxis[0]) * Math.pow(s, PETAL.curl)) * DEG,
    192,
  );
  const turn = (i * 72 + 90) * DEG,
    outX = Math.cos(turn),
    outZ = Math.sin(turn),
    sideX = -Math.sin(turn),
    sideZ = Math.cos(turn);

  const halfWidth = (y: number) => {
    if (y <= widestAt) {
      const u = clamp(y / widestAt, 0, 1);
      return halfMax * (PETAL.claw + (1 - PETAL.claw) * (1 - Math.pow(1 - u, PETAL.basePow)));
    }
    const u = clamp((y - widestAt) / (length - widestAt), 0, 1);
    return halfMax * Math.pow(Math.max(0, 1 - u * u), PETAL.tipPow);
  };
  const thickness = (y: number) =>
    PETAL.thickness *
    halfMax *
    (PETAL.clawThickness + (1 - PETAL.clawThickness) * ease(y / (PETAL.thicknessReach * length)));
  const middle = 0.5 * length;
  const reach = (psi: number) => {
    const dx = Math.sin(psi),
      dy = Math.cos(psi);
    let lo = 0,
      hi = 2 * length;
    for (let k = 0; k < 38; k++) {
      const m = (lo + hi) / 2,
        x = dx * m,
        y = middle + dy * m;
      if (y >= 0 && y <= length && Math.abs(x) <= halfWidth(y)) lo = m;
      else hi = m;
    }
    return lo;
  };
  const point = (beta: number, psi: number, r0: number): Vec3 => {
    const s = Math.sin(beta),
      radius = r0 * s;
    const x = Math.sin(psi) * radius,
      y = middle + Math.cos(psi) * radius;
    const [out, up, angle] = centre(y / length);
    const normalOut = -Math.cos(angle),
      normalUp = Math.sin(angle);
    const lift = thickness(y) * Math.cos(beta) + cup * x * x;
    return [
      outX * out + sideX * x + outX * normalOut * lift,
      up + normalUp * lift,
      outZ * out + sideZ * x + outZ * normalOut * lift,
    ];
  };

  const pole = reach(0);
  const around: [number, number][] = [];
  for (let k = 0; k <= columns; k++) {
    const psi = Math.PI + (k / columns) * TAU + 0.6 * Math.sin((k / columns) * TAU);
    around.push([psi, reach(psi)]);
  }
  const grid: number[][] = [];
  for (let a = 0; a <= rows; a++) {
    const beta = (a / rows) * Math.PI;
    if (a === 0 || a === rows) grid.push([mesh.vertex(...point(beta, 0, pole))]);
    else grid.push(around.map(([psi, r0]) => mesh.vertex(...point(beta, psi, r0))));
  }
  mesh.stitch(grid, columns);
}

/** The small tucked core in the throat. */
function core(mesh: MeshBuilder, around: number, down: number) {
  const [height, radius, cy] = [0.048, 0.098, 0.022];
  const grid: number[][] = [];
  for (let k = 0; k <= down; k++) {
    const th = (k / down) * Math.PI,
      st = Math.sin(th),
      ct = Math.cos(th);
    if (k === 0 || k === down) {
      grid.push([mesh.vertex(0, cy + height * (k === 0 ? 1 : -1), 0)]);
      continue;
    }
    const row: number[] = [];
    for (let s = 0; s <= around; s++) {
      const ph = (s / around) * TAU;
      row.push(
        mesh.vertex(radius * (st * Math.cos(ph)), cy + height * ct, radius * (st * Math.sin(ph))),
      );
    }
    grid.push(row);
  }
  mesh.stitch(grid, around);
}

/** The flower at `open` (0 bud, 1 the mark) and `detail` (1 full): { positions, indices }. */
export function buildMesh(open = 1, detail = 1) {
  const n = (count: number) => Math.max(3, Math.round(count * detail));
  const mesh = new MeshBuilder();
  for (let i = 0; i < 5; i++) {
    const opened = open >= 1 ? 1 : ease((open - STAGGER * OPEN_ORDER[i]) / SPAN);
    petal(mesh, i, opened, n(36), 2 * n(72));
  }
  core(mesh, n(20), n(10));
  return { positions: new Float32Array(mesh.positions), indices: new Uint32Array(mesh.indices) };
}

// ---------------------------------------------------------------------------------------------------------------------------
// Motion and colour

const rotateX = (a: number) => [1, 0, 0, 0, Math.cos(a), -Math.sin(a), 0, Math.sin(a), Math.cos(a)];
const rotateY = (a: number) => [Math.cos(a), 0, Math.sin(a), 0, 1, 0, -Math.sin(a), 0, Math.cos(a)];
const times = (A: number[], B: number[]) =>
  [0, 1, 2].flatMap((r) =>
    [0, 1, 2].map((c) => A[r * 3] * B[c] + A[r * 3 + 1] * B[3 + c] + A[r * 3 + 2] * B[6 + c]),
  );
const FACE = times(rotateX(Math.PI / 2 - POSE.tilt * DEG), rotateY(POSE.yaw * DEG));

/** The pose and colour phase `seconds` into the loop. */
export function frameAt(seconds: number) {
  const f = ((((seconds * FRAMES) / LOOP_SECONDS) % FRAMES) + FRAMES) % FRAMES;
  let wobble = PHASE_TERMS[0];
  HARMONICS.forEach((h, k) => {
    wobble =
      wobble +
      PHASE_TERMS[1 + 2 * k] * Math.cos((TAU * h * f) / FRAMES) +
      PHASE_TERMS[2 + 2 * k] * Math.sin((TAU * h * f) / FRAMES);
  });
  return {
    rotation: FACE,
    scale: 1 + POSE.breath * Math.sin((TAU * POSE.breaths * f) / FRAMES),
    phase: (f + wobble + PHASE_OFFSET) / FRAMES,
  };
}

/** Repeats a box blur `passes` times; `wrap` reads round the ends, otherwise the window shrinks at them. */
function blur(values: Float32Array, stride: number, radius: number, passes: number, wrap: boolean) {
  const n = values.length / stride,
    out = new Float32Array(values),
    tmp = new Float32Array(values.length);
  for (let pass = 0; pass < passes; pass++) {
    for (let i = 0; i < n; i++) {
      const lo = wrap ? i - radius : Math.max(0, i - radius),
        hi = wrap ? i + radius : Math.min(n - 1, i + radius);
      for (let c = 0; c < stride; c++) {
        let sum = 0;
        for (let j = lo; j <= hi; j++) sum += out[(((j % n) + n) % n) * stride + c];
        tmp[i * stride + c] = sum / (hi - lo + 1);
      }
    }
    out.set(tmp);
  }
  return out;
}

/** The band, softened and stretched back to 0..1. */
function bandTexels() {
  const soft = blur(BAND, 1, 3, 3, true);
  let lo = 1,
    hi = 0;
  for (const v of soft) {
    if (v < lo) lo = v;
    if (v > hi) hi = v;
  }
  for (let i = 0; i < soft.length; i++) soft[i] = (soft[i] - lo) / (hi - lo || 1);
  return soft;
}

/** LUT_SIZE colours evenly over the ramp, softened so the stops leave no creases, as RGBA floats. */
function rampTexels(ramp: [number, string][]) {
  const stops: number[][] = ramp.map(([at, hex]) => [
    at,
    ...[1, 3, 5].map((k) => parseInt(hex.slice(k, k + 2), 16)),
  ]);
  const first = stops[0][0],
    last = stops[stops.length - 1][0],
    rgb = new Float32Array(LUT_SIZE * 3);
  for (let i = 0, k = 0; i < LUT_SIZE; i++) {
    const at = first + ((last - first) * i) / (LUT_SIZE - 1);
    while (k < stops.length - 2 && stops[k + 1][0] < at) k++;
    const p = stops[k],
      q = stops[k + 1],
      t = clamp((at - p[0]) / (q[0] - p[0]), 0, 1);
    for (let c = 0; c < 3; c++) rgb[i * 3 + c] = (p[c + 1] + (q[c + 1] - p[c + 1]) * t) / 255;
  }
  const soft = blur(rgb, 3, 28, 3, false),
    rgba = new Float32Array(LUT_SIZE * 4);
  for (let i = 0; i < LUT_SIZE; i++)
    rgba.set([soft[i * 3], soft[i * 3 + 1], soft[i * 3 + 2], 1], i * 4);
  return rgba;
}

// ---------------------------------------------------------------------------------------------------------------------------
// Drawing

const SCENE_VS = `#version 300 es
in vec3 position;
uniform mat3 rotation;
uniform vec3 offset;
uniform float scale, eye;
uniform vec2 focal, depth;
uniform vec4 crop;
out vec3 local;
out float near;
void main() {
  local = position;
  vec3 p = rotation * position * scale + offset;
  float zc = eye - p.z;
  near = p.z;
  gl_Position = vec4((focal * p.xy - crop.xy * zc) * crop.zw, depth.x * zc + depth.y, zc);
}`;

// Every point's colour comes from the ramp by the band at the colour phase plus FLOW per unit of a flow coordinate. Radial
// rises toward each petal's tip and falls with distance from the axis, so the colour runs in and out the same on every petal;
// orbit adds a direction that turns with the phase, so a band of light circles from petal to petal; spiral mixes the two;
// depth is nearness to the camera, so light sweeps front to back.
const SCENE_FS = `#version 300 es
precision highp float;
in vec3 local;
in float near;
uniform float phase, flow;
uniform int mode;
uniform highp sampler2D band, ramp;
out vec4 colour;
void main() {
  float radius = length(local.xz);
  float turn = phase * 6.28318530718;
  float orbit = dot(local.xz, vec2(cos(turn), sin(turn)));
  float u;
  if (mode == 1) u = phase + flow * (0.65 * near + 0.85 * orbit);
  else if (mode == 2) u = phase + flow * (0.55 * near + 0.70 * orbit - 0.55 * radius);
  else if (mode == 3) u = phase + flow * (1.05 * local.y - 0.82 * radius);
  else u = phase + flow * near;
  float x = fract(u) * ${BAND.length}.0;
  int k = int(floor(x));
  float v = mix(texelFetch(band, ivec2(k, 0), 0).r, texelFetch(band, ivec2((k + 1) % ${BAND.length}, 0), 0).r, x - float(k));
  float at = clamp(v, 0.0, 1.0) * ${LUT_SIZE - 1}.0;
  int i0 = int(floor(at));
  int i1 = min(i0 + 1, ${LUT_SIZE - 1});
  colour = vec4(mix(texelFetch(ramp, ivec2(i0, 0), 0).rgb, texelFetch(ramp, ivec2(i1, 0), 0).rgb, fract(at)), 1.0);
}`;

const QUAD_VS = `#version 300 es
void main() { vec2 p = vec2(gl_VertexID & 1, gl_VertexID >> 1) * 4.0 - 1.0; gl_Position = vec4(p, 0.0, 1.0); }`;

// Averages the ss x ss samples behind each pixel, premultiplied, so the flower sits on whatever is behind the canvas.
const RESOLVE_FS = `#version 300 es
precision highp float;
uniform highp sampler2D scene;
uniform int ss;
out vec4 colour;
void main() {
  ivec2 p = ivec2(gl_FragCoord.xy) * ss;
  vec4 sum = vec4(0.0);
  for (int y = 0; y < ss; y++) for (int x = 0; x < ss; x++) sum += texelFetch(scene, p + ivec2(x, y), 0);
  colour = sum / float(ss * ss);
}`;

export interface Blossom {
  /** Draws the frame `seconds` into the loop. */
  draw(seconds: number): void;
  /** Rebuilds the flower at `open` (0 bud, 1 the mark) and mesh `detail` (1 full). */
  setOpen(open: number, detail?: number): void;
  setFlow(flow: BlossomFlow): void;
  size(): { width: number; height: number; ss: number };
  dispose(): void;
}

/**
 * Mounts the blossom on `canvas` (sized by its CSS box and devicePixelRatio, or `pixels` [w, h]). Returns null without WebGL2
 * or float render targets.
 */
export function mountBlossom(
  canvas: HTMLCanvasElement,
  {
    ss = 2,
    pixels = null,
    flow = "depth",
  }: { ss?: number; pixels?: [number, number] | null; flow?: BlossomFlow } = {},
): Blossom | null {
  if (typeof WebGL2RenderingContext === "undefined") return null;
  const gl = canvas.getContext("webgl2", {
    alpha: true,
    premultipliedAlpha: true,
    antialias: false,
    depth: false,
    stencil: false,
  });
  if (!gl || gl.isContextLost() || !gl.getExtension("EXT_color_buffer_float")) return null;

  const program = (vs: string, fs: string) => {
    const p = gl.createProgram() as WebGLProgram;
    for (const [type, source] of [
      [gl.VERTEX_SHADER, vs],
      [gl.FRAGMENT_SHADER, fs],
    ] as const) {
      const s = gl.createShader(type) as WebGLShader;
      gl.shaderSource(s, source);
      gl.compileShader(s);
      if (!gl.getShaderParameter(s, gl.COMPILE_STATUS))
        throw new Error(`blossom shader: ${gl.getShaderInfoLog(s)}`);
      gl.attachShader(p, s);
    }
    gl.linkProgram(p);
    if (!gl.getProgramParameter(p, gl.LINK_STATUS))
      throw new Error(`blossom program: ${gl.getProgramInfoLog(p)}`);
    const u: Record<string, WebGLUniformLocation | null> = {};
    for (let i = 0; i < gl.getProgramParameter(p, gl.ACTIVE_UNIFORMS); i++) {
      const name = (gl.getActiveUniform(p, i) as WebGLActiveInfo).name;
      u[name] = gl.getUniformLocation(p, name);
    }
    return { p, u };
  };
  const texture = (
    internal: number,
    format: number,
    type: number,
    w: number,
    h: number,
    data: Float32Array | null,
  ) => {
    const t = gl.createTexture() as WebGLTexture;
    gl.bindTexture(gl.TEXTURE_2D, t);
    gl.texImage2D(gl.TEXTURE_2D, 0, internal, w, h, 0, format, type, data);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    return t;
  };

  const scene = program(SCENE_VS, SCENE_FS);
  const resolve = program(QUAD_VS, RESOLVE_FS);
  const vao = gl.createVertexArray();
  const vertexBuffer = gl.createBuffer();
  const indexBuffer = gl.createBuffer();
  gl.bindVertexArray(vao);
  gl.bindBuffer(gl.ARRAY_BUFFER, vertexBuffer);
  const at = gl.getAttribLocation(scene.p, "position");
  gl.enableVertexAttribArray(at);
  gl.vertexAttribPointer(at, 3, gl.FLOAT, false, 0, 0);
  gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, indexBuffer);
  gl.bindVertexArray(null);
  const bandTexture = texture(gl.R32F, gl.RED, gl.FLOAT, BAND.length, 1, bandTexels());
  const rampTexture = texture(gl.RGBA32F, gl.RGBA, gl.FLOAT, LUT_SIZE, 1, rampTexels(MOSSLINE));
  const depthBuffer = gl.createRenderbuffer();
  const frame = gl.createFramebuffer();
  let colourTexture: WebGLTexture | null = null;
  let target: Vec3 = [0, 0, 0];
  let count = 0;
  let open = -1;
  let detail = -1;
  let mode: number = FLOWS[flow];

  const setOpen = (value: number, level = 1) => {
    const next = clamp(value, 0, 1);
    if (next === open && level === detail) return;
    open = next;
    detail = level;
    const mesh = buildMesh(open, detail);
    gl.bindVertexArray(vao);
    gl.bindBuffer(gl.ARRAY_BUFFER, vertexBuffer);
    gl.bufferData(gl.ARRAY_BUFFER, mesh.positions, gl.DYNAMIC_DRAW);
    gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, indexBuffer);
    gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, mesh.indices, gl.DYNAMIC_DRAW);
    gl.bindVertexArray(null);
    count = mesh.indices.length;
  };

  const fitCanvas = () => {
    if (pixels) [canvas.width, canvas.height] = pixels;
    else {
      // The layout size, which ignores CSS transforms, so the canvas keeps one backing size while it scales in.
      const r = devicePixelRatio || 1;
      canvas.width = Math.max(1, Math.round(canvas.clientWidth * r));
      canvas.height = Math.max(1, Math.round(canvas.clientHeight * r));
    }
    const w = canvas.width,
      h = canvas.height,
      most = gl.getParameter(gl.MAX_TEXTURE_SIZE);
    let s = ss;
    while (s > 1 && Math.max(w, h) * s > most) s--;
    if (target[0] === w && target[1] === h && target[2] === s) return;
    target = [w, h, s];
    if (colourTexture) gl.deleteTexture(colourTexture);
    colourTexture = texture(gl.RGBA16F, gl.RGBA, gl.HALF_FLOAT, w * s, h * s, null);
    gl.bindRenderbuffer(gl.RENDERBUFFER, depthBuffer);
    gl.renderbufferStorage(gl.RENDERBUFFER, gl.DEPTH_COMPONENT24, w * s, h * s);
    gl.bindFramebuffer(gl.FRAMEBUFFER, frame);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, colourTexture, 0);
    gl.framebufferRenderbuffer(gl.FRAMEBUFFER, gl.DEPTH_ATTACHMENT, gl.RENDERBUFFER, depthBuffer);
  };

  const draw = (seconds: number) => {
    if (open < 0) setOpen(1);
    fitCanvas();
    const [w, h, s] = target,
      m = frameAt(seconds),
      D = POSE.distance,
      near = Math.min(0.05, D / 2),
      far = D + 50;
    gl.bindFramebuffer(gl.FRAMEBUFFER, frame);
    gl.viewport(0, 0, w * s, h * s);
    gl.clearColor(0, 0, 0, 0);
    gl.clearDepth(1);
    gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
    gl.useProgram(scene.p);
    gl.enable(gl.DEPTH_TEST);
    gl.depthFunc(gl.LESS);
    gl.uniformMatrix3fv(scene.u.rotation, true, m.rotation);
    gl.uniform3f(scene.u.offset, 0, POSE.y, 0);
    gl.uniform1f(scene.u.scale, m.scale);
    gl.uniform1f(scene.u.eye, D);
    gl.uniform2f(scene.u.focal, (2 * h * D) / (POSE.frameHeight * w), (2 * D) / POSE.frameHeight);
    gl.uniform2f(scene.u.depth, (far + near) / (far - near), (-2 * far * near) / (far - near));
    gl.uniform4f(scene.u.crop, 0, 0, 1, 1);
    gl.uniform1f(scene.u.phase, m.phase - Math.floor(m.phase));
    gl.uniform1f(scene.u.flow, FLOW);
    gl.uniform1i(scene.u.mode, mode);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, bandTexture);
    gl.uniform1i(scene.u.band, 0);
    gl.activeTexture(gl.TEXTURE1);
    gl.bindTexture(gl.TEXTURE_2D, rampTexture);
    gl.uniform1i(scene.u.ramp, 1);
    gl.bindVertexArray(vao);
    gl.drawElements(gl.TRIANGLES, count, gl.UNSIGNED_INT, 0);
    gl.bindVertexArray(null);
    gl.disable(gl.DEPTH_TEST);

    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    gl.viewport(0, 0, w, h);
    gl.useProgram(resolve.p);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, colourTexture);
    gl.uniform1i(resolve.u.scene, 0);
    gl.uniform1i(resolve.u.ss, s);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  };

  return {
    draw,
    setOpen,
    setFlow(name: BlossomFlow) {
      mode = FLOWS[name];
    },
    size: () => ({ width: target[0], height: target[1], ss: target[2] }),
    dispose() {
      for (const t of [bandTexture, rampTexture, colourTexture]) if (t) gl.deleteTexture(t);
      gl.deleteBuffer(vertexBuffer);
      gl.deleteBuffer(indexBuffer);
      gl.deleteVertexArray(vao);
      gl.deleteRenderbuffer(depthBuffer);
      gl.deleteFramebuffer(frame);
      gl.deleteProgram(scene.p);
      gl.deleteProgram(resolve.p);
      gl.getExtension("WEBGL_lose_context")?.loseContext();
    },
  };
}
