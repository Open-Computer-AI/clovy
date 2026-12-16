import { invoke, isTauri } from "@tauri-apps/api/core";
import { IconBubble2 } from "central-icons/IconBubble2";
import { IconPlusSmall } from "central-icons/IconPlusSmall";
import { IconTrashCan } from "central-icons/IconTrashCan";
import { useEffect, useRef, useState } from "react";
import { HoverTip } from "../components/ui/HoverTip";
import { signInHome } from "../lib/platform";
import type { FoAccountInfo, FoRoute, FoState } from "./model";
import { inboxRequest } from "./useInbox";

/**
 * Connects one or many Fo accounts (every Fo chat across all linked accounts)
 * or falls back to your iMessage chat with Fo. Users can add unlimited Fo
 * accounts and remove any individual account cleanly.
 */
export function FoAccount({ fo, recheck }: { fo?: FoState; recheck: () => void }) {
  const [busy, setBusy] = useState<string | null>(null);
  const [confirming, setConfirming] = useState<string | null>(null);
  const [notice, setNotice] = useState("");
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const native = isTauri();
  const route = fo?.route ?? "imessage";
  const signedIn = Boolean(fo?.signedIn);

  const accounts: FoAccountInfo[] =
    fo?.accounts && fo.accounts.length > 0
      ? fo.accounts
      : signedIn
        ? [
            {
              id: "primary",
              account: fo?.account || "Fo account",
              signedIn: true,
              chatCount: fo?.chats.length ?? 0,
              canRemove: true,
              error: fo?.error,
            },
          ]
        : [];

  async function run(key: string, step: () => Promise<unknown>, failure: string) {
    setBusy(key);
    setNotice("");
    try {
      await step();
      if (mounted.current) {
        setConfirming(null);
        recheck();
      }
    } catch (error) {
      if (mounted.current) {
        setNotice(
          typeof error === "string" ? error : error instanceof Error ? error.message : failure,
        );
      }
    } finally {
      if (mounted.current) setBusy(null);
    }
  }

  const signInAccount = () =>
    run("add", () => invoke("open_fo_login"), "Fo sign-in did not finish.");

  const useAccountRoute = () =>
    run(
      "account" satisfies FoRoute,
      () =>
        signedIn ? inboxRequest("/api/fo/route", { route: "account" }) : invoke("open_fo_login"),
      "Fo sign-in did not finish.",
    );

  const useMessages = () =>
    run(
      "imessage" satisfies FoRoute,
      () => inboxRequest("/api/fo/route", { route: "imessage" }),
      "Clovy could not switch Fo to iMessage.",
    );

  const removeAccount = (acct: FoAccountInfo) =>
    run(
      `remove:${acct.id}`,
      () =>
        accounts.length <= 1 && acct.id === "primary"
          ? inboxRequest("/api/fo/signout", {})
          : inboxRequest(`/api/fo/accounts/${acct.id}/remove`, {}),
      "Clovy could not remove that Fo account.",
    );

  return (
    <div className="mossline-dot-accounts">
      <ul className="mossline-account-list">
        {accounts.length > 0 ? (
          accounts.map((acct, index) => {
            const isConfirming = confirming === acct.id;
            const removing = busy === `remove:${acct.id}`;
            const detail =
              route === "account"
                ? `In use · ${acct.chatCount ? `${acct.chatCount} chats` : "Signed in"}`
                : "Signed in";
            return (
              <li
                key={acct.id}
                className="mossline-account"
                data-state={route === "account" ? "ready" : "idle"}
                data-confirming={isConfirming || undefined}
              >
                <img
                  className="mossline-account-face"
                  src="/agent-icons/fo.png"
                  alt=""
                  draggable={false}
                />
                <div className="mossline-account-text">
                  <strong>
                    {acct.account || `Fo account ${index + 1}`}
                    {accounts.length > 1 && (
                      <span className="mossline-account-name"> · Account {index + 1}</span>
                    )}
                  </strong>
                  <span className="mossline-account-status" title={acct.error}>
                    <i aria-hidden="true" />
                    {detail}
                  </span>
                </div>
                <div className="mossline-account-actions">
                  {isConfirming ? (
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
                        onClick={() => void removeAccount(acct)}
                      >
                        {removing ? "Removing…" : "Remove"}
                      </button>
                    </>
                  ) : (
                    <>
                      {route !== "account" && (
                        <button
                          className="primary-action"
                          type="button"
                          disabled={busy !== null}
                          onClick={useAccountRoute}
                        >
                          {busy === "account" ? "Switching…" : "Use"}
                        </button>
                      )}
                      {accounts.length === 1 && route === "account" ? (
                        <button
                          className="primary-action"
                          type="button"
                          disabled={busy !== null}
                          onClick={() => void removeAccount(acct)}
                        >
                          {removing ? "Signing out…" : "Sign out"}
                        </button>
                      ) : (
                        <HoverTip tip="Remove Fo account" compact>
                          <button
                            className="mossline-account-remove"
                            type="button"
                            aria-label={`Remove ${acct.account || `Fo account ${index + 1}`}`}
                            disabled={busy !== null}
                            onClick={() => setConfirming(acct.id)}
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
          })
        ) : (
          <li className="mossline-account" data-state={route === "account" ? "signed-out" : "idle"}>
            <img
              className="mossline-account-face"
              src="/agent-icons/fo.png"
              alt=""
              draggable={false}
            />
            <div className="mossline-account-text">
              <strong>Fo account</strong>
              <span className="mossline-account-status" title={fo?.error}>
                <i aria-hidden="true" />
                Not signed in
              </span>
            </div>
            <div className="mossline-account-actions">
              {native && (
                <button
                  className="primary-action"
                  type="button"
                  disabled={busy !== null}
                  onClick={useAccountRoute}
                >
                  {busy === "account" ? "Waiting for Fo…" : "Sign in"}
                </button>
              )}
            </div>
          </li>
        )}
        {signedIn && native && (
          <li className="mossline-account mossline-account-add">
            <button type="button" disabled={busy !== null} onClick={signInAccount}>
              <span className="mossline-account-face" aria-hidden="true">
                <IconPlusSmall size={18} />
              </span>
              <span className="mossline-account-text">
                <strong>{busy === "add" ? "Waiting for Fo…" : "Add another Fo account"}</strong>
                <span className="mossline-account-detail">
                  Sign in with another Fo account to see all its chats here
                </span>
              </span>
            </button>
          </li>
        )}
        <li className="mossline-account" data-state={route === "imessage" ? "ready" : "idle"}>
          <span className="mossline-account-face" aria-hidden="true">
            <span className="mossline-account-glyph">
              <IconBubble2 size={16} />
            </span>
          </span>
          <div className="mossline-account-text">
            <strong>iMessage</strong>
            <span className="mossline-account-status">
              <i aria-hidden="true" />
              {route === "imessage"
                ? "In use · Your Messages chat with Fo"
                : "Your Messages chat with Fo"}
            </span>
          </div>
          <div className="mossline-account-actions">
            {route !== "imessage" && (
              <button
                className="primary-action"
                type="button"
                disabled={busy !== null}
                onClick={useMessages}
              >
                {busy === "imessage" ? "Switching…" : "Use"}
              </button>
            )}
          </div>
        </li>
      </ul>
      {notice && (
        <p className="mossline-account-notice" role="status">
          {notice}
        </p>
      )}
      <p className="mossline-account-note">
        {native
          ? `Connect as many Fo accounts as you want. Clovy keeps each sign-in in ${signInHome()}.`
          : "Open the Clovy desktop app to sign in to your Fo account."}
      </p>
    </div>
  );
}
