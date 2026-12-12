import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { IconArrowDownCircle } from "central-icons/IconArrowDownCircle";
import { useEffect, useState } from "react";

// How often a long-running Clovy looks for a newer release.
const CHECK_EVERY_MS = 6 * 60 * 60 * 1000;

type State =
  | { kind: "idle" }
  | { kind: "available"; version: string }
  | { kind: "installing"; version: string; percent: number | null }
  | { kind: "failed"; version: string };

/**
 * A sidebar row that appears only when a newer signed Clovy release exists.
 * Clicking it downloads the release, checks its signature, installs it and
 * restarts Clovy. The native side decides whether this copy can update
 * (dev builds and .deb installs cannot), so this only asks it.
 */
export function UpdateRow() {
  const [state, setState] = useState<State>({ kind: "idle" });

  useEffect(() => {
    if (!isTauri()) return;
    let active = true;
    const check = () =>
      invoke<string | null>("check_for_update")
        .then((version) => {
          if (!active || !version) return;
          setState((current) =>
            current.kind === "idle" || current.kind === "available"
              ? { kind: "available", version }
              : current,
          );
        })
        .catch(() => {});
    void check();
    const timer = window.setInterval(check, CHECK_EVERY_MS);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, []);

  if (state.kind === "idle") return null;

  async function install(version: string) {
    setState({ kind: "installing", version, percent: null });
    const stop = await listen<[number, number | null]>("update-progress", ({ payload }) => {
      const [done, total] = payload;
      setState({
        kind: "installing",
        version,
        percent: total ? Math.min(100, Math.round((done / total) * 100)) : null,
      });
    });
    try {
      // On success Clovy restarts into the new version and this never returns.
      await invoke("install_update");
    } catch {
      setState({ kind: "failed", version });
    } finally {
      stop();
    }
  }

  const label =
    state.kind === "installing"
      ? state.percent === null
        ? "Updating"
        : `Updating ${state.percent}%`
      : state.kind === "failed"
        ? "Update failed. Try again"
        : `Update to ${state.version}`;

  return (
    <button
      className="mossline-nav mossline-update"
      type="button"
      disabled={state.kind === "installing"}
      onClick={() => void install(state.version)}
    >
      <IconArrowDownCircle size={16} />
      {label}
    </button>
  );
}
