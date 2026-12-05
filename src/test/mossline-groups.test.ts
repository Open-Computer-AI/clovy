import { describe, expect, it } from "vitest";
import {
  type AgentGroup,
  createGroup,
  deleteGroup,
  moveGroup,
  moveToGroup,
  renameGroup,
  savedGroups,
  ungroup,
} from "../mossline/groups";
import { sidebarLayout } from "../mossline/model";

const technical: AgentGroup = { id: "t", name: "Technical", members: ["dot", "grok-a"] };
const content: AgentGroup = { id: "c", name: "Content", members: ["dot-2", "dot-3"] };

describe("Your sidebar groups", () => {
  it("puts your groups after loose agents and before the service families", () => {
    const ids = [
      "instinct",
      "boardy",
      "dot",
      "dot-2",
      "dot-3",
      "dot-4",
      "grok-a",
      "grok-b",
    ] as const;
    expect(sidebarLayout([...ids], [], [technical, content])).toEqual([
      { kind: "agent", id: "instinct" },
      { kind: "agent", id: "boardy" },
      // dot-4 is the only Dot left, so it stands alone like any family of one.
      { kind: "agent", id: "dot-4" },
      { kind: "agent", id: "grok-b" },
      { kind: "group", group: technical, ids: ["dot", "grok-a"] },
      { kind: "group", group: content, ids: ["dot-2", "dot-3"] },
    ]);
  });

  it("shows only members that are here, and hides a group whose members are all gone", () => {
    const layout = sidebarLayout(["instinct", "dot-2"], [], [technical, content]);
    expect(layout).toEqual([
      { kind: "agent", id: "instinct" },
      { kind: "group", group: content, ids: ["dot-2"] },
    ]);
  });

  it("moves an agent between groups, at a place, and reorders within one", () => {
    const moved = moveToGroup([technical, content], "dot", "c", 1);
    expect(moved).toEqual([
      { ...technical, members: ["grok-a"] },
      { ...content, members: ["dot-2", "dot", "dot-3"] },
    ]);
    // Within Content: dot-2 to the end (before nothing), then back to the front.
    expect(moveToGroup([content], "dot-2", "c")[0].members).toEqual(["dot-3", "dot-2"]);
    expect(moveToGroup([content], "dot-3", "c", 0)[0].members).toEqual(["dot-3", "dot-2"]);
    // Index counts the agent's old slot, which goes before it lands.
    expect(
      moveToGroup([{ ...content, members: ["a", "b", "c"] as never }], "a" as never, "c", 2)[0]
        .members,
    ).toEqual(["b", "a", "c"]);
  });

  it("drops a group you empty, and never an agent", () => {
    const solo: AgentGroup = { id: "s", name: "Solo", members: ["dot"] };
    expect(ungroup([solo, content], "dot")).toEqual([content]);
    expect(moveToGroup([solo, content], "dot", "c")).toEqual([
      { ...content, members: ["dot-2", "dot-3", "dot"] },
    ]);
    expect(deleteGroup([technical, content], "t")).toEqual([content]);
  });

  it("starts a group around an agent, taking it from its old group", () => {
    expect(createGroup([technical], "n", "New group", ["dot"])).toEqual([
      { ...technical, members: ["grok-a"] },
      { id: "n", name: "New group", members: ["dot"] },
    ]);
  });

  it("shows a group you just made while it is still empty, and keeps it through other moves", () => {
    const fresh: AgentGroup = { id: "f", name: "New group", members: [] };
    expect(sidebarLayout(["instinct"], [], [fresh])).toEqual([
      { kind: "agent", id: "instinct" },
      { kind: "group", group: fresh, ids: [] },
    ]);
    // Moving an agent elsewhere drops only the group it left.
    const solo: AgentGroup = { id: "s", name: "Solo", members: ["dot"] };
    expect(moveToGroup([solo, fresh, content], "dot", "c")).toEqual([
      fresh,
      { ...content, members: ["dot-2", "dot-3", "dot"] },
    ]);
  });

  it("places a new group after the one you made it from, and reorders groups", () => {
    const made = createGroup([technical, content], "n", "New group", [], "t");
    expect(made.map((group) => group.id)).toEqual(["t", "n", "c"]);
    expect(createGroup([technical], "n", "x").map((group) => group.id)).toEqual(["t", "n"]);
    expect(moveGroup(made, "c", 0).map((group) => group.id)).toEqual(["c", "t", "n"]);
    expect(moveGroup(made, "t", 9).map((group) => group.id)).toEqual(["n", "c", "t"]);
  });

  it("keeps a name when the new one is blank, and caps its length", () => {
    expect(renameGroup([technical], "t", "   ")[0].name).toBe("Technical");
    expect(renameGroup([technical], "t", "  Sales  ")[0].name).toBe("Sales");
    expect(renameGroup([technical], "t", "x".repeat(60))[0].name).toHaveLength(40);
  });

  it("reads saved groups defensively, one group per agent", () => {
    expect(savedGroups(null)).toEqual([]);
    expect(
      savedGroups([
        technical,
        { id: "dup", name: "", members: ["dot", "dot-4"] },
        { id: 3, name: "Bad", members: [] },
        "junk",
      ]),
    ).toEqual([technical, { id: "dup", name: "New group", members: ["dot-4"] }]);
  });
});
