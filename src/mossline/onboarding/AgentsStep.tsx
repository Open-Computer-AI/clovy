import { type ReactNode, useEffect, useState } from "react";
import { StepActions, StepCard } from "../../components/onboarding/StepChrome";
import { DotAccounts } from "../DotAccounts";
import { localAccount } from "../dotSignIn";
import { FoAccount } from "../FoAccount";
import { GrokSignIn } from "../GrokSignIn";
import { MessagesLink } from "../MessagesLink";
import { type AgentId, agentInfo, dotIds } from "../model";
import { thisDevice } from "../../lib/platform";
import { inboxRequest } from "../useInbox";
import {
  agentConnected,
  type ConnectInput,
  connectedRoute,
  type OnboardingAgent,
  onboardingAgents,
} from "./connected";

type Props = {
  input: ConnectInput;
  face: (id: AgentId) => ReactNode;
  recheck: () => void;
  slackDeferred: boolean;
  onDeferSlack: () => void;
  onBack: () => void;
  onContinue: () => void;
};

/** "ChatGPT", "ChatGPT and a Grok login": what this computer already has. */
function foundLine(items: string[]) {
  if (items.length === 0) return "";
  return `Found on ${thisDevice()}: ${items.join(" and ")}.`;
}

export function AgentsStep(props: Props) {
  const { input, recheck } = props;
  const [opened, setOpened] = useState<OnboardingAgent | null>(null);
  const [instinctRoute, setInstinctRoute] = useState<"imessage" | "slack" | null>(null);
  const [chatgptHere, setChatgptHere] = useState(false);
  const [grokHere, setGrokHere] = useState(false);

  // Names and existence only: whether ChatGPT and a Grok login are on this
  // Mac. Neither call returns or reads a secret.
  useEffect(() => {
    let live = true;
    void localAccount()
      .then((found) => live && setChatgptHere(Boolean(found.email) && !found.linked))
      .catch(() => {});
    void inboxRequest<{ source?: string }>("/api/grok/signin/account")
      .then((found) => live && setGrokHere(found.source === "cli" || found.source === "app"))
      .catch(() => {});
    return () => {
      live = false;
    };
  }, []);

  const found = [
    ...(chatgptHere && !agentConnected("dot", input) ? ["ChatGPT"] : []),
    ...(grokHere && !agentConnected("grok", input) ? ["a Grok login"] : []),
  ];
  const anyConnected = onboardingAgents.some((id) => agentConnected(id, input));
  const dotCount = dotIds(input.connections).filter((id) => input.connections[id]?.ready).length;
  const foAccountCount = input.fo?.accounts?.length ?? (input.fo?.signedIn ? 1 : 0);
  const grokAccountCount = input.grokAccounts?.length ?? (agentConnected("grok", input) ? 1 : 0);

  function expanded(id: OnboardingAgent) {
    const { connections, fo, grokAccounts } = input;
    switch (id) {
      case "fo":
        return (
          <>
            <FoAccount fo={fo} recheck={recheck} />
            {fo?.route !== "account" && (
              <MessagesLink agent="fo" connection={connections.fo} recheck={recheck} />
            )}
          </>
        );
      case "dot":
        return (
          <DotAccounts ids={dotIds(connections)} connections={connections} recheck={recheck} />
        );
      case "grok":
        return (
          <GrokSignIn
            connections={connections}
            grokAccounts={grokAccounts}
            recheck={recheck}
            face={props.face("grok")}
          />
        );
      case "instinct":
        return (
          <>
            <div className="mossline-onboarding-routes">
              <button
                type="button"
                className="primary-action"
                aria-pressed={instinctRoute === "imessage"}
                onClick={() => setInstinctRoute("imessage")}
              >
                iMessage
              </button>
              <button
                type="button"
                className="primary-action"
                aria-pressed={instinctRoute === "slack"}
                onClick={() => setInstinctRoute("slack")}
              >
                Slack
              </button>
            </div>
            {instinctRoute === "imessage" && (
              <MessagesLink agent="instinct" connection={connections.instinct} recheck={recheck} />
            )}
            {instinctRoute === "slack" && (
              <div className="mossline-onboarding-slack">
                <p>Set up after you finish. It takes a few minutes.</p>
                <button type="button" className="primary-action" onClick={props.onDeferSlack}>
                  Set up Slack after
                </button>
              </div>
            )}
          </>
        );
      case "boardy":
        return <MessagesLink agent="boardy" connection={connections.boardy} recheck={recheck} />;
    }
  }

  return (
    <StepCard
      title="Your agents"
      subtitle="Tap the ones you use. You can add the rest from Settings."
      className="mossline-onboarding-agents"
      wide
    >
      {found.length > 0 && <p className="mossline-onboarding-found">{foundLine(found)}</p>}
      <ul className="mossline-onboarding-list">
        {onboardingAgents.map((id) => {
          const name = agentInfo(id, []).name;
          const route = connectedRoute(id, input);
          // Dot, Grok, and Fo all support unlimited accounts, so their rows stay
          // expandable to add as many accounts as you want right in onboarding.
          const addsMore = id === "dot" || id === "grok" || id === "fo";
          const isOpen = opened === id && (!route || addsMore);
          const connectedDetail =
            id === "dot" && dotCount > 1
              ? `${dotCount} ChatGPT accounts`
              : id === "grok" && grokAccountCount > 1
                ? `${grokAccountCount} Grok accounts`
                : id === "fo" && route === "Fo account" && foAccountCount > 1
                  ? `${foAccountCount} Fo accounts`
                  : route;
          const status = route
            ? `Connected · ${connectedDetail}`
            : id === "instinct" && props.slackDeferred
              ? "Slack after setup"
              : "Not connected";
          const bodyId = `mossline-onboarding-${id}-body`;
          const action = isOpen ? "Close" : route ? "Add account" : "Connect";
          const addAriaLabel =
            id === "dot"
              ? "Add a ChatGPT account"
              : id === "grok"
                ? "Add a Grok account"
                : "Add a Fo account";
          return (
            <li key={id} className="mossline-onboarding-agent" data-open={isOpen || undefined}>
              <div className="mossline-onboarding-agent-head">
                <span className="mossline-onboarding-face" aria-hidden="true">
                  {props.face(id)}
                </span>
                <span className="mossline-onboarding-agent-text">
                  <span className="mossline-onboarding-agent-name">{name}</span>{" "}
                  <span
                    className="mossline-onboarding-agent-status"
                    data-connected={Boolean(route)}
                  >
                    {status}
                  </span>
                </span>
                {(!route || addsMore) && (
                  <button
                    type="button"
                    className="primary-action mossline-onboarding-agent-action"
                    aria-expanded={isOpen}
                    aria-controls={bodyId}
                    aria-label={action === "Add account" ? addAriaLabel : `${action} ${name}`}
                    onClick={() => setOpened(isOpen ? null : id)}
                  >
                    {action}
                  </button>
                )}
              </div>
              {isOpen && (
                <div id={bodyId} className="mossline-onboarding-agent-body">
                  {expanded(id)}
                </div>
              )}
            </li>
          );
        })}
      </ul>
      <StepActions
        continueLabel={anyConnected || props.slackDeferred ? "Continue" : "Skip for now"}
        onContinue={props.onContinue}
        onSkip={props.onBack}
        skipLabel="Back"
      />
    </StepCard>
  );
}
