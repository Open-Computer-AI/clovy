import { IconPlusSmall } from "central-icons/IconPlusSmall";
import { IconTrashCan } from "central-icons/IconTrashCan";
import { type ReactNode, useEffect, useRef, useState } from "react";
import { HoverTip } from "../components/ui/HoverTip";
import type { Connections } from "./model";
import { inboxRequest } from "./useInbox";

/**
 * Signs Grok in from Settings. Agent Hub runs grokbot's own login, which opens the
 * sign-in page in the browser; Clovy only waits for it. A Grok sign-in already on
 * this Mac is picked up on its own, so sign-in shows only when there is none. While
 * Grok is connected it offers sign out, which runs grokbot's own logout.
 */

type SignInState = {
  state: "idle" | "pending" | "linked" | "failed";
  canReopen: boolean;
  detail?: string;
  removed?: boolean;
};

const APP_KEEPS_IT =
  "Grok uses the Grok Bot app's sign-in on this Mac. Sign out in that app to remove it.";

const IDLE: SignInState = { state: "idle", canReopen: false };

/**
 * The Grok card's Check again. While Grok is signed out Agent Hub leaves grokbot alone
 * (each run can show a Keychain prompt), so a plain refresh would not look again.
 */
export async function checkGrok(recheck: () => void) {
  try {
    await inboxRequest("/api/grok/signin/check", {});
  } catch {
    // The refresh below still shows whatever Agent Hub knows.
  }
  recheck();
}

export function GrokSignIn({
  connections,
  recheck,
  face,
}: {
  connections: Connections;
  recheck: () => void;
  /** Grok's avatar as the sidebar draws it. */
  face?: ReactNode;
}) {
  const [signIn, setSignIn] = useState<SignInState>(IDLE);
  const [notice, setNotice] = useState("");
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  // Which login grokbot uses on this Mac: its own, the Grok Bot app's, or none.
  const [source, setSource] = useState<string | null>(null);
  const recheckRef = useRef(recheck);
  recheckRef.current = recheck;

  useEffect(() => {
    if (signIn.state !== "pending") return;
    const timer = window.setInterval(async () => {
      try {
        const next = await inboxRequest<SignInState>("/api/grok/signin/status");
        setSignIn(next);
        if (next.state === "linked") recheckRef.current();
        if (next.state === "failed")
          setNotice(next.detail || "Grok sign-in did not finish. Try again.");
      } catch {
        // Agent Hub may be restarting; the next check tries again.
      }
    }, 2000);
    return () => window.clearInterval(timer);
  }, [signIn.state]);

  const act = async (path: string, fallback: string) => {
    setNotice("");
    try {
      const next = await inboxRequest<SignInState>(path, {});
      setSignIn(next);
      if (next.state === "failed") setNotice(next.detail || fallback);
    } catch (error) {
      setNotice(error instanceof Error ? error.message : fallback);
    }
  };

  const ready = connections.grok?.ready;
  const label = connections.grok?.label;
  useEffect(() => {
    // The connection changing (ready, or which state) is when the login may have changed.
    void [ready, label];
    let current = true;
    inboxRequest<{ source: string }>("/api/grok/signin/account")
      .then((account) => {
        if (current) setSource(account.source);
      })
      .catch(() => {
        // Nothing to tell then; the row still works without it.
      });
    return () => {
      current = false;
    };
  }, [ready, label]);

  const signOut = async () => {
    setNotice("");
    setBusy(true);
    try {
      const next = await inboxRequest<SignInState>("/api/grok/signin/signout", {});
      setSignIn({ ...IDLE });
      if (next.state === "failed")
        setNotice(next.detail || "Could not sign out of Grok. Try again.");
      else if (next.removed === false) setNotice(APP_KEEPS_IT);
      recheckRef.current();
    } catch (error) {
      setNotice(error instanceof Error ? error.message : "Could not sign out of Grok. Try again.");
    } finally {
      setBusy(false);
      setConfirming(false);
    }
  };

  const grok = connections.grok;
  const pending = signIn.state === "pending";
  const signedIn = !pending && Boolean(grok?.ready);
  if (!pending && !signedIn && grok?.label !== "Sign in") return null;

  return (
    <div className="mossline-dot-accounts">
      <ul className="mossline-account-list">
        {signedIn ? (
          <li className="mossline-account" data-confirming={confirming || undefined}>
            <span className="mossline-account-face" aria-hidden="true">
              {face}
            </span>
            <div className="mossline-account-text">
              <strong>Grok</strong>
              <span className="mossline-account-detail">
                {source === "app"
                  ? "Using the Grok Bot app's login on this Mac"
                  : "Signed in on this Mac"}
              </span>
            </div>
            <div className="mossline-account-actions">
              {confirming ? (
                <>
                  <button
                    className="primary-action"
                    type="button"
                    disabled={busy}
                    onClick={() => setConfirming(false)}
                  >
                    Cancel
                  </button>
                  <button
                    className="primary-action primary-solid primary-destructive"
                    type="button"
                    disabled={busy}
                    onClick={signOut}
                  >
                    {busy ? "Signing out…" : "Sign out"}
                  </button>
                </>
              ) : (
                <>
                  <button
                    className="primary-action"
                    type="button"
                    onClick={() =>
                      act("/api/grok/signin/start", "Grok sign-in did not start. Try again.")
                    }
                  >
                    Use another account
                  </button>
                  <HoverTip tip="Sign out of Grok" compact>
                    <button
                      className="mossline-account-remove"
                      type="button"
                      aria-label="Sign out of Grok"
                      onClick={() => setConfirming(true)}
                    >
                      <IconTrashCan size={16} aria-hidden />
                    </button>
                  </HoverTip>
                </>
              )}
            </div>
          </li>
        ) : pending ? (
          <li className="mossline-account mossline-account-code">
            <span className="mossline-account-face" aria-hidden="true">
              <IconPlusSmall size={18} />
            </span>
            <div className="mossline-account-text">
              <strong>Waiting for Grok</strong>
              <span className="mossline-account-detail">
                Finish signing in on the page that opened in your browser.
              </span>
            </div>
            <div className="mossline-account-actions">
              {signIn.canReopen && (
                <button
                  className="primary-action"
                  type="button"
                  onClick={() => act("/api/grok/signin/open", "Could not open the page.")}
                >
                  Open the page again
                </button>
              )}
              <button
                className="primary-action"
                type="button"
                onClick={() => act("/api/grok/signin/cancel", "Could not cancel the sign-in.")}
              >
                Cancel
              </button>
            </div>
          </li>
        ) : (
          <li className="mossline-account mossline-account-add">
            <button
              type="button"
              onClick={() =>
                act("/api/grok/signin/start", "Grok sign-in did not start. Try again.")
              }
            >
              <span className="mossline-account-face" aria-hidden="true">
                <IconPlusSmall size={18} />
              </span>
              <span className="mossline-account-text">
                <strong>Sign in with Grok</strong>
                <span className="mossline-account-detail">
                  Opens the sign-in page in your browser
                </span>
              </span>
            </button>
          </li>
        )}
      </ul>
      {!signedIn && !pending && source === "app" && (
        <p className="mossline-account-info" role="status">
          Found a Grok Bot app login on this Mac, but it no longer works. Sign in to continue.
        </p>
      )}
      {notice && (
        <p className="mossline-account-notice" role="status">
          {notice}
        </p>
      )}
    </div>
  );
}
