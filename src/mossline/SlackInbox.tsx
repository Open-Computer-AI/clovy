import { IconChevronLeftSmall } from "central-icons/IconChevronLeftSmall";
import { IconSlack } from "central-icons/IconSlack";
import { Fragment, type ReactNode, useRef, useState } from "react";
import { useScrollFade } from "../lib/use-scroll-fade";
import { ScrollLoader } from "./ScrollLoader";
import { slackDayLabel, slackPlain } from "./slackFormat";
import { UnreadCount, unreadLabel } from "./UnreadCount";
import type { SlackThread, useSlackInbox } from "./useSlackInbox";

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

/** Slack's name for the thread, else its first message. */
export function slackThreadTitle(thread: Pick<SlackThread, "text" | "title">) {
  return slackPlain(thread.title || thread.text) || "Slack thread";
}

function ThreadRow({
  thread,
  active,
  unread,
  onSelect,
}: {
  thread: SlackThread;
  active: boolean;
  unread?: number;
  onSelect: () => void;
}) {
  const title = slackThreadTitle(thread);
  return (
    <button
      type="button"
      className="sidebar-nav-item mossline-slack-row"
      aria-current={active ? "page" : undefined}
      aria-label={unread ? `${title}, ${unreadLabel(unread)}` : title}
      data-active={active || undefined}
      data-unread={unread ? true : undefined}
      onClick={onSelect}
    >
      <span className="mossline-slack-row-title">{title}</span>
      {unread ? <UnreadCount count={unread} /> : null}
    </button>
  );
}

/** Threads in list order, under the day each last moved. */
function byDay(threads: SlackThread[]) {
  const days: { label: string; threads: SlackThread[] }[] = [];
  for (const thread of threads) {
    const label = slackDayLabel(thread.lastReply);
    const last = days[days.length - 1];
    if (last?.label === label) last.threads.push(thread);
    else days.push({ label, threads: [thread] });
  }
  return days;
}

export function SlackInbox({
  slack,
  back,
  conversation,
  title,
  openThread,
  showList,
}: {
  slack: Inbox;
  back: () => void;
  conversation: ReactNode;
  /** The open tab's name for its thread, while the list has not loaded it yet. */
  title?: string;
  /** Picking a thread opens it in the current tab. */
  openThread: (thread: SlackThread) => void;
  /** Back to the list, as a new tab would show it. */
  showList: () => void;
}) {
  const list = useRef<HTMLDivElement>(null);
  const fade = useScrollFade(list);
  const [includeStandalone, setIncludeStandalone] = useState(false);
  const connected = slack.sample || slack.status?.ready;
  const threadUnread = (id: string) => Math.max(1, slack.unread[id]?.count ?? 1);
  const threads = includeStandalone
    ? slack.threads
    : slack.threads.filter((thread) => thread.replies > 0);
  // A tab shows one thread, or the list on a new tab; never both side by side.
  const open = Boolean(slack.selected);
  return (
    <div className="agent-workspace mossline-agent-layout mossline-slack" data-home="true">
      {connected ? (
        <div className="mossline-slack-body" data-thread-open={open || undefined}>
          {!open && (
            <nav className="mossline-slack-threads" aria-label="Slack threads">
              <div className="mossline-slack-list-header">
                <button
                  type="button"
                  className="icon-button mossline-back"
                  aria-label="Back to inbox"
                  onClick={back}
                >
                  <IconChevronLeftSmall size={16} />
                </button>
                <h2>Threads</h2>
                {(slack.sample || !slack.status?.live) && (
                  <span className="mossline-slack-state" role="status">
                    {slack.sample ? "Preview" : "Connecting to Slack…"}
                  </span>
                )}
                <button
                  type="button"
                  className="mossline-slack-filter"
                  aria-pressed={includeStandalone}
                  onClick={() => setIncludeStandalone(!includeStandalone)}
                >
                  All messages
                </button>
              </div>
              <div className="scroll-fade-mask mossline-slack-list" ref={list} {...fade.props}>
                {byDay(threads).map((day) => (
                  <Fragment key={day.label}>
                    <h3 className="mossline-slack-day">{day.label}</h3>
                    {day.threads.map((thread) => (
                      <ThreadRow
                        key={thread.id}
                        thread={thread}
                        active={false}
                        unread={
                          slack.unread[thread.id]?.unread ? threadUnread(thread.id) : undefined
                        }
                        onSelect={() => openThread(thread)}
                      />
                    ))}
                  </Fragment>
                ))}
                {!threads.length && (
                  <p className="mossline-slack-state mossline-slack-list-empty">
                    {slack.error ||
                      (includeStandalone
                        ? "No messages loaded yet."
                        : "No replied threads loaded yet.")}
                  </p>
                )}
                {(slack.moreThreads || slack.loadingMoreThreads) && (
                  <ScrollLoader
                    onLoad={slack.moreThreads}
                    loading={slack.loadingMoreThreads}
                    label="Loading more threads"
                  />
                )}
              </div>
            </nav>
          )}
          {open && (
            <div className="mossline-conversation mossline-slack-chat">
              <header className="mossline-slack-thread-title">
                <button
                  type="button"
                  className="icon-button mossline-slack-back"
                  aria-label="Back to threads"
                  onClick={showList}
                >
                  <IconChevronLeftSmall size={16} />
                </button>
                <strong className="mossline-slack-thread-name">
                  {slack.thread ? slackThreadTitle(slack.thread) : title || "Slack thread"}
                </strong>
                {slack.cancelSending && (
                  <button type="button" className="mossline-subtle" onClick={slack.cancelSending}>
                    Cancel waiting
                  </button>
                )}
                {slack.openInSlack && (
                  <button
                    type="button"
                    className="icon-button mossline-slack-open"
                    aria-label="Open in Slack"
                    title="Open in Slack"
                    disabled={slack.sending}
                    onClick={slack.openInSlack}
                  >
                    <IconSlack size={16} />
                  </button>
                )}
              </header>
              {conversation}
            </div>
          )}
        </div>
      ) : (
        <SlackConnect slack={slack} />
      )}
    </div>
  );
}
