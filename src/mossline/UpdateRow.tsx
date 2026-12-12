import { getVersion } from "@tauri-apps/api/app";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { IconArrowDownCircle } from "central-icons/IconArrowDownCircle";
import { IconSparkle } from "central-icons/IconSparkle";
import { useEffect, useState } from "react";

// How often a long-running Clovy looks for a newer release.
const CHECK_EVERY_MS = 6 * 60 * 60 * 1000;
// The last version this Mac ran, to say "Updated to X" once after an update.
const SEEN_VERSION = "clovy:seen-version";
const RELEASES = "https://github.com/Open-Computer-AI/clovy/releases/tag/v";

type State =
  | { kind: "idle" }
  | { kind: "updated"; version: string }
  | { kind: "ready"; version: string }
  | { kind: "restarting"; version: string }
  | { kind: "failed"; version: string };

/**
 * A sidebar row for app updates. The native side downloads a newer signed
 * release in the background and only then reports its version, so the row
 * offers a restart that is instant. Quitting installs it too. Dev builds and
 * .deb installs never report one.
 */
export function UpdateRow() {
  const [state, setState] = useState<State>({ kind: "idle" });

  useEffect(() => {
    if (!isTauri()) return;
    let active = true;
    void getVersion()
      .then((version) => {
        const seen = localStorage.getItem(SEEN_VERSION);
        localStorage.setItem(SEEN_VERSION, version);
        if (active && seen && seen !== version) {
          setState((current) => (current.kind === "idle" ? { kind: "updated", version } : current));
        }
      })
      .catch(() => {});
    const prepare = () =>
      invoke<string | null>("prepare_update")
        .then((version) => {
          if (active && version) setState({ kind: "ready", version });
        })
        .catch(() => {});
    void prepare();
    const timer = window.setInterval(prepare, CHECK_EVERY_MS);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, []);

  if (state.kind === "idle") return null;

  if (state.kind === "updated") {
    return (
      <a
        className="mossline-nav mossline-update"
        href={`${RELEASES}${state.version}`}
        target="_blank"
        rel="noreferrer"
        onClick={() => setState({ kind: "idle" })}
      >
        <IconSparkle size={16} />
        Updated to {state.version}. What's new
      </a>
    );
  }

  async function restart(version: string) {
    setState({ kind: "restarting", version });
    try {
      // On success Clovy restarts into the new version and this never returns.
      await invoke("restart_to_update");
    } catch {
      setState({ kind: "failed", version });
    }
  }

  return (
    <button
      className="mossline-nav mossline-update"
      type="button"
      disabled={state.kind === "restarting"}
      onClick={() => void restart(state.version)}
    >
      <IconArrowDownCircle size={16} />
      {state.kind === "failed"
        ? "Update failed. Try again"
        : state.kind === "restarting"
          ? "Restarting"
          : `Restart to update to ${state.version}`}
    </button>
  );
}
