import { IconPlusSmall } from "central-icons/IconPlusSmall";
import { IconTrashCan } from "central-icons/IconTrashCan";
import { type ReactNode, useEffect, useRef, useState } from "react";
import { HoverTip } from "../components/ui/HoverTip";
import { signInHome, thisDevice } from "../lib/platform";
import type { Connections, GrokAccountInfo } from "./model";
import { inboxRequest } from "./useInbox";

/**
 * Signs one or many Grok accounts in from Settings or Onboarding.
 * - Primary Mac account uses grokbot's Keychain / Grok Bot app sign-in.
 * - Additional accounts ("Add another Grok account") authenticate through
 *   Clovy's unified bridge worker into isolated per-account Keychain slots,
 *   letting users connect unlimited Grok accounts simultaneously.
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
  grokAccounts = [],
  recheck,
  face,
}: {
  connections: Connections;
  grokAccounts?: GrokAccountInfo[];
  recheck: () => void;
  /** Grok's avatar as the sidebar draws it. */
  face?: ReactNode;
}) {
  const [signIn, setSignIn] = useState<SignInState>(IDLE);
  const [addSignIn, setAddSignIn] = useState<SignInState>(IDLE);
  const [notice, setNotice] = useState("");
  const [confirming, setConfirming] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [source, setSource] = useState<string | null>(null);
  const recheckRef = useRef(recheck);
  recheckRef.current = recheck;

  // Poll primary sign-in while waiting on browser OAuth.
  useEffect(() => {
    if (signIn.state !== "pending") return;
    const ctrl = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = async () => {
      try {
        const next = await inboxRequest<SignInState>(
          "/api/grok/signin/status",
          undefined,
          ctrl.signal,
        );
        if (ctrl.signal.aborted) return;
        setSignIn(next);
        if (next.state === "linked") recheckRef.current();
        else if (next.state === "failed")
          setNotice(next.detail || "Grok sign-in did not finish. Try again.");
        else if (next.state === "pending") timer = setTimeout(() => void poll(), 2000);
      } catch {
        if (!ctrl.signal.aborted) timer = setTimeout(() => void poll(), 2000);
      }
    };
    timer = setTimeout(() => void poll(), 2000);
    return () => {
      ctrl.abort();
      clearTimeout(timer);
    };
  }, [signIn.state]);

  // Poll additional Grok account OAuth via unified bridge worker.
  useEffect(() => {
    if (addSignIn.state !== "pending") return;
    const ctrl = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = async () => {
      try {
        const next = await inboxRequest<SignInState>(
          "/api/grok/accounts/add/status",
          undefined,
          ctrl.signal,
        );
        if (ctrl.signal.aborted) return;
        setAddSignIn(next);
        if (next.state === "linked") {
          setAddSignIn(IDLE);
          recheckRef.current();
        } else if (next.state === "failed") {
          setNotice(next.detail || "Grok sign-in did not finish. Try again.");
        } else if (next.state === "pending") {
          timer = setTimeout(() => void poll(), 2000);
        }
      } catch {
        if (!ctrl.signal.aborted) timer = setTimeout(() => void poll(), 2000);
      }
    };
    timer = setTimeout(() => void poll(), 2000);
    return () => {
      ctrl.abort();
      clearTimeout(timer);
    };
  }, [addSignIn.state]);

  const act = async (path: string, fallback: string, forAdditional = false) => {
    if (busy) return;
    setBusy(true);
    setNotice("");
    try {
      const next = await inboxRequest<SignInState>(path, {});
      if (forAdditional) setAddSignIn(next);
      else setSignIn(next);
      if (next.state === "failed") setNotice(next.detail || fallback);
    } catch (error) {
      setNotice(error instanceof Error ? error.message : fallback);
    } finally {
      setBusy(false);
    }
  };

  const ready = connections.grok?.ready;
  const label = connections.grok?.label;
  useEffect(() => {
    void [ready, label];
    let current = true;
    inboxRequest<{ source: string }>("/api/grok/signin/account")
      .then((account) => {
        if (current) setSource(account.source);
      })
      .catch(() => {});
    return () => {
      current = false;
    };
  }, [ready, label]);

  const signOutPrimary = async () => {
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
      setConfirming(null);
    }
  };

  const removeExtraAccount = async (accountId: string) => {
    setNotice("");
    setBusy(true);
    try {
      await inboxRequest(`/api/grok/accounts/${accountId}/remove`, {});
      recheckRef.current();
    } catch (error) {
      setNotice(error instanceof Error ? error.message : "Could not remove that Grok account.");
    } finally {
      setBusy(false);
      setConfirming(null);
    }
  };

  const grok = connections.grok;
  const pendingPrimary = signIn.state === "pending";
  const pendingAdd = addSignIn.state === "pending";
  const signedIn = !pendingPrimary && Boolean(grok?.ready);
  const brokenApp = !signedIn && source === "app";
  const extraAccounts = grokAccounts.filter((acct) => acct.id !== "default");

  if (!pendingPrimary && !pendingAdd && !signedIn && grok?.label !== "Sign in") return null;

  return (
    <div className="mossline-dot-accounts">
      <ul className="mossline-account-list">
        {signedIn && (
          <li
            className="mossline-account"
            data-state="ready"
            data-confirming={confirming === "default" || undefined}
          >
            <span className="mossline-account-face" aria-hidden="true">
              {face}
            </span>
            <div className="mossline-account-text">
              <strong>
                Grok
                {extraAccounts.length > 0 && (
                  <span className="mossline-account-name"> · Account 1</span>
                )}
              </strong>
              <span className="mossline-account-status">
                <i aria-hidden="true" />
                {source === "app"
                  ? "Using the Grok Bot app's login on this Mac"
                  : `Signed in on ${thisDevice()}`}
              </span>
            </div>
            <div className="mossline-account-actions">
              {confirming === "default" ? (
                <>
                  <button
                    className="primary-action"
                    type="button"
                    disabled={busy}
                    onClick={() => setConfirming(null)}
                  >
                    Cancel
                  </button>
                  <button
                    className="primary-action primary-solid primary-destructive"
                    type="button"
                    disabled={busy}
                    onClick={signOutPrimary}
                  >
                    {busy ? "Signing out…" : "Sign out"}
                  </button>
                </>
              ) : (
                <>
                  <button
                    className="primary-action"
                    type="button"
                    disabled={busy}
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
                      onClick={() => setConfirming("default")}
                    >
                      <IconTrashCan size={16} aria-hidden />
                    </button>
                  </HoverTip>
                </>
              )}
            </div>
          </li>
        )}

        {extraAccounts.map((acct) => {
          const isConfirming = confirming === acct.id;
          return (
            <li
              key={acct.id}
              className="mossline-account"
              data-state={acct.ready ? "ready" : "signed-out"}
              data-confirming={isConfirming || undefined}
            >
              <span className="mossline-account-face" aria-hidden="true">
                {face}
              </span>
              <div className="mossline-account-text">
                <strong>
                  Grok <span className="mossline-account-name">· {acct.label}</span>
                </strong>
                <span className="mossline-account-status">
                  <i aria-hidden="true" />
                  {acct.ready
                    ? `Connected · ${acct.botsCount} ${acct.botsCount === 1 ? "bot" : "bots"}`
                    : "Reconnecting…"}
                </span>
              </div>
              <div className="mossline-account-actions">
                {isConfirming ? (
                  <>
                    <button
                      className="primary-action"
                      type="button"
                      disabled={busy}
                      onClick={() => setConfirming(null)}
                    >
                      Cancel
                    </button>
                    <button
                      className="primary-action primary-solid primary-destructive"
                      type="button"
                      disabled={busy}
                      onClick={() => void removeExtraAccount(acct.id)}
                    >
                      {busy ? "Removing…" : "Remove"}
                    </button>
                  </>
                ) : (
                  <HoverTip tip={`Remove ${acct.label}`} compact>
                    <button
                      className="mossline-account-remove"
                      type="button"
                      aria-label={`Remove Grok ${acct.label}`}
                      disabled={busy}
                      onClick={() => setConfirming(acct.id)}
                    >
                      <IconTrashCan size={16} aria-hidden />
                    </button>
                  </HoverTip>
                )}
              </div>
            </li>
          );
        })}

        {pendingPrimary ? (
          <li className="mossline-account mossline-account-code">
            <div className="mossline-code-header">
              <strong>Waiting for Grok</strong>
            </div>
            <p className="mossline-account-detail mossline-code-detail">
              Finish signing in on the page that opened in your browser.
            </p>
            <div className="mossline-code-actions">
              {signIn.canReopen && (
                <button
                  className="primary-action primary-solid"
                  type="button"
                  disabled={busy}
                  onClick={() =>
                    act("/api/grok/signin/open", "Could not open the Grok sign-in page.")
                  }
                >
                  Open the page again
                </button>
              )}
              <button
                className="primary-action"
                type="button"
                disabled={busy}
                onClick={() => act("/api/grok/signin/cancel", "Could not cancel Grok sign-in.")}
              >
                Cancel
              </button>
            </div>
          </li>
        ) : pendingAdd ? (
          <li className="mossline-account mossline-account-code">
            <div className="mossline-code-header">
              <strong>Adding another Grok account</strong>
            </div>
            <p className="mossline-account-detail mossline-code-detail">
              Sign in with your next Grok account in the browser window that opened.
            </p>
            <div className="mossline-code-actions">
              {addSignIn.canReopen && (
                <button
                  className="primary-action primary-solid"
                  type="button"
                  disabled={busy}
                  onClick={() =>
                    act(
                      "/api/grok/accounts/add/open",
                      "Could not open the Grok sign-in page.",
                      true,
                    )
                  }
                >
                  Open the page again
                </button>
              )}
              <button
                className="primary-action"
                type="button"
                disabled={busy}
                onClick={() =>
                  act("/api/grok/accounts/add/cancel", "Could not cancel Grok sign-in.", true)
                }
              >
                Cancel
              </button>
            </div>
          </li>
        ) : signedIn ? (
          <li className="mossline-account mossline-account-add">
            <button
              type="button"
              disabled={busy}
              onClick={() =>
                act("/api/grok/accounts/add/start", "Grok sign-in did not start. Try again.", true)
              }
            >
              <span className="mossline-account-face" aria-hidden="true">
                <IconPlusSmall size={18} />
              </span>
              <span className="mossline-account-text">
                <strong>Add another Grok account</strong>
                <span className="mossline-account-detail">
                  Connect unlimited Grok accounts — all their bots appear in Clovy
                </span>
              </span>
            </button>
          </li>
        ) : (
          <li className="mossline-account mossline-account-add">
            <button
              type="button"
              disabled={busy}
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
                  {brokenApp
                    ? "Found a Grok Bot app login on this Mac, but it no longer works. Sign in to continue."
                    : "Opens Grok in your browser"}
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
        Connect as many Grok accounts as you want. Each sign-in stays in {signInHome()}.
      </p>
    </div>
  );
}
