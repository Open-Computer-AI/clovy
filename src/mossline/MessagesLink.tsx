import { useEffect, useState } from "react";
import { agentInfo, type Connection } from "./model";
import { inboxRequest } from "./useInbox";

/**
 * Links an agent's existing iMessage chat. Reading Messages history needs Full
 * Disk Access first, so without it this explains that and opens the setting
 * instead of asking for a contact that could not be found yet. Shared by
 * Settings and onboarding.
 */
export function MessagesLink({
  agent,
  connection,
  recheck,
}: {
  agent: "fo" | "instinct" | "boardy";
  connection?: Connection;
  recheck: () => void;
}) {
  const [contact, setContact] = useState("");
  const [linking, setLinking] = useState(false);
  const [notice, setNotice] = useState("");
  const name = agentInfo(agent, []).name;
  const needsAccess = Boolean(connection?.needsAccess);

  // Full Disk Access has no prompt: people flip it in System Settings and come
  // back, so look again when Clovy regains focus.
  useEffect(() => {
    if (!needsAccess) return;
    window.addEventListener("focus", recheck);
    return () => window.removeEventListener("focus", recheck);
  }, [needsAccess, recheck]);

  if (!connection || connection.ready) return null;

  if (needsAccess) {
    return (
      <div className="mossline-messages-access">
        <p>Clovy needs Full Disk Access to read your Messages chats with {name}.</p>
        {connection.detail && (
          <p className="mossline-messages-access-detail">{connection.detail}</p>
        )}
        <div className="mossline-messages-access-actions">
          <button
            className="primary-action"
            type="button"
            onClick={async () => {
              setNotice("");
              try {
                await inboxRequest("/api/system/full-disk-access", {});
              } catch (error) {
                setNotice(
                  error instanceof Error ? error.message : "Could not open System Settings.",
                );
              }
            }}
          >
            Open System Settings
          </button>
          <button className="primary-action" type="button" onClick={recheck}>
            Check again
          </button>
        </div>
        {notice && <p role="status">{notice}</p>}
      </div>
    );
  }

  if (!connection.canLink) return null;
  return (
    <>
      <form
        className="mossline-contact"
        onSubmit={async (event) => {
          event.preventDefault();
          setLinking(true);
          setNotice("");
          try {
            await inboxRequest(`/api/target/${agent}`, { contact });
            setContact("");
            recheck();
          } catch (error) {
            setNotice(error instanceof Error ? error.message : "Could not find the chat.");
          } finally {
            setLinking(false);
          }
        }}
      >
        <label className="mossline-sr" htmlFor={`contact-${agent}`}>
          {name}’s iMessage contact
        </label>
        <input
          id={`contact-${agent}`}
          className="dialog-input"
          value={contact}
          onChange={(event) => setContact(event.currentTarget.value)}
          placeholder="Phone number or email"
          required
        />
        <button className="primary-action" type="submit" disabled={linking}>
          {linking ? "Linking…" : "Link chat"}
        </button>
      </form>
      {notice && <p role="status">{notice}</p>}
    </>
  );
}
