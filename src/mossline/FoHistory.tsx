import { IconBubble2 } from "central-icons/IconBubble2";
import { IconCall } from "central-icons/IconCall";
import { IconEmail1 } from "central-icons/IconEmail1";
import { IconImessage } from "central-icons/IconImessage";
import { IconMagnifyingGlass } from "central-icons/IconMagnifyingGlass";
import { IconPin } from "central-icons/IconPin";
import { useCallback, useEffect, useMemo, useState } from "react";
import { Spinner } from "../components/ui/Spinner";
import { foHistoryDate, foHistoryGroups, foKindLabels } from "./foHistoryDates";
import type { FoChat, FoChatId, FoChatKind } from "./model";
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
}: {
  open: (id: FoChatId) => void;
  /** A pin changed: the sidebar should look again. */
  changed: () => void;
}) {
  const [chats, setChats] = useState<FoChat[] | null>(null);
  const [error, setError] = useState("");
  const [query, setQuery] = useState("");
  const [busy, setBusy] = useState<FoChatId | null>(null);

  const load = useCallback(async () => {
    setError("");
    try {
      setChats((await inboxRequest<{ chats: FoChat[] }>("/api/fo/history")).chats);
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "Could not load your Fo chats.");
    }
  }, []);
  useEffect(() => {
    void load();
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

  const needle = query.trim().toLowerCase();
  const groups = useMemo(
    () =>
      foHistoryGroups(
        (chats ?? []).filter((chat) => !needle || chat.name.toLowerCase().includes(needle)),
      ),
    [chats, needle],
  );

  return (
    <section className="all-notes-workspace mossline-fo-history" aria-label="Fo chat history">
      <header className="folders-header">
        <div className="folders-heading">
          <h1>Chat history</h1>
        </div>
      </header>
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
            <button type="button" className="primary-action" onClick={() => void load()}>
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
                  const Icon = kindIcons[kind];
                  return (
                    <li key={chat.id}>
                      <div className="folder-note-row all-notes-row" data-has-actions="true">
                        <button
                          type="button"
                          className="folder-note-main"
                          onClick={() => open(chat.id)}
                        >
                          <span className="folder-note-icon" aria-hidden>
                            <Icon size={15} />
                          </span>
                          <span className="folder-note-body">
                            <span className="folder-note-title">
                              {chat.name}
                              {chat.pinned && (
                                <IconPin
                                  size={12}
                                  className="mossline-fo-history-pinned"
                                  aria-label="Pinned"
                                />
                              )}
                            </span>
                            <span className="folder-note-subtitle">{foKindLabels[kind]}</span>
                          </span>
                        </button>
                        <span className="folder-note-time">{foHistoryDate(chat.at)}</span>
                        <span className="folder-note-actions">
                          <button
                            type="button"
                            className="folder-note-menu"
                            aria-label={`${chat.pinned ? "Unpin" : "Pin"} ${chat.name}`}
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
