import { describe, expect, it } from "vitest";
import type { Connections, FoState } from "../mossline/model";
import {
  agentConnected,
  type ConnectInput,
  connectedRoute,
  onboardingAgents,
  openTarget,
} from "../mossline/onboarding/connected";

const ready = { label: "Connected", ready: true };
const waiting = { label: "Needs setup", ready: false };

function input(connections: Connections, extra: Partial<ConnectInput> = {}): ConnectInput {
  return { connections, slackReady: false, ...extra };
}

const foAccount: FoState = {
  route: "account",
  signedIn: true,
  account: "Fo",
  chats: [{ id: "fo-1", name: "Plans", pinned: true }],
};

describe("onboarding connected", () => {
  it("lists the five agents in order", () => {
    expect(onboardingAgents).toEqual(["fo", "dot", "grok", "instinct", "boardy"]);
  });

  it("fo account signed in counts even when fo status is not ready", () => {
    const given = input({ fo: waiting }, { fo: foAccount });
    expect(agentConnected("fo", given)).toBe(true);
    expect(connectedRoute("fo", given)).toBe("Fo account");
    expect(openTarget(given)).toBe("fo-1");
  });

  it("fo account not signed in does not count", () => {
    const given = input({ fo: waiting }, { fo: { ...foAccount, signedIn: false } });
    expect(agentConnected("fo", given)).toBe(false);
    expect(connectedRoute("fo", given)).toBeNull();
  });

  it("fo over imessage counts when its chat is linked", () => {
    const given = input(
      { fo: ready },
      { fo: { ...foAccount, route: "imessage", signedIn: false } },
    );
    expect(agentConnected("fo", given)).toBe(true);
    expect(connectedRoute("fo", given)).toBe("iMessage");
    expect(openTarget(given)).toBe("fo");
  });

  it("any ready dot counts", () => {
    const given = input({ dot: waiting, "dot-2": ready });
    expect(agentConnected("dot", given)).toBe(true);
    expect(connectedRoute("dot", given)).toBe("ChatGPT");
    expect(openTarget(given)).toBe("dot-2");
  });

  it("a grok bot counts", () => {
    const given = input({ grok: waiting, "grok-abc": ready });
    expect(agentConnected("grok", given)).toBe(true);
    expect(connectedRoute("grok", given)).toBe("Grok sign-in");
    expect(openTarget(given)).toBe("grok-abc");
  });

  it("instinct counts through slack alone", () => {
    const given = input({ instinct: waiting }, { slackReady: true });
    expect(agentConnected("instinct", given)).toBe(true);
    expect(connectedRoute("instinct", given)).toBe("Slack");
    expect(openTarget(given)).toBe("instinctSlack");
  });

  it("instinct over imessage opens its chat", () => {
    const given = input({ instinct: ready }, { slackReady: true });
    expect(connectedRoute("instinct", given)).toBe("iMessage");
    expect(openTarget(given)).toBe("instinct");
  });

  it("boardy counts over imessage", () => {
    expect(connectedRoute("boardy", input({ boardy: ready }))).toBe("iMessage");
  });

  it("opens the first connected agent in list order", () => {
    expect(openTarget(input({ boardy: ready, "dot-1": ready }))).toBe("dot-1");
  });

  it("nothing connected", () => {
    const given = input({ fo: waiting, dot: waiting, grok: waiting });
    for (const id of onboardingAgents) expect(agentConnected(id, given)).toBe(false);
    expect(openTarget(given)).toBeNull();
  });
});
