import { useEffect, useState } from "react";
import { type Connections, saveValue } from "../model";

/** Raise to show onboarding again to everyone who finished an older one. */
export const ONBOARDING_VERSION = 1;

export type GateInput = {
  mode: "live" | "sample";
  /** `?onboarding=1`, for development. */
  forced: boolean;
  /** The version last finished on this Mac, 0 for never. */
  stored: number;
  /** The first `/api/status` check: still running, answered, or failed. */
  statusState: "pending" | "ready" | "failed";
  anyConnected: boolean;
  /** Onboarding was left on Your agents before it was finished. */
  inProgress: boolean;
  /** Some status is still being worked out, so "nothing connected" may be wrong. */
  settling: boolean;
};

/** The labels Agent Hub reports while it is still finding out (see inbox_server.py). */
const settlingLabels = new Set(["Checking", "Starting", "Waiting for Dot"]);

/** How long a just-started Agent Hub gets to settle before onboarding decides anyway. */
export const SETTLE_LIMIT_MS = 15_000;

export function statusSettling(connections: Connections, slackKnown: boolean): boolean {
  if (!slackKnown) return true;
  return Object.values(connections).some((c) => c && settlingLabels.has(c.label));
}

export function onboardingForced(search: string): boolean {
  return new URLSearchParams(search).get("onboarding") === "1";
}

export function onboardingGate(input: GateInput): "show" | "wait" | "skip" | "mark-done" {
  if (input.forced) return "show";
  if (input.mode === "sample" || input.stored >= ONBOARDING_VERSION) return "skip";
  if (input.statusState === "pending") return "wait";
  // Agent Hub did not answer: open the inbox and its error, and try again on
  // the next launch rather than saving anything.
  if (input.statusState === "failed") return "skip";
  // Quit halfway: pick up where they left off, even if they connected something.
  if (input.inProgress) return "show";
  // Someone who already has an agent working is not new here.
  if (input.anyConnected) return "mark-done";
  // A just-started Agent Hub still checking Grok or Dot, or Slack not answered
  // yet: an existing person may look new for a moment.
  return input.settling ? "wait" : "show";
}

/** Drop a half-finished step, so the next showing starts from the welcome. */
function forgetStep() {
  try {
    localStorage.removeItem("mossline:onboardingStep");
  } catch {
    // Storage unavailable: nothing was saved to clear.
  }
}

/**
 * The gate, held steady for the session: once onboarding shows it stays until
 * it is finished, even if an agent connects meanwhile, and once it is skipped
 * it does not appear later because a check came back.
 */
export function useOnboardingGate(input: GateInput) {
  const [patient, setPatient] = useState(true);
  const answered = input.statusState === "ready";
  useEffect(() => {
    if (!answered) return;
    const timer = setTimeout(() => setPatient(false), SETTLE_LIMIT_MS);
    return () => clearTimeout(timer);
  }, [answered]);
  const decision = onboardingGate({ ...input, settling: input.settling && patient });
  const [settled, setSettled] = useState<"show" | "skip" | null>(null);
  const [done, setDone] = useState(false);
  const outcome = settled ?? (decision === "mark-done" ? "skip" : decision);

  useEffect(() => {
    if (settled || decision === "wait") return;
    if (decision === "mark-done") {
      saveValue("onboarding", ONBOARDING_VERSION);
      forgetStep();
    }
    setSettled(decision === "show" ? "show" : "skip");
  }, [decision, settled]);

  return {
    phase: done ? ("skip" as const) : outcome,
    finish() {
      saveValue("onboarding", ONBOARDING_VERSION);
      forgetStep();
      setDone(true);
    },
    /** Settings' "Show onboarding again". */
    replay() {
      forgetStep();
      setDone(false);
      setSettled("show");
    },
  };
}
