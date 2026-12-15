import { describe, expect, it } from "vitest";
import { buildMesh, frameAt, ICON_TIME } from "../mossline/onboarding/blossom";

/** Sums that pin the mesh to the studio's, so an edit that moves any vertex fails here. */
function checksum(open: number, detail: number) {
  const { positions, indices } = buildMesh(open, detail);
  let sum = 0;
  let weighted = 0;
  positions.forEach((v, i) => {
    sum += v;
    weighted += v * ((i % 97) + 1);
  });
  return {
    vertices: positions.length / 3,
    indices: indices.length,
    sum: sum.toPrecision(12),
    weighted: weighted.toPrecision(12),
  };
}

describe("welcome blossom", () => {
  it("builds the open flower the studio draws", () => {
    expect(checksum(1, 1)).toEqual({
      vertices: 25576,
      indices: 152280,
      sum: "2230.72429430",
      weighted: "109051.868722",
    });
  });

  it("builds the bud and the half-open flower the intro passes through", () => {
    expect(checksum(0, 0.55)).toEqual({
      vertices: 7767,
      indices: 45930,
      sum: "1458.00287465",
      weighted: "71407.4858496",
    });
    expect(checksum(0.5, 0.55).sum).toBe("1554.54185726");
  });

  it("settles on the icon's moment of the loop", () => {
    expect(ICON_TIME).toBe(3.89);
    const frame = frameAt(ICON_TIME);
    expect(frame.scale).toBe(0.994855642635188);
    expect(frame.phase).toBe(1.0405637022409588);
  });
});
