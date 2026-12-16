import { invoke, isTauri } from "@tauri-apps/api/core";
import { IconCheckmark1Small } from "central-icons/IconCheckmark1Small";
import { IconMacbook } from "central-icons/IconMacbook";
import { IconPlusSmall } from "central-icons/IconPlusSmall";
import { IconSquareBehindSquare1 } from "central-icons/IconSquareBehindSquare1";
import { IconTrashCan } from "central-icons/IconTrashCan";
import { Fragment, useEffect, useRef, useState } from "react";
import { HoverTip } from "../components/ui/HoverTip";
import {
  type DeviceStatus,
  cancelDevice,
  deviceLine,
  deviceStatus,
  importLocal,
  localAccount,
  needsSignInSoon,
  openDevicePage,
  startDevice,
} from "./dotSignIn";
import { thisDevice } from "../lib/platform";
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

const ADDED_ELSEWHERE = "That was a different ChatGPT account, so Clovy added it as a new account.";

/**
 * Every ChatGPT account with a Dot, as one grouped list: its face, its number,
 * whether it is connected, and what you can do about it. Removing asks first,
 * inside the row, so nothing jumps around.
 *
 * Linking a Dot offers the ChatGPT account already on this Mac, then ChatGPT
 * sign-in on OpenAI's page with a short code, then today's sign-in window as a
 * quieter fallback. "Sign in again" on an account opens the same choices.
 */
export function DotAccounts({
  ids,
  connections,
  open,
  recheck,
}: {
  ids: readonly AgentId[];
  connections: Connections;
  /** Omit to leave out "Open", as onboarding does: the inbox is not on screen. */
  open?: (id: AgentId) => void;
  recheck: () => void;
}) {
  const [busy, setBusy] = useState<AgentId | "add" | "mac" | "device" | null>(null);
  const [confirming, setConfirming] = useState<AgentId | null>(null);
  const [notice, setNotice] = useState("");
  const [info, setInfo] = useState("");
  // The account whose "Sign in again" choices are open; null for adding one.
  const [choosing, setChoosing] = useState<AgentId | null>(null);
  const [local, setLocal] = useState<{ email?: string; linked?: boolean }>({});
  const [device, setDevice] = useState<DeviceStatus>({ state: "idle" });
  const [copied, setCopied] = useState(false);
  const native = isTauri();
  const accountsKey = ids.join(" ");

  // The poll below reads these through refs: the inbox hands a new recheck on
  // every render, and restarting the timer each time could starve the poll.
  const recheckRef = useRef(recheck);
  recheckRef.current = recheck;
  const choosingRef = useRef(choosing);
  choosingRef.current = choosing;
  const copyTimer = useRef<ReturnType<typeof setTimeout>>();

  useEffect(() => () => clearTimeout(copyTimer.current), []);

  // The account on this Mac, asked again whenever the list of accounts changes
  // or an account's "Sign in again" choices open (it may have just signed out).
  // biome-ignore lint/correctness/useExhaustiveDependencies: accountsKey and choosing are the triggers to ask again
  useEffect(() => {
    if (!native) return;
    let live = true;
    void localAccount().then((found) => {
      if (live) setLocal(found);
    });
    return () => {
      live = false;
    };
  }, [native, accountsKey, choosing]);

  // While OpenAI's page waits for approval, ask Agent Hub how it is going.
  useEffect(() => {
    if (device.state !== "pending") return;
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = () => {
      void deviceStatus()
        .then((next) => {
          if (!live) return;
          if (next.state === "pending") {
            timer = setTimeout(poll, 2000);
            return;
          }
          setDevice({ state: "idle" });
          if (next.state === "linked") {
            setInfo(choosingRef.current && next.added ? ADDED_ELSEWHERE : "");
            setChoosing(null);
            recheckRef.current();
          } else {
            setNotice(deviceLine(next));
          }
        })
        .catch((error: unknown) => {
          if (!live) return;
          setDevice({ state: "idle" });
          setNotice(error instanceof Error ? error.message : "ChatGPT sign-in did not finish.");
        });
    };
    timer = setTimeout(poll, 2000);
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [device.state]);

  const begin = (what: NonNullable<typeof busy>) => {
    setBusy(what);
    setNotice("");
    setInfo("");
  };
  const failed = (error: unknown, fallback: string) =>
    setNotice(error instanceof Error ? error.message : fallback);

  const linkMac = async () => {
    begin("mac");
    try {
      const { added } = await importLocal();
      setInfo(choosing && added ? ADDED_ELSEWHERE : "");
      setChoosing(null);
      setLocal(await localAccount());
      recheck();
    } catch (error) {
      failed(error, "Could not link the Dot. Try again.");
    } finally {
      setBusy(null);
    }
  };
  const startCode = async () => {
    begin("device");
    try {
      const started = await startDevice();
      setCopied(false);
      setDevice({ state: "pending", code: started.code });
    } catch (error) {
      failed(error, "ChatGPT sign-in did not start. Try again.");
    } finally {
      setBusy(null);
    }
  };
  const stopCode = async () => {
    setDevice({ state: "idle" });
    try {
      await cancelDevice();
    } catch {
      // Nothing is waiting any more either way.
    }
  };
  const copyCode = async () => {
    if (!device.code) return;
    try {
      await navigator.clipboard.writeText(device.code);
      setCopied(true);
      clearTimeout(copyTimer.current);
      copyTimer.current = setTimeout(() => setCopied(false), 1600);
    } catch {
      setNotice("Could not copy the code. Type it on the OpenAI page instead.");
    }
  };
  const reopen = async () => {
    try {
      await openDevicePage();
    } catch (error) {
      failed(error, "Could not open the OpenAI page.");
    }
  };

  // ChatGPT's own sign-in window, now the fallback. Signing in to an account
  // already here renews it in place; any other account is added.
  const signIn = async (id: AgentId | "add") => {
    begin(id);
    try {
      await invoke("open_dot_login");
    } catch (error) {
      setNotice(typeof error === "string" ? error : "ChatGPT sign-in did not open.");
    } finally {
      setBusy(null);
    }
  };
  const remove = async (id: AgentId) => {
    begin(id);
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

  const working = busy !== null || device.state === "pending";
  const showMac = Boolean(local.email) && !local.linked;
  const linkOptions = (key: string) => (
    <Fragment key={`${key}-options`}>
      {showMac && device.state !== "pending" && (
        <li key={`${key}-mac`} className="mossline-account mossline-account-add">
          <button type="button" disabled={working} onClick={linkMac}>
            <span className="mossline-account-face" aria-hidden="true">
              <IconMacbook size={18} />
            </span>
            <span className="mossline-account-text">
              <strong>{busy === "mac" ? "Linking…" : `Use ChatGPT on ${thisDevice()}`}</strong>
              <span className="mossline-account-detail">{local.email}</span>
            </span>
          </button>
        </li>
      )}
      {device.state === "pending" ? (
        <li key={`${key}-code`} className="mossline-account mossline-account-code">
          <div className="mossline-code-header">
            <strong className="mossline-account-code-text" title={device.code}>
              {device.code}
            </strong>
            <HoverTip tip={copied ? "Copied" : "Copy code"} compact>
              <button
                className="primary-action mossline-account-copy"
                type="button"
                aria-label="Copy code"
                onClick={copyCode}
              >
                {copied ? (
                  <>
                    <IconCheckmark1Small size={14} aria-hidden />
                    <span>Copied</span>
                  </>
                ) : (
                  <>
                    <IconSquareBehindSquare1 size={14} aria-hidden />
                    <span>Copy</span>
                  </>
                )}
              </button>
            </HoverTip>
          </div>
          <p className="mossline-account-detail mossline-code-detail">{deviceLine(device)}</p>
          <div className="mossline-code-actions">
            <button className="primary-action primary-solid" type="button" onClick={reopen}>
              Open the page again
            </button>
            <button className="primary-action" type="button" onClick={stopCode}>
              Cancel
            </button>
          </div>
        </li>
      ) : (
        <li key={`${key}-device`} className="mossline-account mossline-account-add">
          <button type="button" disabled={working} onClick={startCode}>
            <span className="mossline-account-face" aria-hidden="true">
              <IconPlusSmall size={18} />
            </span>
            <span className="mossline-account-text">
              <strong>{busy === "device" ? "Opening OpenAI…" : "Sign in with ChatGPT"}</strong>
              <span className="mossline-account-detail">Opens OpenAI in your browser</span>
            </span>
          </button>
        </li>
      )}
    </Fragment>
  );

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
          const renewSoon = state === "ready" && needsSignInSoon(connection?.detail);
          const status = renewSoon
            ? "Sign in again soon"
            : state === "busy"
              ? connection?.label || "Checking"
              : statusText[state];
          const asking = confirming === id;
          const canSignIn = native && (state === "signed-out" || renewSoon);
          return [
            <li
              key={id}
              className="mossline-account"
              data-state={state}
              data-attention={renewSoon || undefined}
              data-confirming={asking || undefined}
            >
              <img
                className="mossline-account-face"
                src={connection?.dotProfile?.avatar || "/agent-icons/dot.png"}
                onError={(event) => {
                  if (event.currentTarget.dataset.fallback) return;
                  event.currentTarget.dataset.fallback = "1";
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
                    {state === "ready" && open && (
                      <button className="primary-action" type="button" onClick={() => open(id)}>
                        Open
                      </button>
                    )}
                    {canSignIn && (
                      <button
                        className="primary-action"
                        type="button"
                        disabled={working}
                        aria-expanded={choosing === id}
                        onClick={() => setChoosing(choosing === id ? null : id)}
                      >
                        {choosing === id ? "Close" : "Sign in again"}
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
            </li>,
            choosing === id ? linkOptions(id) : null,
          ];
        })}
        {native && choosing === null && linkOptions("add")}
      </ul>
      {native && (
        <button
          className="mossline-account-other"
          type="button"
          disabled={working}
          onClick={() => signIn(choosing ?? "add")}
        >
          {busy === "add" || (choosing !== null && busy === choosing)
            ? "Opening ChatGPT…"
            : "Sign in another way"}
        </button>
      )}
      {info && (
        <p className="mossline-account-info" role="status">
          {info}
        </p>
      )}
      {notice && (
        <p className="mossline-account-notice" role="status">
          {notice}
        </p>
      )}
      <p className="mossline-account-note">
        Clovy keeps each account's ChatGPT session on {thisDevice()}, so it can reach more than the
        Dot.
      </p>
    </div>
  );
}
