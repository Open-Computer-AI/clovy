import { describe, expect, it } from "vitest";
import {
  type DotAppearance,
  encodeOrbitAppearance,
  mapDotActivityKind,
  OrbitActivityKind,
} from "../mossline/orbitState";

function readAscii(bytes: Uint8Array, start: number, length: number) {
  return new TextDecoder().decode(bytes.slice(start, start + length));
}

describe("encodeOrbitAppearance", () => {
  it("encodes a schema v3 hereCharacter preset with ORBAST1 and ORBHERE1 tags", () => {
    const alfred: DotAppearance = {
      schemaVersion: 3,
      shape: "rounded_triangle",
      color: "blue",
      eyes: "classic",
      eyewear: "none",
      accessories: ["headphones"],
      accessoryColors: { headphones: "red", feather: "green" },
      depth: 0.5,
      hereCharacter: { id: "alfred", name: "Alfred" },
    };
    const encoded = encodeOrbitAppearance(alfred);
    expect(encoded).toBeInstanceOf(Uint8Array);
    expect(encoded).not.toBeNull();
    const bytes = encoded as Uint8Array;
    expect(readAscii(bytes, 0, 8)).toBe("ORBAST1\0");
    const fullText = new TextDecoder("latin1").decode(bytes);
    expect(fullText).toContain("rounded_triangle");
    expect(fullText).toContain("headphones");
    expect(fullText).not.toContain("feather");
    expect(fullText).toContain("ORBHERE1");
    expect(fullText).toContain("Alfred");
  });

  it("encodes a schema v5 character with model, materials, and ORBFLAG1", () => {
    const blossie: DotAppearance = {
      schemaVersion: 5,
      shape: "blossie",
      color: "pink",
      eyes: "happy",
      eyewear: "none",
      accessories: [],
      depth: 0.6,
      model: {
        body: { variant: "soft", scale: [1, 1.1, 1] },
        eyeMount: "body",
        materials: {
          body: { albedo: [0.9, 0.5, 0.7], roughness: 0.7, surface: "gloss" },
        },
        restingEyeClosure: 0.2,
      },
      sourceCharacter: { id: "blossie", name: "Blossie" },
    };
    const encoded = encodeOrbitAppearance(blossie);
    expect(encoded).not.toBeNull();
    const fullText = new TextDecoder("latin1").decode(encoded as Uint8Array);
    expect(fullText).toContain("ORBRIG1\0");
    expect(fullText).toContain("ORBFLAG1");
    expect(fullText).toContain("Blossie");
  });

  it("rejects invalid appearances cleanly", () => {
    expect(encodeOrbitAppearance(null)).toBeNull();
    expect(encodeOrbitAppearance({ schemaVersion: 3, shape: "circle" })).toBeNull();
    expect(
      encodeOrbitAppearance({
        schemaVersion: 3,
        shape: "circle",
        color: "blue",
        eyes: "none",
        eyewear: "none",
        accessories: [],
        depth: 0.5,
        // missing hereCharacter for v3
      }),
    ).toBeNull();
  });
});

describe("mapDotActivityKind", () => {
  it("maps open approvals, emoji/text working statuses, and typing to Orbit ActivityKind", () => {
    expect(mapDotActivityKind({ hasOpenAsk: true, typing: true })).toBe(
      OrbitActivityKind.NeedsInput,
    );
    expect(mapDotActivityKind({ status: { shortText: "🔍 Searching web" }, typing: true })).toBe(
      OrbitActivityKind.Searching,
    );
    expect(mapDotActivityKind({ status: { text: "Thinking through options" } })).toBe(
      OrbitActivityKind.Thinking,
    );
    expect(mapDotActivityKind({ status: { shortText: "🎨 Creating image" } })).toBe(
      OrbitActivityKind.Creating,
    );
    expect(mapDotActivityKind({ typing: true })).toBe(OrbitActivityKind.Working);
    expect(mapDotActivityKind({})).toBe(OrbitActivityKind.None);
  });
});
