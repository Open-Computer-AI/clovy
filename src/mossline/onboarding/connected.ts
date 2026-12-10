import {
  type AgentId,
  type Connections,
  type FoState,
  type GrokAccountInfo,
  isDot,
  isGrok,
  usingFoAccount,
} from "../model";

/** The agents onboarding offers, in the order it lists them. */
export type OnboardingAgent = "fo" | "dot" | "grok" | "instinct" | "boardy";
export const onboardingAgents: readonly OnboardingAgent[] = [
  "fo",
  "dot",
  "grok",
  "instinct",
  "boardy",
];

export type ConnectInput = {
  connections: Connections;
  fo?: FoState;
  grokAccounts?: GrokAccountInfo[];
  slackReady: boolean;
};

/** The first ready chat among an agent's ids (Dot accounts, Grok bots). */
function firstReady(input: ConnectInput, owns: (id: AgentId) => boolean): AgentId | undefined {
  return (Object.keys(input.connections) as AgentId[]).find(
    (id) => owns(id) && input.connections[id]?.ready,
  );
}

/**
 * The route an agent is connected through, or null when none of its routes
 * works yet. One definition for every place onboarding asks "is it connected":
 * the rows, the count, the ready screen and the gate.
 */
export function connectedRoute(id: OnboardingAgent, input: ConnectInput): string | null {
  const ready = (agent: AgentId) => Boolean(input.connections[agent]?.ready);
  switch (id) {
    case "fo":
      // The server does not fold Fo's routes into one flag: on the account
      // route the "fo" status is still the iMessage check.
      if (usingFoAccount(input.fo)) return "Fo account";
      return ready("fo") ? "iMessage" : null;
    case "dot":
      return firstReady(input, isDot) ? "ChatGPT" : null;
    case "grok":
      return firstReady(input, isGrok) ? "Grok sign-in" : null;
    case "instinct":
      if (ready("instinct")) return "iMessage";
      return input.slackReady ? "Slack" : null;
    case "boardy":
      return ready("boardy") ? "iMessage" : null;
  }
}

export function agentConnected(id: OnboardingAgent, input: ConnectInput): boolean {
  return connectedRoute(id, input) !== null;
}

/** Where "Open inbox" lands: the first connected agent's chat, in list order. */
export function openTarget(input: ConnectInput): AgentId | "instinctSlack" | "foHistory" | null {
  for (const id of onboardingAgents) {
    const route = connectedRoute(id, input);
    if (!route) continue;
    if (id === "fo" && route === "Fo account") return input.fo?.chats[0]?.id ?? "foHistory";
    if (id === "dot") return firstReady(input, isDot) ?? "dot";
    if (id === "grok") return firstReady(input, isGrok) ?? "grok";
    if (id === "instinct" && route === "Slack") return "instinctSlack";
    return id;
  }
  return null;
}
