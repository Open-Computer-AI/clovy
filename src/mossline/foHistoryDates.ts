import type { FoChat, FoChatKind } from "./model";

/** What each kind of Fo chat is called next to its title. */
export const foKindLabels: Record<FoChatKind, string> = {
  chat: "Fo chat",
  sms: "iMessage",
  email: "Email",
  call: "Call",
};

function startOfDay(date: Date) {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate());
}

/** Weeks start on Monday, as Fo's chat history counts them. */
function startOfWeek(date: Date) {
  const day = startOfDay(date);
  day.setDate(day.getDate() - ((day.getDay() + 6) % 7));
  return day;
}

function when(at?: string) {
  const time = at ? Date.parse(at) : Number.NaN;
  return Number.isFinite(time) ? new Date(time) : null;
}

function bucket(date: Date | null, now: Date) {
  if (!date) return "Earlier";
  const week = startOfWeek(now);
  const lastWeek = new Date(week);
  lastWeek.setDate(week.getDate() - 7);
  const month = new Date(now.getFullYear(), now.getMonth(), 1);
  const lastMonth = new Date(now.getFullYear(), now.getMonth() - 1, 1);
  if (date >= startOfDay(now)) return "Today";
  if (date >= week) return "This week";
  if (date >= lastWeek) return "Last week";
  if (date >= month) return "This month";
  if (date >= lastMonth) return "Last month";
  return date.toLocaleDateString("en-US", {
    month: "long",
    ...(date.getFullYear() === now.getFullYear() ? {} : { year: "numeric" }),
  });
}

/** Chats under Fo's date headings, newest first: Today, This week, … then by month. */
export function foHistoryGroups(chats: readonly FoChat[], now = new Date()) {
  const groups: { label: string; chats: FoChat[] }[] = [];
  const dated = [...chats].sort(
    (a, b) => (when(b.at)?.getTime() ?? -1) - (when(a.at)?.getTime() ?? -1),
  );
  for (const chat of dated) {
    const label = bucket(when(chat.at), now);
    const last = groups[groups.length - 1];
    if (last?.label === label) last.chats.push(chat);
    else groups.push({ label, chats: [chat] });
  }
  return groups;
}

/** "Dec 6", or "Oct 30, 2025" from another year. */
export function foHistoryDate(at: string | undefined, now = new Date()) {
  const date = when(at);
  if (!date) return "";
  return date.toLocaleDateString("en-US", {
    month: "short",
    day: "numeric",
    ...(date.getFullYear() === now.getFullYear() ? {} : { year: "numeric" }),
  });
}
