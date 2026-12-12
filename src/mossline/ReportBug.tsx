import { useEffect, useId, useState } from "react";
import desktopConfig from "../../desktop/tauri.conf.json";
import { APP_COMMIT_HASH } from "../app/build-info";
import { Dialog, DialogField } from "../components/ui/Dialog";
import { inboxRequest } from "./useInbox";

/** Clovy's own version (the desktop app), not the upstream web package's. */
export const CLOVY_VERSION = desktopConfig.version;

type Preview = {
  version: string;
  commit: string;
  os: string;
  arch: string;
  agents: string[];
  errors: string[];
};

/**
 * Report a bug: Agent Hub opens GitHub's new-issue page, pre-filled. Nothing is
 * filed until the reporter presses Create on GitHub.
 */
export function ReportBug({
  open,
  onClose,
  agents,
}: {
  open: boolean;
  onClose: () => void;
  /** Kinds of agent the reporter can pick, e.g. "Dot", "Grok". */
  agents: readonly string[];
}) {
  const textId = useId();
  const agentId = useId();
  const [text, setText] = useState("");
  const [agent, setAgent] = useState("");
  const [details, setDetails] = useState(true);
  const [preview, setPreview] = useState<Preview | null>(null);
  const [showing, setShowing] = useState(false);
  const [sending, setSending] = useState(false);
  const [error, setError] = useState("");

  // Each opening starts fresh; only an unsent description is kept.
  useEffect(() => {
    if (!open) return;
    setAgent("");
    setDetails(true);
    setPreview(null);
    setShowing(false);
    setError("");
  }, [open]);

  async function show() {
    if (showing) {
      setShowing(false);
      return;
    }
    setShowing(true);
    setError("");
    try {
      const query = new URLSearchParams({ version: CLOVY_VERSION, commit: APP_COMMIT_HASH });
      setPreview(await inboxRequest<Preview>(`/api/report-bug/details?${query}`));
    } catch (reason) {
      setShowing(false);
      setError(reason instanceof Error ? reason.message : "Could not read the app details.");
    }
  }

  async function send() {
    setSending(true);
    setError("");
    try {
      await inboxRequest("/api/report-bug", {
        text,
        agent,
        details,
        version: CLOVY_VERSION,
        commit: APP_COMMIT_HASH,
      });
      setText("");
      setPreview(null);
      setShowing(false);
      onClose();
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "Could not open GitHub.");
    } finally {
      setSending(false);
    }
  }

  return (
    <Dialog
      open={open}
      onClose={onClose}
      title="Report a bug"
      description="Opens a new GitHub issue in your browser. You can check and edit it before you create it."
      className="report-dialog"
      initialFocusSelector=".dialog-textarea"
      closeDisabled={sending}
      footer={
        <>
          <button type="button" className="btn btn-ghost" disabled={sending} onClick={onClose}>
            Cancel
          </button>
          <button
            type="button"
            className="primary-action primary-solid"
            disabled={!text.trim() || sending}
            aria-busy={sending || undefined}
            onClick={() => void send()}
          >
            Open on GitHub
          </button>
        </>
      }
    >
      <div className="dialog-body">
        <DialogField label="What happened?" htmlFor={textId}>
          <textarea
            id={textId}
            className="dialog-textarea"
            rows={5}
            value={text}
            disabled={sending}
            placeholder="What you did, what you expected, and what happened instead"
            onChange={(event) => setText(event.currentTarget.value)}
          />
        </DialogField>
        <DialogField label="Which agent?" htmlFor={agentId}>
          <select
            id={agentId}
            className="dialog-input"
            value={agent}
            disabled={sending}
            onChange={(event) => setAgent(event.currentTarget.value)}
          >
            <option value="">Any or not sure</option>
            {agents.map((name) => (
              <option key={name} value={name}>
                {name}
              </option>
            ))}
          </select>
        </DialogField>
        <label className="report-dialog-diagnostics">
          <input
            type="checkbox"
            checked={details}
            disabled={sending}
            onChange={(event) => setDetails(event.currentTarget.checked)}
          />
          <span>
            Include app details and recent errors. Account names, messages and keys are never
            included.
          </span>
        </label>
        {details && (
          <button
            type="button"
            className="btn btn-ghost mossline-report-show"
            onClick={() => void show()}
          >
            {showing ? "Hide" : "Show"}
          </button>
        )}
        {details && showing && preview && (
          <div className="mossline-report-preview">
            <p>
              Clovy {preview.version} (commit {preview.commit}) · {preview.os}, {preview.arch}
            </p>
            <p>Connected: {preview.agents.join(", ") || "none"}</p>
            {preview.errors.length ? (
              <pre>
                {preview.errors.map((line, index) => (
                  // Lines can repeat, so their position is part of the key.
                  // biome-ignore lint/suspicious/noArrayIndexKey: log lines are not unique.
                  <span key={`${index}-${line}`}>{line}</span>
                ))}
              </pre>
            ) : (
              <p>No recent errors.</p>
            )}
          </div>
        )}
        {error ? (
          <p className="report-dialog-error" role="alert">
            {error}
          </p>
        ) : null}
      </div>
    </Dialog>
  );
}
