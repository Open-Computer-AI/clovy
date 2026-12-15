import { type ReactNode, useState } from "react";
import { StepActions, StepCard } from "../../components/onboarding/StepChrome";
import { type AgentId, localValue, saveValue } from "../model";
import { AgentsStep } from "./AgentsStep";
import { WelcomeBlossom } from "./WelcomeBlossom";
import {
  agentConnected,
  type ConnectInput,
  type OnboardingAgent,
  onboardingAgents,
  openTarget,
} from "./connected";

type Step = "welcome" | "agents" | "ready";
type Target = AgentId | "instinctSlack" | "foHistory" | null;
const FACE_STAGGER_MS = 120;

function reducedMotion() {
  try {
    return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  } catch {
    return false;
  }
}

/** The agents' faces, arriving one after another unless motion is reduced. */
function Faces({
  ids,
  face,
  muted,
}: {
  ids: readonly OnboardingAgent[];
  face: (id: AgentId) => ReactNode;
  muted?: boolean;
}) {
  const still = reducedMotion();
  return (
    <div className="mossline-onboarding-faces" data-muted={muted || undefined}>
      {ids.map((id, index) => (
        <span
          key={id}
          className="mossline-onboarding-face mossline-onboarding-face-large"
          data-animate={still ? undefined : true}
          style={still ? undefined : { animationDelay: `${index * FACE_STAGGER_MS}ms` }}
        >
          {face(id)}
        </span>
      ))}
    </div>
  );
}

function Progress({ step }: { step: "agents" | "ready" }) {
  const current = step === "agents" ? 0 : 1;
  return (
    <div className="onboarding-progress" aria-hidden="true">
      {[0, 1].map((index) => (
        <span
          key={index}
          className="onboarding-progress-seg"
          data-state={index === current ? "current" : index < current ? "done" : "upcoming"}
        />
      ))}
    </div>
  );
}

/**
 * First-run onboarding: meet the agents, connect the ones you use, land on a
 * ready inbox. Connections made here are real, so leaving midway only means
 * coming back to "Your agents".
 */
export function Onboarding({
  input,
  face,
  recheck,
  onFinish,
}: {
  input: ConnectInput;
  face: (id: AgentId) => ReactNode;
  recheck: () => void;
  onFinish: (target: Target) => void;
}) {
  const [step, setStep] = useState<Step>(() =>
    localValue<string | null>("onboardingStep", null) === "agents" ? "agents" : "welcome",
  );
  const [slackDeferred, setSlackDeferred] = useState(false);
  const connected = onboardingAgents.filter((id) => agentConnected(id, input));

  return (
    <div className="mossline-onboarding">
      <span className="mossline-sr">
        {step === "welcome" ? "Welcome" : step === "agents" ? "Step 1 of 2" : "Step 2 of 2"}
      </span>
      {step !== "welcome" && <Progress step={step} />}
      {step === "welcome" && (
        <StepCard
          title="Welcome to Clovy"
          subtitle="All your agents in one inbox. Connect the ones you use."
          className="mossline-onboarding-welcome"
          hero={<WelcomeBlossom />}
        >
          <StepActions
            continueLabel="Get started"
            onContinue={() => {
              saveValue("onboardingStep", "agents");
              setStep("agents");
            }}
          />
        </StepCard>
      )}
      {step === "agents" && (
        <AgentsStep
          input={input}
          face={face}
          recheck={recheck}
          slackDeferred={slackDeferred}
          onDeferSlack={() => setSlackDeferred(true)}
          onBack={() => {
            try {
              localStorage.removeItem("mossline:onboardingStep");
            } catch {
              // Storage unavailable.
            }
            setStep("welcome");
          }}
          onContinue={() => setStep("ready")}
        />
      )}
      {step === "ready" && (
        <StepCard
          title={connected.length ? "Your inbox is ready" : "You can connect agents anytime"}
          subtitle={
            connected.length
              ? `${connected.length} of ${onboardingAgents.length} agents connected. Add the rest from Settings.`
              : "Open Settings when you are ready."
          }
          className="mossline-onboarding-ready"
        >
          <Faces
            ids={connected.length ? connected : onboardingAgents}
            face={face}
            muted={!connected.length}
          />
          {slackDeferred && (
            <button
              type="button"
              className="primary-action mossline-onboarding-slack-later"
              onClick={() => onFinish("instinctSlack")}
            >
              Set up Slack
            </button>
          )}
          <StepActions
            continueLabel="Open inbox"
            onContinue={() => onFinish(openTarget(input))}
            onSkip={() => setStep("agents")}
            skipLabel="Back"
          />
        </StepCard>
      )}
    </div>
  );
}
