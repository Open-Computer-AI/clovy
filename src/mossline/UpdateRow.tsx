import { getVersion } from "@tauri-apps/api/app";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { IconArrowDownCircle } from "central-icons/IconArrowDownCircle";
import { IconSparkle } from "central-icons/IconSparkle";
import { useEffect, useState } from "react";
import { createPortal } from "react-dom";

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
  // Set while Clovy quits and installs a downloaded update, which takes a while.
  const [installing, setInstalling] = useState<string | null>(null);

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
    const unlisten = listen<string>("update-installing", (event) => {
      if (active) setInstalling(event.payload);
    }).catch(() => undefined);
    const timer = window.setInterval(prepare, CHECK_EVERY_MS);
    return () => {
      active = false;
      window.clearInterval(timer);
      void unlisten.then((stop) => stop?.());
    };
  }, []);

  if (installing) {
    // Portalled to the page: the sidebar's blur would clip a fixed layer to it.
    return createPortal(
      <div className="dialog-backdrop mossline-update-installing-backdrop">
        <div
          className="dialog-card mossline-update-installing"
          role="alertdialog"
          aria-modal="true"
          aria-label="Installing update"
        >
          <h2 className="dialog-title">Installing update</h2>
          <p>Clovy {installing} is being installed. Clovy closes when it's done.</p>
        </div>
      </div>,
      document.body,
    );
  }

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
        What's new in {state.version}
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
      data-ready={state.kind === "ready" ? "true" : undefined}
      // The sidebar is narrow: the version is in the label and tooltip only.
      aria-label={state.kind === "ready" ? `Restart to update to ${state.version}` : undefined}
      title={state.kind === "ready" ? `Restart to update to ${state.version}` : undefined}
      onClick={() => void restart(state.version)}
    >
      <IconArrowDownCircle size={16} />
      {state.kind === "failed"
        ? "Update failed. Try again"
        : state.kind === "restarting"
          ? "Restarting"
          : "Restart to update"}
    </button>
  );
}
