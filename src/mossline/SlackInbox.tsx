import { IconChevronLeftSmall } from "central-icons/IconChevronLeftSmall";
import { type ReactNode, useRef, useState } from "react";
import { useScrollFade } from "../lib/use-scroll-fade";
import { slackPlain } from "./slackFormat";
import { UnreadCount, unreadLabel } from "./UnreadCount";
import type { useSlackInbox } from "./useSlackInbox";

type Inbox = ReturnType<typeof useSlackInbox>;

function SlackConnect({ slack }: { slack: Inbox }) {
  const [busy, setBusy] = useState(false);
  const [copied, setCopied] = useState(false);
  const manifest = slack.status?.manifest ? JSON.stringify(slack.status.manifest, null, 2) : "";
  return (
    <section className="mossline-slack-setup">
      <h2>Connect Instinct on Slack</h2>
      <p>Install Clovy Instinct in the same workspace as your existing Instinct DM.</p>
      <ol>
        <li>
          Open{" "}
          <a href="https://api.slack.com/apps" target="_blank" rel="noreferrer">
            your Slack apps
          </a>{" "}
          and create an app from the manifest.
        </li>
        <li>Install it from OAuth &amp; Permissions and copy the User OAuth Token.</li>
        <li>
          Create an app-level token with <code>connections:write</code> in Basic Information.
        </li>
      </ol>
      {manifest && (
        <details>
          <summary>Slack app manifest</summary>
          <pre>{manifest}</pre>
          <button
            type="button"
            className="mossline-subtle"
            onClick={() => {
              void navigator.clipboard.writeText(manifest).then(
                () => setCopied(true),
                () => setCopied(false),
              );
            }}
          >
            {copied ? "Copied" : "Copy manifest"}
          </button>
        </details>
      )}
      <form
        onSubmit={async (event) => {
          event.preventDefault();
          if (busy) return;
          const form = event.currentTarget;
          const fields = new FormData(form);
          setBusy(true);
          try {
            if (
              await slack.connect({
                userToken: String(fields.get("userToken") ?? ""),
                appToken: String(fields.get("appToken") ?? ""),
                conversation: String(fields.get("conversation") ?? ""),
              })
            )
              form.reset();
          } finally {
            setBusy(false);
          }
        }}
      >
        <label>
          Instinct DM or thread link
          <input name="conversation" className="dialog-input" required />
        </label>
        <label>
          User OAuth token
          <input
            name="userToken"
            type="password"
            className="dialog-input"
            autoComplete="off"
            required
          />
        </label>
        <label>
          App-level token
          <input
            name="appToken"
            type="password"
            className="dialog-input"
            autoComplete="off"
            required
          />
        </label>
        {slack.error && (
          <div className="mossline-slack-error-row">
            <p className="settings-row-error" role="alert">
              {slack.error}
            </p>
            {!slack.status && (
              <button type="button" className="mossline-subtle" onClick={slack.retryStatus}>
                Retry connection
              </button>
            )}
          </div>
        )}
        <button type="submit" className="primary-action" disabled={busy || !slack.status}>
          {busy ? "Connecting…" : "Connect Slack"}
        </button>
      </form>
    </section>
  );
}

function threadTitle(text: string) {
  return slackPlain(text) || "Slack thread";
}

export function SlackInbox({
  slack,
  avatar,
  back,
  conversation,
}: {
  slack: Inbox;
  avatar: ReactNode;
  back: () => void;
  conversation: ReactNode;
}) {
  const list = useRef<HTMLDivElement>(null);
  const fade = useScrollFade(list);
  const [includeStandalone, setIncludeStandalone] = useState(false);
  const connected = slack.sample || slack.status?.ready;
  const threadUnread = (id: string) => Math.max(1, slack.unread[id]?.count ?? 1);
  const threads = includeStandalone
    ? slack.threads
    : slack.threads.filter((thread) => thread.replies > 0);
  return (
    <div className="agent-workspace mossline-agent-layout mossline-slack" data-home="true">
      <header className="mossline-slack-header">
        <button
          type="button"
          className="icon-button mossline-back"
          aria-label="Back to inbox"
          onClick={back}
        >
          <IconChevronLeftSmall size={16} />
        </button>
        <div className="mossline-slack-title">
          {avatar}
          <span>Instinct · Slack</span>
        </div>
        {connected && (
          <span className="mossline-slack-state" role="status">
            {slack.sample ? "Preview" : slack.status?.live ? "Live" : "Connecting to Slack…"}
          </span>
        )}
      </header>
      {connected ? (
        <div className="mossline-slack-body" data-thread-open={Boolean(slack.thread) || undefined}>
          <nav className="mossline-slack-threads" aria-label="Slack threads">
            <div className="mossline-slack-list-header">
              <h2>Threads</h2>
              <button
                type="button"
                className="mossline-slack-filter"
                aria-pressed={includeStandalone}
                onClick={() => {
                  if (includeStandalone && slack.thread?.replies === 0) slack.select(undefined);
                  setIncludeStandalone(!includeStandalone);
                }}
              >
                All messages
              </button>
            </div>
            <div className="scroll-fade-mask mossline-slack-list" ref={list} {...fade.props}>
              {threads.map((thread) => (
                <button
                  type="button"
                  className="sidebar-nav-item mossline-slack-row"
                  aria-current={thread.id === slack.selected ? "page" : undefined}
                  aria-label={
                    slack.unread[thread.id]?.unread
                      ? `${threadTitle(thread.text)}, ${unreadLabel(threadUnread(thread.id))}`
                      : undefined
                  }
                  data-active={thread.id === slack.selected || undefined}
                  key={thread.id}
                  onClick={() => slack.select(thread.id)}
                >
                  <span className="mossline-slack-row-label">
                    <span>{threadTitle(thread.text)}</span>
                    {thread.replies > 0 && (
                      <small>
                        {thread.replies} {thread.replies === 1 ? "reply" : "replies"}
                      </small>
                    )}
                  </span>
                  {slack.unread[thread.id]?.unread && (
                    <UnreadCount count={threadUnread(thread.id)} />
                  )}
                </button>
              ))}
              {!threads.length && (
                <p className="mossline-slack-state mossline-slack-list-empty">
                  {slack.error ||
                    (includeStandalone
                      ? "No messages loaded yet."
                      : "No replied threads loaded yet.")}
                </p>
              )}
              {slack.moreThreads && (
                <button type="button" className="mossline-subtle" onClick={slack.moreThreads}>
                  Load more threads
                </button>
              )}
            </div>
          </nav>
          <div className="mossline-conversation mossline-slack-chat">
            {slack.thread ? (
              <>
                <header className="mossline-slack-thread-title">
                  <button
                    type="button"
                    className="icon-button mossline-slack-back"
                    aria-label="Back to threads"
                    onClick={() => slack.select(undefined)}
                  >
                    <IconChevronLeftSmall size={16} />
                  </button>
                  <strong>{threadTitle(slack.thread.text)}</strong>
                  {slack.cancelSending && (
                    <button type="button" className="mossline-subtle" onClick={slack.cancelSending}>
                      Cancel waiting
                    </button>
                  )}
                  {slack.openInSlack && (
                    <button
                      type="button"
                      className="mossline-subtle"
                      disabled={slack.sending}
                      onClick={slack.openInSlack}
                    >
                      Open in Slack
                    </button>
                  )}
                  {slack.moreReplies && (
                    <button type="button" className="mossline-subtle" onClick={slack.moreReplies}>
                      Load more replies
                    </button>
                  )}
                </header>
                {conversation}
              </>
            ) : (
              <p className="mossline-slack-empty">Select a thread</p>
            )}
          </div>
        </div>
      ) : (
        <SlackConnect slack={slack} />
      )}
    </div>
  );
}
