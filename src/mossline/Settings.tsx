import { type ReactNode, useState } from "react";
import { StepActions, StepCard } from "../components/onboarding/StepChrome";
import { SegmentedControl } from "../components/ui/SegmentedControl";
import {
  type AgentId,
  agentInfo,
  agents,
  type Appearance,
  type Connections,
  conversationPhase,
  dotIds,
  type FoState,
  type GrokAccountInfo,
  type InboxSync,
  type Mode,
  type Provider,
  providers,
  syncLabels,
  usingFoAccount,
} from "./model";
import { DotAccounts } from "./DotAccounts";
import { FoAccount } from "./FoAccount";
import { checkGrok, GrokSignIn } from "./GrokSignIn";
import { GroupSettings } from "./GroupSettings";
import type { AgentGroup } from "./groups";
import { MessagesLink } from "./MessagesLink";

type Props = {
  appearance: Appearance;
  setAppearance: (value: Appearance) => void;
  showOrb: boolean;
  setShowOrb: (value: boolean) => void;
  mode: Mode;
  setMode: (mode: Mode) => Promise<void>;
  connections: Connections;
  sync: InboxSync;
  beeper: string;
  linked: AgentId[];
  confirm: (ids: AgentId[]) => void;
  open: (id: AgentId) => void;
  recheck: () => void;
  serviceNotice: string;
  checking: boolean;
  provider: Provider | null;
  selectProvider: (value: Provider | null) => void;
  fo?: FoState;
  grokAccounts?: GrokAccountInfo[];
  /** An agent's avatar as the sidebar draws it. */
  avatar?: (id: AgentId) => ReactNode;
  /** Settings' "Show onboarding again"; live connections only. */
  replayOnboarding?: () => void;
  groups: AgentGroup[];
  setGroups: (next: AgentGroup[]) => void;
  /** Opens "Report a bug". */
  reportBug?: () => void;
};

const preferences = [
  { value: "system", label: "System" },
  { value: "light", label: "Light" },
  { value: "dark", label: "Dark" },
] as const;
const tabs = [
  { value: "connections", label: "Connections" },
  { value: "appearance", label: "Appearance" },
] as const;
type SettingsTab = (typeof tabs)[number]["value"];

function Setup({
  id,
  mode,
  linked,
  confirm,
  open,
  back,
}: {
  id: Provider;
  mode: Mode;
  linked: AgentId[];
  confirm: (ids: AgentId[]) => void;
  open: (id: AgentId) => void;
  back: () => void;
}) {
  const provider = providers[id];
  const [step, setStep] = useState(0);
  const [targets, setTargets] = useState<AgentId[]>([...provider.agents]);
  const title =
    step === 2 ? "Ready to chat" : step === 1 ? "Choose your chats" : `Connect ${provider.label}`;
  return (
    <div className="mossline-setup">
      <span className="mossline-sr">Step {step + 1} of 3</span>
      <div className="onboarding-progress" aria-hidden="true">
        {[0, 1, 2].map((index) => (
          <span
            aria-hidden
            key={index}
            className="onboarding-progress-seg"
            data-state={index === step ? "current" : index < step ? "done" : "upcoming"}
          />
        ))}
      </div>
      <StepCard
        title={title}
        subtitle={
          step === 0
            ? provider.hint
            : step === 1
              ? "Connect the conversations you want to start with."
              : "You can add the other agents from Settings."
        }
      >
        {step === 1 && (
          <fieldset className="mossline-targets">
            <legend className="mossline-sr">Sample conversations</legend>
            {provider.agents.map((agent) => (
              <label key={agent}>
                <input
                  type="checkbox"
                  checked={targets.includes(agent)}
                  onChange={() =>
                    setTargets((current) =>
                      current.includes(agent)
                        ? current.filter((item) => item !== agent)
                        : [...current, agent],
                    )
                  }
                />
                {agents[agent].name}
                {linked.includes(agent) ? " · Ready" : ""}
              </label>
            ))}
          </fieldset>
        )}
        <StepActions
          continueLabel={
            step === 0
              ? id === "imessage"
                ? "Check Messages access"
                : "Check sign-in"
              : step === 1
                ? "Confirm selection"
                : "Open chat"
          }
          continueDisabled={step === 1 && targets.length === 0}
          onContinue={() => {
            if (step === 2) {
              if (targets[0]) open(targets[0]);
              return;
            }
            if (step === 1) confirm(targets);
            setStep(step + 1);
          }}
          onSkip={step === 0 ? back : () => setStep(step - 1)}
          skipLabel={step === 0 ? "Back to connections" : "Back"}
        />
      </StepCard>
      {mode === "sample" && <p className="mossline-setup-caption">Sample setup</p>}
    </div>
  );
}

function LiveSetup({
  id,
  beeper,
  connections,
  sync,
  serviceNotice,
  open,
  recheck,
  back,
  fo,
  grokAccounts,
  avatar,
}: {
  fo?: FoState;
  grokAccounts?: GrokAccountInfo[];
  avatar?: (id: AgentId) => ReactNode;
  id: Provider;
  beeper: string;
  connections: Connections;
  sync: InboxSync;
  serviceNotice: string;
  open: (id: AgentId) => void;
  recheck: () => void;
  back: () => void;
}) {
  const targets: readonly AgentId[] =
    id === "dot"
      ? dotIds(connections)
      : id === "imessage" && usingFoAccount(fo)
        ? providers.imessage.agents.filter((agent) => agent !== "fo")
        : providers[id].agents;
  // Fo's card lists its two routes instead of chats.
  const listed = id === "dot" || id === "fo" ? [] : targets;
  return (
    <div className="mossline-setup">
      <StepCard
        title={providers[id].label}
        subtitle={
          id === "grok"
            ? "Connect as many Grok accounts as you want — every bot appears in Clovy."
            : id === "imessage"
              ? "Link the chats you already use in Apple Messages on this Mac."
              : id === "fo"
                ? "Connect one or many Fo accounts, or use iMessage."
                : "One Dot for each ChatGPT account you sign in with — add as many as you want."
        }
      >
        {id === "fo" && <FoAccount fo={fo} recheck={recheck} />}
        {id === "grok" && (
          <GrokSignIn
            connections={connections}
            grokAccounts={grokAccounts}
            recheck={recheck}
            face={avatar?.("grok")}
          />
        )}
        {id === "dot" && (
          <DotAccounts ids={targets} connections={connections} open={open} recheck={recheck} />
        )}
        <div className="mossline-targets" hidden={listed.length === 0}>
          {listed.map((agent) => {
            const connection = connections[agent];
            const history = sync[agent];
            const phase = conversationPhase(connection, history, serviceNotice);
            const detail =
              phase === "ready"
                ? "Recent messages are up to date."
                : phase === "paused"
                  ? serviceNotice || history?.error
                  : phase === "syncing"
                    ? syncLabels.syncing
                    : connection?.detail || connection?.label || syncLabels.checking;
            return (
              <div className="mossline-connection-entry" key={agent}>
                <div className="mossline-connection-title">
                  <strong>{agentInfo(agent, [], connection?.dotProfile).name}</strong>
                  {connections[agent]?.ready && (
                    <button className="primary-action" type="button" onClick={() => open(agent)}>
                      Open chat
                    </button>
                  )}
                </div>
                {!connection?.needsAccess && <p>{detail}</p>}
                {id === "imessage" && (
                  <MessagesLink
                    agent={agent as "fo" | "instinct" | "boardy"}
                    connection={connection}
                    recheck={recheck}
                  />
                )}
              </div>
            );
          })}
        </div>
        {id === "dot" && connections.dot?.label === "Connect Beeper" && beeper !== "connected" && (
          <p>Open the Clovy desktop app to start the local Dot connection.</p>
        )}
        <StepActions
          continueLabel="Check again"
          onContinue={id === "grok" ? () => void checkGrok(recheck) : recheck}
          onSkip={back}
          skipLabel="Back to connections"
        />
      </StepCard>
    </div>
  );
}

export function Settings(props: Props) {
  const [tab, setTab] = useState<SettingsTab>("connections");
  const back = () => props.selectProvider(null);
  if (props.provider) {
    return props.mode === "sample" ? (
      <Setup
        key={props.provider}
        id={props.provider}
        mode={props.mode}
        linked={props.linked}
        confirm={props.confirm}
        open={props.open}
        back={back}
      />
    ) : (
      <LiveSetup
        key={props.provider}
        id={props.provider}
        beeper={props.beeper}
        connections={props.connections}
        sync={props.sync}
        serviceNotice={props.serviceNotice}
        open={props.open}
        recheck={props.recheck}
        back={back}
        fo={props.fo}
        grokAccounts={props.grokAccounts}
        avatar={props.avatar}
      />
    );
  }
  return (
    <div className="mossline-settings">
      <h1>Settings</h1>
      <SegmentedControl
        value={tab}
        onValueChange={setTab}
        options={tabs}
        aria-label="Settings section"
      />
      {tab === "connections" ? (
        <section className="settings-group" aria-label="Connections">
          <h2 className="settings-group-heading">Your agents</h2>
          <div className="settings-card settings-rows">
            {Object.entries(providers).map(([key, provider]) => {
              const id = key as Provider;
              const live = props.mode === "live";
              const foAccount = live && usingFoAccount(props.fo);
              const targets: readonly AgentId[] =
                id === "dot" && live
                  ? dotIds(props.connections)
                  : id === "imessage" && foAccount
                    ? provider.agents.filter((agent) => agent !== "fo")
                    : provider.agents;
              const ready = targets.filter((agent) =>
                props.mode === "sample"
                  ? props.linked.includes(agent)
                  : (id === "fo" && foAccount) || props.connections[agent]?.ready,
              );
              // A Fo account has no single conversation to summarize.
              const phases = (id === "fo" && foAccount ? [] : ready).map((agent) =>
                conversationPhase(props.connections[agent], props.sync[agent], props.serviceNotice),
              );
              const connectionSummary =
                props.mode === "sample"
                  ? ready.length > 0 && `${ready.length} ready`
                  : phases.includes("paused")
                    ? syncLabels.paused
                    : phases.includes("syncing")
                      ? syncLabels.syncing
                      : phases.includes("ready") && syncLabels.ready;
              return (
                <div className="settings-row" key={id}>
                  <div className="settings-row-info">
                    <h3 className="settings-row-title">{provider.label}</h3>
                    <p className="settings-row-description">
                      {id === "fo" && live
                        ? foAccount
                          ? (props.fo?.accounts?.length ?? 0) > 1
                            ? `${props.fo?.accounts?.length} Fo accounts`
                            : `Fo account${props.fo?.account ? ` · ${props.fo.account}` : ""}`
                          : "Through iMessage"
                        : id === "grok" && live && (props.grokAccounts?.length ?? 0) > 1
                          ? `${props.grokAccounts?.length} Grok accounts`
                          : targets
                              .map(
                                (agent) =>
                                  agentInfo(
                                    agent,
                                    [],
                                    props.mode === "live"
                                      ? props.connections[agent]?.dotProfile
                                      : undefined,
                                  ).name,
                              )
                              .join(" and ")}
                      {connectionSummary ? ` · ${connectionSummary}` : ""}
                    </p>
                  </div>
                  <div className="settings-row-control">
                    <button
                      className="primary-action"
                      type="button"
                      onClick={() => props.selectProvider(id)}
                      aria-label={(ready.length ? "Manage " : "Connect ") + provider.label}
                    >
                      {ready.length ? "Manage" : "Connect"}
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
          <h2 className="settings-group-heading">Inbox data</h2>
          <div className="settings-card settings-rows">
            <div className="settings-row">
              <div className="settings-row-info">
                <h3 className="settings-row-title">
                  {props.mode === "sample" ? "Sample conversations" : "Local connections"}
                </h3>
                <p className="settings-row-description">
                  {props.mode === "sample"
                    ? "Try the inbox with a sample reply."
                    : "Messages go to the selected conversation."}
                </p>
              </div>
              <div className="settings-row-control">
                <button
                  type="button"
                  className="primary-action"
                  disabled={props.checking}
                  onClick={() => void props.setMode(props.mode === "sample" ? "live" : "sample")}
                >
                  {props.checking
                    ? "Checking…"
                    : props.mode === "sample"
                      ? "Use local connections"
                      : "Use sample data"}
                </button>
              </div>
            </div>
          </div>
          {props.serviceNotice && (
            <p className="settings-row-error" role="status">
              {props.serviceNotice}
            </p>
          )}
          {props.replayOnboarding && (
            <div className="settings-card settings-rows">
              <div className="settings-row">
                <div className="settings-row-info">
                  <h3 className="settings-row-title">Onboarding</h3>
                  <p className="settings-row-description">
                    Walk through connecting your agents again.
                  </p>
                </div>
                <div className="settings-row-control">
                  <button type="button" className="primary-action" onClick={props.replayOnboarding}>
                    Show onboarding again
                  </button>
                </div>
              </div>
            </div>
          )}
        </section>
      ) : (
        <section className="settings-group" aria-label="Appearance">
          <h2 className="settings-group-heading">Look and feel</h2>
          <div className="settings-card settings-rows">
            <div className="settings-row">
              <div className="settings-row-info">
                <h3 className="settings-row-title">Theme</h3>
                <p className="settings-row-description">Follow your Mac or pick a theme.</p>
              </div>
              <div className="settings-row-control">
                <SegmentedControl
                  value={props.appearance}
                  onValueChange={props.setAppearance}
                  options={preferences}
                  aria-label="Theme"
                />
              </div>
            </div>
            <div className="settings-row">
              <div className="settings-row-info">
                <h3 className="settings-row-title">Reply animation</h3>
                <p className="settings-row-description">
                  Animate avatars and typing indicators while waiting for an agent.
                </p>
              </div>
              <div className="settings-row-control">
                <button
                  className="switch"
                  type="button"
                  role="switch"
                  aria-label="Reply animation"
                  aria-checked={props.showOrb}
                  data-state={props.showOrb ? "checked" : "unchecked"}
                  onClick={() => props.setShowOrb(!props.showOrb)}
                >
                  <span className="switch-thumb" />
                </button>
              </div>
            </div>
          </div>
          <GroupSettings groups={props.groups} setGroups={props.setGroups} />
          {props.reportBug && (
            <>
              <h2 className="settings-group-heading">Help</h2>
              <div className="settings-card settings-rows">
                <div className="settings-row">
                  <div className="settings-row-info">
                    <h3 className="settings-row-title">Report a bug</h3>
                    <p className="settings-row-description">
                      Opens a pre-filled GitHub issue for the Clovy team.
                    </p>
                  </div>
                  <div className="settings-row-control">
                    <button type="button" className="primary-action" onClick={props.reportBug}>
                      Report a bug
                    </button>
                  </div>
                </div>
              </div>
            </>
          )}
        </section>
      )}
    </div>
  );
}
