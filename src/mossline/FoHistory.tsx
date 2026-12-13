import { IconBubble2 } from "central-icons/IconBubble2";
import { IconCall } from "central-icons/IconCall";
import { IconEmail1 } from "central-icons/IconEmail1";
import { IconImessage } from "central-icons/IconImessage";
import { IconMagnifyingGlass } from "central-icons/IconMagnifyingGlass";
import { IconPin } from "central-icons/IconPin";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Spinner } from "../components/ui/Spinner";
import { foHistoryDate, foHistoryGroups, foKindLabels } from "./foHistoryDates";
import type { AgentId, FoChat, FoChatId, FoChatKind } from "./model";
import { inboxRequest } from "./useInbox";

const kindIcons: Record<FoChatKind, typeof IconBubble2> = {
  chat: IconBubble2,
  sms: IconImessage,
  email: IconEmail1,
  call: IconCall,
};

/** Every chat in your Fo account, under Fo's date headings, with search and pins. */
export function FoHistory({
  open,
  changed,
  aliases,
  newChat,
  notice,
}: {
  open: (chat: FoChat) => void;
  /** A pin changed: the sidebar should look again. */
  changed: () => void;
  aliases?: Partial<Record<AgentId, string>>;
  /** Start a Fo chat; offered first on this page, which is Fo's new tab. */
  newChat?: () => void;
  /** Why the last new chat did not start. */
  notice?: string;
}) {
  const [chats, setChats] = useState<FoChat[] | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState("");
  const [query, setQuery] = useState("");
  const [busy, setBusy] = useState<FoChatId | null>(null);
  const loadCtrl = useRef<AbortController>();

  const load = useCallback(async (force = false) => {
    loadCtrl.current?.abort();
    const ctrl = new AbortController();
    loadCtrl.current = ctrl;
    setError("");
    if (force) setRefreshing(true);
    try {
      const path = force ? "/api/fo/history?refresh=1" : "/api/fo/history";
      const result = await inboxRequest<{ chats: FoChat[] }>(path, undefined, ctrl.signal);
      if (!ctrl.signal.aborted) setChats(result.chats);
    } catch (reason) {
      if (!ctrl.signal.aborted) {
        setError(reason instanceof Error ? reason.message : "Could not load your Fo chats.");
      }
    } finally {
      if (!ctrl.signal.aborted) setRefreshing(false);
    }
  }, []);
  useEffect(() => {
    void load(false);
    return () => loadCtrl.current?.abort();
  }, [load]);

  async function pin(chat: FoChat) {
    setBusy(chat.id);
    setError("");
    try {
      const { pinned } = await inboxRequest<{ pinned: boolean }>(`/api/fo/chats/${chat.id}/pin`, {
        pinned: !chat.pinned,
      });
      setChats((current) =>
        (current ?? []).map((row) => (row.id === chat.id ? { ...row, pinned } : row)),
      );
      changed();
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "Fo did not change that pin.");
    } finally {
      setBusy(null);
    }
  }

  const labelOf = useCallback((chat: FoChat) => aliases?.[chat.id]?.trim() || chat.name, [aliases]);
  const needle = query.trim().toLowerCase();
  const groups = useMemo(
    () =>
      foHistoryGroups(
        (chats ?? []).filter(
          (chat) =>
            !needle ||
            labelOf(chat).toLowerCase().includes(needle) ||
            chat.name.toLowerCase().includes(needle),
        ),
      ),
    [chats, needle, labelOf],
  );

  return (
    <section className="all-notes-workspace mossline-fo-history" aria-label="Fo chat history">
      <header className="folders-header">
        <div className="folders-heading">
          <h1>Chat history</h1>
        </div>
        <div className="mossline-fo-history-actions">
          <button
            type="button"
            className="mossline-subtle"
            disabled={refreshing}
            onClick={() => void load(true)}
          >
            {refreshing ? "Refreshing…" : "Refresh"}
          </button>
          {newChat && (
            <button type="button" className="primary-action" onClick={newChat}>
              New chat
            </button>
          )}
        </div>
      </header>
      {notice && (
        <p className="mossline-new-chat-note" role="status">
          {notice}
        </p>
      )}
      <div className="folders-controls">
        <label className="folders-search">
          <IconMagnifyingGlass size={14} />
          <input
            type="search"
            placeholder="Search chats"
            aria-label="Search chats"
            value={query}
            onChange={(event) => setQuery(event.currentTarget.value)}
          />
        </label>
      </div>
      {error && (
        <div className="mossline-fo-history-error">
          <p className="settings-row-error" role="alert">
            {error}
          </p>
          {chats === null && (
            <button type="button" className="primary-action" onClick={() => void load(false)}>
              Try again
            </button>
          )}
        </div>
      )}
      {chats === null ? (
        !error && <Spinner className="mossline-fo-history-loading" aria-label="Loading chats" />
      ) : groups.length === 0 ? (
        <div className="folders-empty">
          <p>{needle ? "No chats match." : "No Fo chats yet."}</p>
        </div>
      ) : (
        <div className="dictation-history-groups">
          {groups.map((group) => (
            <section className="dictation-history-group" key={group.label}>
              <h2>{group.label}</h2>
              <ul className="folder-notes all-notes-list">
                {group.chats.map((chat) => {
                  const kind = chat.kind ?? "chat";
                  const Icon = kindIcons[kind] ?? IconBubble2;
                  const title = labelOf(chat);
                  return (
                    <li key={chat.id}>
                      <div className="folder-note-row all-notes-row" data-has-actions="true">
                        <button
                          type="button"
                          className="folder-note-main"
                          onClick={() => open(chat)}
                        >
                          <span className="folder-note-icon" aria-hidden>
                            <Icon size={15} />
                          </span>
                          <span className="folder-note-body">
                            <span className="folder-note-title">
                              {title}
                              {chat.pinned && (
                                <IconPin
                                  size={12}
                                  className="mossline-fo-history-pinned"
                                  aria-label="Pinned"
                                />
                              )}
                            </span>
                            <span className="folder-note-subtitle">
                              {foKindLabels[kind] ?? "Chat"}
                              {chat.accountName ? ` · ${chat.accountName}` : ""}
                            </span>
                          </span>
                        </button>
                        <span className="folder-note-time">{foHistoryDate(chat.at)}</span>
                        <span className="folder-note-actions">
                          <button
                            type="button"
                            className="folder-note-menu"
                            aria-label={`${chat.pinned ? "Unpin" : "Pin"} ${title}`}
                            aria-pressed={chat.pinned}
                            disabled={busy === chat.id}
                            onClick={() => void pin(chat)}
                          >
                            <IconPin size={14} />
                          </button>
                        </span>
                      </div>
                    </li>
                  );
                })}
              </ul>
            </section>
          ))}
        </div>
      )}
    </section>
  );
}
