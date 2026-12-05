/**
 * Encodes a ChatGPT Dot character `appearance` JSON object into the binary
 * `ORBAST1` buffer consumed by ChatGPT's Orbit 3D character frame.
 */

export type Vec2 = [number, number];
export type Vec3 = [number, number, number];

export type DotPartTransform = {
  offset?: Vec3;
  rotation?: Vec3;
  scale?: Vec3;
};

export type DotMaterial = {
  albedo?: Vec3;
  roughness?: number;
  reflectance?: number;
  surface?: string;
  glowIntensity?: number;
};

export type DotCharacterModel = {
  body?: {
    variant?: string;
    scale?: Vec3;
    upperStart?: number;
    upperScale?: number;
    volume?: {
      halfDepth?: number;
      shoulderFullness?: number;
      lobes?: { center: Vec2; radius: Vec2; strength: number }[];
    };
  };
  eyes?: {
    position: Vec3;
    rotation?: Vec3;
    scale?: Vec3;
    reflectX?: boolean;
    surfaceRelative?: boolean;
  }[];
  eyeMount?: "authored" | "body" | "body-fixed";
  closedLidScale?: Vec3;
  pupilScale?: Vec3;
  eyewear?: DotPartTransform;
  eyewearBridge?: boolean;
  eyewearVariant?: "round_sunglasses_no_sidecaps";
  accessories?: Record<string, DotPartTransform>;
  materials?: Record<string, DotMaterial>;
  headphones?: {
    top?: number;
    cushionScale?: Vec3;
    bandThicknessScale?: number;
  };
  restingEyeClosure?: number;
  eyewearSurfaceAlignment?: number;
  eyeGazeScale?: Vec2;
};

export type DotAppearance = {
  schemaVersion: number;
  studioShape?: string;
  studioGallerySlot?: string;
  shape: string;
  color: string;
  eyes: string;
  eyewear: string;
  accessories: string[];
  accessoryColors?: Record<string, string>;
  flowerCenter?: boolean;
  depth: number;
  model?: DotCharacterModel;
  hereCharacter?: { id: string; name: string };
  sourceCharacter?: { id: string; name: string };
};

/** Subset of Orbit's ActivityKind enum used to drive live Dot animations. */
export const OrbitActivityKind = {
  None: 0,
  Working: 1,
  Searching: 2,
  Creating: 3,
  Payment: 4,
  Thinking: 5,
  NeedsInput: 6,
  Ready: 7,
  Paused: 8,
  Error: 9,
} as const;

export type OrbitActivityKindValue = (typeof OrbitActivityKind)[keyof typeof OrbitActivityKind];

export type DotWorkingStatus = {
  text?: string;
  shortText?: string;
  shimmer?: boolean;
  revision?: number;
};

/**
 * Maps a Dot's live signals (open approval/question card, ChatGPT header
 * working status text/emoji, and Matrix typing indicator) to an Orbit
 * `ActivityKind` number.
 */
export function mapDotActivityKind({
  status,
  typing,
  hasOpenAsk,
}: {
  status?: DotWorkingStatus | null;
  typing?: boolean;
  hasOpenAsk?: boolean;
}): OrbitActivityKindValue {
  if (hasOpenAsk) return OrbitActivityKind.NeedsInput;
  const label = `${status?.shortText ?? ""} ${status?.text ?? ""}`.trim().toLowerCase();
  if (label) {
    if (/search|brows|web|look\s*up|read|🔍|🔎|🌐/u.test(label)) {
      return OrbitActivityKind.Searching;
    }
    if (/think|reason|plan|analyz|consider|💭|🧠|🤔/u.test(label)) {
      return OrbitActivityKind.Thinking;
    }
    if (/creat|writ|cod|build|draft|generat|edit|🎨|✍️|🛠/u.test(label)) {
      return OrbitActivityKind.Creating;
    }
    if (/wait|input|approv|confirm|permission|✋|⏳/u.test(label)) {
      return OrbitActivityKind.NeedsInput;
    }
    if (/error|fail|❌|⚠️/u.test(label)) {
      return OrbitActivityKind.Error;
    }
    return OrbitActivityKind.Working;
  }
  if (status?.shimmer || typing) return OrbitActivityKind.Working;
  return OrbitActivityKind.None;
}

const FILTERED_ACCESSORY_KEYS = new Set(["feather", "halo", "piercings", "moustache", "teardrop"]);

const EYE_MOUNT_CODE: Record<string, number> = {
  authored: 0,
  body: 1,
  "body-fixed": 2,
};

const encoder = new TextEncoder();

class OrbitWriter {
  readonly bytes: number[] = [];
  valid = true;

  tag(value: string) {
    for (const byte of encoder.encode(value)) this.bytes.push(byte);
  }

  text(value: string) {
    const encoded = encoder.encode(value);
    this.count(encoded.length);
    for (const byte of encoded) this.bytes.push(byte);
  }

  count(value: number) {
    const buffer = new ArrayBuffer(4);
    new DataView(buffer).setUint32(0, value, true);
    for (const byte of new Uint8Array(buffer)) this.bytes.push(byte);
  }

  scalar(value: number) {
    const buffer = new ArrayBuffer(4);
    const view = new DataView(buffer);
    view.setFloat32(0, value === 0 ? 0 : value, true);
    this.valid = this.valid && Number.isFinite(view.getFloat32(0, true));
    for (const byte of new Uint8Array(buffer)) this.bytes.push(byte);
  }

  flag(value: boolean) {
    this.bytes.push(value ? 1 : 0);
  }

  vector(values: readonly number[]) {
    for (const value of values) this.scalar(value);
  }

  part(part: DotPartTransform) {
    this.vector(part.offset ?? [0, 0, 0]);
    this.vector(part.rotation ?? [0, 0, 0]);
    this.vector(part.scale ?? [1, 1, 1]);
  }

  entries<T>(record: Record<string, T>, writeValue: (value: T) => void) {
    const pairs = Object.entries(record);
    if (pairs.length > 32) {
      this.valid = false;
      return;
    }
    pairs.sort(([left], [right]) => (left === right ? 0 : left < right ? -1 : 1));
    this.count(pairs.length);
    for (const [key, value] of pairs) {
      this.text(key);
      writeValue(value);
    }
  }
}

function isValidAppearance(raw: unknown): raw is DotAppearance {
  if (!raw || typeof raw !== "object") return false;
  const a = raw as Partial<DotAppearance>;
  if (
    typeof a.schemaVersion !== "number" ||
    ![1, 2, 3, 4, 5].includes(a.schemaVersion) ||
    typeof a.shape !== "string" ||
    typeof a.color !== "string" ||
    typeof a.eyes !== "string" ||
    typeof a.eyewear !== "string" ||
    !Array.isArray(a.accessories) ||
    a.accessories.length > 32 ||
    !a.accessories.every((item) => typeof item === "string") ||
    typeof a.depth !== "number" ||
    !Number.isFinite(a.depth)
  ) {
    return false;
  }
  const hasModel = a.model != null;
  if (hasModel && a.schemaVersion !== 2 && a.schemaVersion !== 5) return false;
  if ((a.schemaVersion === 3) !== (a.hereCharacter != null)) return false;
  if ((a.schemaVersion === 4 || a.schemaVersion === 5) !== (a.sourceCharacter != null)) {
    return false;
  }
  if (a.model?.eyeMount === "body-fixed" && a.model.eyes == null) return false;
  if (a.model?.eyewearVariant != null && a.eyewear !== "round_sunglasses") return false;
  return true;
}

/**
 * Convert a Dot `appearance` JSON object into the binary `ORBAST1` `Uint8Array`
 * accepted by Orbit's `frame.html`, or `null` if invalid.
 */
export function encodeOrbitAppearance(raw: unknown): Uint8Array | null {
  if (!isValidAppearance(raw)) return null;

  const appearance: DotAppearance =
    raw.studioShape === "donut" && raw.studioGallerySlot == null
      ? {
          schemaVersion: 2,
          shape: "circle",
          color: raw.color === "gray" ? "authored" : raw.color,
          eyes: "none",
          eyewear: "none",
          accessories: [],
          depth: 0.5,
        }
      : raw;

  const writer = new OrbitWriter();
  writer.tag("ORBAST1\0");
  writer.text(appearance.shape);
  writer.text(appearance.color);
  writer.text(appearance.eyes);
  writer.text(appearance.eyewear);

  writer.count(appearance.accessories.length);
  for (const item of appearance.accessories) writer.text(item);

  const filteredColors = Object.fromEntries(
    Object.entries(appearance.accessoryColors ?? {}).filter(
      ([key]) => appearance.accessories.includes(key) || !FILTERED_ACCESSORY_KEYS.has(key),
    ),
  );
  writer.entries(filteredColors, (value) => writer.text(value));
  writer.flag(false);
  writer.scalar(appearance.depth);

  const model = appearance.model;
  writer.flag(model != null);
  if (model != null) {
    writer.text(model.body?.variant ?? "");
    writer.vector(model.body?.scale ?? [1, 1, 1]);
    writer.scalar(model.body?.upperStart ?? 0.35);
    writer.scalar(model.body?.upperScale ?? 1);

    const volume = model.body?.volume;
    writer.flag(volume != null);
    if (volume != null) {
      writer.scalar(volume.halfDepth ?? 0.4);
      writer.scalar(volume.shoulderFullness ?? 1);
      const lobes = volume.lobes ?? [];
      writer.count(lobes.length);
      for (const lobe of lobes) {
        writer.vector(lobe.center);
        writer.vector(lobe.radius);
        writer.scalar(lobe.strength);
      }
    }

    writer.flag(model.eyes != null);
    for (const eye of model.eyes ?? []) {
      writer.vector(eye.position);
      writer.vector(eye.rotation ?? [0, 0, 0]);
      writer.vector(eye.scale ?? [1, 1, 1]);
      writer.flag(eye.reflectX ?? false);
      writer.flag(eye.surfaceRelative ?? false);
    }

    writer.bytes.push(EYE_MOUNT_CODE[model.eyeMount ?? "authored"] ?? 0);
    writer.text("");
    writer.vector(model.closedLidScale ?? [1, 1, 1]);
    writer.vector(model.pupilScale ?? [1, 1, 1]);

    writer.flag(model.eyewear != null);
    if (model.eyewear != null) writer.part(model.eyewear);
    writer.flag(model.eyewearBridge ?? false);

    writer.entries(model.accessories ?? {}, (part) => writer.part(part));
    writer.entries(model.materials ?? {}, (material) => {
      const mask =
        (material.albedo != null ? 1 : 0) +
        (material.roughness != null ? 2 : 0) +
        (material.reflectance != null ? 4 : 0) +
        (material.surface != null ? 8 : 0) +
        (material.glowIntensity != null ? 16 : 0);
      writer.bytes.push(mask);
      if (material.albedo != null) writer.vector(material.albedo);
      if (material.roughness != null) writer.scalar(material.roughness);
      if (material.reflectance != null) writer.scalar(material.reflectance);
      if (material.surface != null) writer.text(material.surface);
      if (material.glowIntensity != null) writer.scalar(material.glowIntensity);
    });

    writer.flag(model.headphones?.top != null);
    if (model.headphones?.top != null) writer.scalar(model.headphones.top);
    writer.vector(model.headphones?.cushionScale ?? [1, 1, 1]);

    if (model.eyewearVariant != null) {
      writer.tag("ORBEYE1\0");
      writer.text(model.eyewearVariant);
    }

    const restingEyeClosure = model.restingEyeClosure ?? 0;
    const bandThicknessScale = model.headphones?.bandThicknessScale ?? 1;
    const eyewearSurfaceAlignment = model.eyewearSurfaceAlignment ?? 1;
    const eyeGazeScale = model.eyeGazeScale ?? [1, 1];
    if (
      restingEyeClosure !== 0 ||
      bandThicknessScale !== 1 ||
      eyewearSurfaceAlignment !== 1 ||
      eyeGazeScale.some((axis) => axis !== 1)
    ) {
      writer.tag("ORBRIG1\0");
      writer.scalar(restingEyeClosure);
      writer.scalar(bandThicknessScale);
      writer.scalar(eyewearSurfaceAlignment);
      writer.vector(eyeGazeScale);
    }
  }

  const ref = appearance.hereCharacter ?? appearance.sourceCharacter;
  if (ref != null) {
    const tag =
      appearance.schemaVersion === 3
        ? "ORBHERE1"
        : appearance.schemaVersion === 4
          ? "ORBSRC01"
          : "ORBFLAG1";
    writer.tag(tag);
    writer.text(ref.id);
    writer.text(ref.name);
  }

  if (!writer.valid || writer.bytes.length > 65536) return null;
  return Uint8Array.from(writer.bytes);
}
