import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type Marker = { latest?: { id: string }; unread: boolean } | undefined;
type Markers = Partial<Record<string, Marker>>;

/**
 * Chats that got a new reply you haven't seen since the last check. A chat
 * seen for the first time is skipped, so opening Clovy never alerts on old
 * replies; a chat that was already unread alerts again only for a newer reply.
 */
export function freshReplies(before: Markers, after: Markers): string[] {
  return Object.entries(after).flatMap(([id, marker]) => {
    const previous = before[id];
    const latest = marker?.latest?.id;
    return previous && marker?.unread && latest && latest !== previous.latest?.id ? [id] : [];
  });
}

const PREVIEW = 120;

/** A reply as one short line for a notification. */
export function replyPreview(text: string): string {
  const line = text.replace(/\s+/g, " ").trim();
  if (!line) return "Sent an attachment";
  if (line.length <= PREVIEW) return line;
  const cut = line.slice(0, PREVIEW);
  const space = cut.lastIndexOf(" ");
  return `${(space > PREVIEW / 2 ? cut.slice(0, space) : cut).trimEnd()}…`;
}

/** Shows the unread total on the menu bar item and the Dock icon. */
export function showUnreadTotal(count: number) {
  if (isTauri()) void invoke("set_unread_count", { count }).catch(() => {});
}

/** Posts a system notification; clicking it opens Clovy on `agent`. */
export function notifyReply(agent: string, title: string, body: string) {
  if (isTauri()) void invoke("notify_reply", { agent, title, body }).catch(() => {});
}

/** Runs `handler` with the chat a clicked notification belongs to. */
export function onOpenAgent(handler: (agent: string) => void): () => void {
  if (!isTauri()) return () => {};
  const stop = listen<string>("clovy://open-agent", (event) => handler(event.payload));
  return () => void stop.then((unlisten) => unlisten());
}
