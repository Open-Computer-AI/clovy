import { invoke, isTauri } from "@tauri-apps/api/core";
import { IconBubble2 } from "central-icons/IconBubble2";
import { useState } from "react";
import type { FoRoute, FoState } from "./model";
import { inboxRequest } from "./useInbox";

/**
 * The two ways Fo reaches Clovy, as one list: your Fo account (every Fo chat,
 * replies as Fo writes them) or your iMessage chat with Fo. One is in use at a
 * time; the other row offers to switch.
 */
export function FoAccount({ fo, recheck }: { fo?: FoState; recheck: () => void }) {
  const [busy, setBusy] = useState<FoRoute | "signout" | null>(null);
  const [notice, setNotice] = useState("");
  const native = isTauri();
  const route = fo?.route ?? "imessage";
  const signedIn = Boolean(fo?.signedIn);

  async function run(key: FoRoute | "signout", step: () => Promise<unknown>, failure: string) {
    setBusy(key);
    setNotice("");
    try {
      await step();
      recheck();
    } catch (error) {
      setNotice(
        typeof error === "string" ? error : error instanceof Error ? error.message : failure,
      );
    } finally {
      setBusy(null);
    }
  }

  // Signing in also switches Fo to your account.
  const useAccount = () =>
    run(
      "account",
      () =>
        signedIn ? inboxRequest("/api/fo/route", { route: "account" }) : invoke("open_fo_login"),
      "Fo sign-in did not finish.",
    );
  const useMessages = () =>
    run(
      "imessage",
      () => inboxRequest("/api/fo/route", { route: "imessage" }),
      "Clovy could not switch Fo to iMessage.",
    );
  const signOut = () =>
    run("signout", () => inboxRequest("/api/fo/signout", {}), "Clovy could not sign out of Fo.");

  const accountStatus = signedIn
    ? fo?.account
      ? `Signed in as ${fo.account}`
      : "Signed in"
    : "Not signed in";
  return (
    <div className="mossline-dot-accounts">
      <ul className="mossline-account-list">
        <li
          className="mossline-account"
          data-state={route === "account" ? (signedIn ? "ready" : "signed-out") : "idle"}
        >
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
              {route === "account" && signedIn ? `In use · ${accountStatus}` : accountStatus}
            </span>
          </div>
          <div className="mossline-account-actions">
            {route === "account" && signedIn ? (
              <button
                className="primary-action"
                type="button"
                disabled={busy !== null}
                onClick={signOut}
              >
                {busy === "signout" ? "Signing out…" : "Sign out"}
              </button>
            ) : (
              (signedIn || native) && (
                <button
                  className="primary-action"
                  type="button"
                  disabled={busy !== null}
                  onClick={useAccount}
                >
                  {busy === "account" ? "Waiting for Fo…" : signedIn ? "Use" : "Sign in"}
                </button>
              )
            )}
          </div>
        </li>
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
          ? "Your Fo account shows every Fo chat. Clovy keeps the sign-in in your Mac's Keychain."
          : "Open the Clovy desktop app to sign in to your Fo account."}
      </p>
    </div>
  );
}
