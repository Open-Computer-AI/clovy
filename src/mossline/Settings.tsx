import { invoke, isTauri } from "@tauri-apps/api/core";
import { useState } from "react";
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
  type InboxSync,
  type Mode,
  type Provider,
  providers,
  syncLabels,
} from "./model";
import { inboxRequest } from "./useInbox";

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
}: {
  id: Provider;
  beeper: string;
  connections: Connections;
  sync: InboxSync;
  serviceNotice: string;
  open: (id: AgentId) => void;
  recheck: () => void;
  back: () => void;
}) {
  const [contacts, setContacts] = useState<Partial<Record<AgentId, string>>>({});
  const [notice, setNotice] = useState("");
  const [checking, setChecking] = useState<AgentId | null>(null);
  const [confirming, setConfirming] = useState<AgentId | null>(null);
  const targets: readonly AgentId[] = id === "dot" ? dotIds(connections) : providers[id].agents;
  const hasDot = id === "dot" && targets.some((agent) => connections[agent]?.ready);
  // ChatGPT's own sign-in window: signing in to an account that is already
  // here renews it in place; any other account is added.
  const signIn = async () => {
    setChecking("dot");
    setNotice("");
    try {
      await invoke("open_dot_login");
    } catch (error) {
      setNotice(typeof error === "string" ? error : "Could not open ChatGPT sign-in.");
    } finally {
      setChecking(null);
    }
  };
  const remove = async (agent: AgentId) => {
    setChecking(agent);
    setNotice("");
    try {
      await inboxRequest(`/api/dot/accounts/${agent}/remove`, {});
      setConfirming(null);
      recheck();
    } catch (error) {
      setNotice(error instanceof Error ? error.message : "Could not remove that account.");
    } finally {
      setChecking(null);
    }
  };
  return (
    <div className="mossline-setup">
      <StepCard
        title={providers[id].label}
        subtitle={
          id === "grok"
            ? "Use the local Nuncio sign-in on this Mac."
            : id === "imessage"
              ? "Link the chats you already use in Apple Messages on this Mac."
              : "Link your existing Dot through the Matrix server on this Mac."
        }
      >
        <div className="mossline-targets">
          {targets.map((agent) => {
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
                <p>{detail}</p>
                {id === "dot" &&
                  (connection?.canRemove || (connection?.label === "Sign in" && isTauri())) && (
                    <div className="mossline-account-actions">
                      {confirming === agent ? (
                        <>
                          <span>
                            Remove {agentInfo(agent, [], connection?.dotProfile).name}? Clovy signs
                            out of that ChatGPT account. Your Dot and its chats stay in ChatGPT.
                          </span>
                          <button
                            className="primary-action primary-destructive"
                            type="button"
                            disabled={checking !== null}
                            onClick={() => remove(agent)}
                          >
                            {checking === agent ? "Removing…" : "Remove"}
                          </button>
                          <button
                            className="primary-action"
                            type="button"
                            disabled={checking !== null}
                            onClick={() => setConfirming(null)}
                          >
                            Cancel
                          </button>
                        </>
                      ) : (
                        <>
                          {connection?.label === "Sign in" && isTauri() && (
                            <button
                              className="primary-action"
                              type="button"
                              disabled={checking !== null}
                              onClick={signIn}
                            >
                              {connection.canRemove ? "Sign in again" : "Sign in"}
                            </button>
                          )}
                          {connection?.canRemove && (
                            <button
                              className="primary-action primary-destructive-ghost"
                              type="button"
                              disabled={checking !== null}
                              onClick={() => setConfirming(agent)}
                            >
                              Remove
                            </button>
                          )}
                        </>
                      )}
                    </div>
                  )}
                {id === "imessage" && connections[agent]?.canLink && (
                  <form
                    className="mossline-contact"
                    onSubmit={async (event) => {
                      event.preventDefault();
                      setChecking(agent);
                      setNotice("");
                      try {
                        await inboxRequest(`/api/target/${agent}`, { contact: contacts[agent] });
                        setContacts((previous) => ({ ...previous, [agent]: "" }));
                        recheck();
                      } catch (error) {
                        setNotice(
                          error instanceof Error ? error.message : "Could not find the chat.",
                        );
                      } finally {
                        setChecking(null);
                      }
                    }}
                  >
                    <label className="mossline-sr" htmlFor={`contact-${agent}`}>
                      {agentInfo(agent, []).name}’s iMessage contact
                    </label>
                    <input
                      id={`contact-${agent}`}
                      className="dialog-input"
                      value={contacts[agent] || ""}
                      onChange={(event) =>
                        setContacts({ ...contacts, [agent]: event.currentTarget.value })
                      }
                      placeholder="Phone number or email"
                      required
                    />
                    <button className="primary-action" type="submit" disabled={checking !== null}>
                      {checking === agent ? "Linking…" : "Link chat"}
                    </button>
                  </form>
                )}
              </div>
            );
          })}
        </div>
        {id === "dot" && (hasDot || connections.dot?.label === "Sign in") && isTauri() && (
          <>
            <p className="mossline-connection-note">
              Choose the ChatGPT account that owns the Dot you want to link. The local Dots bridge
              stores its renewable session, which grants account access beyond Dot.
            </p>
            <button
              className="primary-action"
              type="button"
              disabled={checking === "dot"}
              onClick={signIn}
            >
              {hasDot || targets.some((agent) => connections[agent]?.canRemove)
                ? "Add ChatGPT account"
                : "Sign in to ChatGPT"}
            </button>
          </>
        )}
        {id === "dot" && connections.dot?.label === "Connect Beeper" && beeper !== "connected" && (
          <p>Open the Clovy desktop app to start the local Dot connection.</p>
        )}
        {notice && <p role="status">{notice}</p>}
        <StepActions
          continueLabel="Check again"
          onContinue={recheck}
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
              const targets: readonly AgentId[] =
                id === "dot" && props.mode === "live" ? dotIds(props.connections) : provider.agents;
              const ready = targets.filter((agent) =>
                props.mode === "sample"
                  ? props.linked.includes(agent)
                  : props.connections[agent]?.ready,
              );
              const phases = ready.map((agent) =>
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
                      {targets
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
                <p className="settings-row-description">Show an orb while waiting for an agent.</p>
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
        </section>
      )}
    </div>
  );
}
