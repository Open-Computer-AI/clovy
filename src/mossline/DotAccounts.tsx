import { invoke, isTauri } from "@tauri-apps/api/core";
import { IconPlusSmall } from "central-icons/IconPlusSmall";
import { IconTrashCan } from "central-icons/IconTrashCan";
import { useState } from "react";
import { HoverTip } from "../components/ui/HoverTip";
import type { AgentId, Connection, Connections } from "./model";
import { inboxRequest } from "./useInbox";

type State = "ready" | "signed-out" | "no-sign-in" | "busy";

function stateOf(connection?: Connection): State {
  if (connection?.ready) return "ready";
  if (connection?.label === "Sign in") return connection.canRemove ? "signed-out" : "no-sign-in";
  return "busy";
}

const statusText: Record<Exclude<State, "busy">, string> = {
  ready: "Connected",
  "signed-out": "Signed out",
  "no-sign-in": "Not signed in",
};

/**
 * Every ChatGPT account with a Dot, as one grouped list: its face, its number,
 * whether it is connected, and what you can do about it. Removing asks first,
 * inside the row, so nothing jumps around.
 */
export function DotAccounts({
  ids,
  connections,
  open,
  recheck,
}: {
  ids: readonly AgentId[];
  connections: Connections;
  open: (id: AgentId) => void;
  recheck: () => void;
}) {
  const [busy, setBusy] = useState<AgentId | "add" | null>(null);
  const [confirming, setConfirming] = useState<AgentId | null>(null);
  const [notice, setNotice] = useState("");
  const native = isTauri();

  // ChatGPT's own sign-in window. Signing in to an account already here
  // renews it in place; any other account is added.
  const signIn = async (id: AgentId | "add") => {
    setBusy(id);
    setNotice("");
    try {
      await invoke("open_dot_login");
    } catch (error) {
      setNotice(typeof error === "string" ? error : "ChatGPT sign-in did not open.");
    } finally {
      setBusy(null);
    }
  };
  const remove = async (id: AgentId) => {
    setBusy(id);
    setNotice("");
    try {
      await inboxRequest(`/api/dot/accounts/${id}/remove`, {});
      setConfirming(null);
      recheck();
    } catch (error) {
      setNotice(error instanceof Error ? error.message : "That account was not removed.");
    } finally {
      setBusy(null);
    }
  };

  // The primary slot with no sign-in at all is only a placeholder; the add
  // row below covers it.
  const shown = ids.filter((id) => !(id === "dot" && stateOf(connections[id]) === "no-sign-in"));

  return (
    <div className="mossline-dot-accounts">
      <ul className="mossline-account-list">
        {shown.map((id) => {
          const connection = connections[id];
          const state = stateOf(connection);
          const number = connection?.dotNumber ?? 1;
          const title = `Account ${number}`;
          const name = connection?.dotProfile?.name;
          const status = state === "busy" ? connection?.label || "Checking" : statusText[state];
          const asking = confirming === id;
          return (
            <li
              key={id}
              className="mossline-account"
              data-state={state}
              data-confirming={asking || undefined}
            >
              <img
                className="mossline-account-face"
                src={connection?.dotProfile?.avatar || "/agent-icons/dot.png"}
                onError={(event) => {
                  event.currentTarget.src = "/agent-icons/dot.png";
                }}
                alt=""
                draggable={false}
              />
              {asking ? (
                <div className="mossline-account-text">
                  <strong>Remove {title}?</strong>
                  <span className="mossline-account-detail">
                    Clovy signs out of it. The Dot and its chats stay in ChatGPT.
                  </span>
                </div>
              ) : (
                <div className="mossline-account-text">
                  <strong>
                    {title}
                    {name && name !== "Dot" ? (
                      <span className="mossline-account-name"> · {name}</span>
                    ) : null}
                  </strong>
                  <span className="mossline-account-status" title={connection?.detail}>
                    <i aria-hidden="true" />
                    {status}
                  </span>
                </div>
              )}
              <div className="mossline-account-actions">
                {asking ? (
                  <>
                    <button
                      className="primary-action"
                      type="button"
                      disabled={busy !== null}
                      onClick={() => setConfirming(null)}
                    >
                      Cancel
                    </button>
                    <button
                      className="primary-action primary-solid primary-destructive"
                      type="button"
                      disabled={busy !== null}
                      onClick={() => remove(id)}
                    >
                      {busy === id ? "Removing…" : "Remove"}
                    </button>
                  </>
                ) : (
                  <>
                    {state === "ready" && (
                      <button className="primary-action" type="button" onClick={() => open(id)}>
                        Open
                      </button>
                    )}
                    {state === "signed-out" && native && (
                      <button
                        className="primary-action"
                        type="button"
                        disabled={busy !== null}
                        onClick={() => signIn(id)}
                      >
                        {busy === id ? "Opening…" : "Sign in again"}
                      </button>
                    )}
                    {connection?.canRemove && (
                      <HoverTip tip={`Remove ${title}`} compact>
                        <button
                          className="mossline-account-remove"
                          type="button"
                          aria-label={`Remove ${title}`}
                          disabled={busy !== null}
                          onClick={() => setConfirming(id)}
                        >
                          <IconTrashCan size={16} aria-hidden />
                        </button>
                      </HoverTip>
                    )}
                  </>
                )}
              </div>
            </li>
          );
        })}
        {native && (
          <li className="mossline-account mossline-account-add">
            <button type="button" disabled={busy !== null} onClick={() => signIn("add")}>
              <span className="mossline-account-face" aria-hidden="true">
                <IconPlusSmall size={18} />
              </span>
              <span className="mossline-account-text">
                <strong>{busy === "add" ? "Opening ChatGPT…" : "Add ChatGPT account"}</strong>
                <span className="mossline-account-detail">
                  Sign in to another account that has a Dot
                </span>
              </span>
            </button>
          </li>
        )}
      </ul>
      {notice && (
        <p className="mossline-account-notice" role="status">
          {notice}
        </p>
      )}
      <p className="mossline-account-note">
        Clovy keeps each account's ChatGPT session on this Mac, so it can reach more than the Dot.
      </p>
    </div>
  );
}
