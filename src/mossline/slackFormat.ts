/**
 * Slack sends message text in its own markup ("mrkdwn"): links as
 * `<url|label>`, `*bold*`, `_italic_`, `~strike~`, `&amp;` entities, and
 * mentions as `<@U123>`. Messages posted through the API often arrive with
 * their line breaks flattened into runs of spaces too. These turn that into
 * the markdown Clovy's chat renderer draws, so a thread reads the way it was
 * written.
 */

const ENTITIES: Record<string, string> = { "&amp;": "&", "&lt;": "<", "&gt;": ">" };

function decode(text: string) {
  return text.replace(/&(?:amp|lt|gt);/g, (entity) => ENTITIES[entity] ?? entity);
}

/** A bare link reads as its address without the scheme, shortened if long. */
export function linkLabel(url: string) {
  const short = url.replace(/^(?:https?:\/\/|mailto:)/, "").replace(/\/$/, "");
  return short.length > 48 ? `${short.slice(0, 47)}…` : short;
}

/** Slack's angle-bracket tokens: links, mentions, channels, broadcasts. */
function tokens(text: string, link: (url: string, label: string) => string) {
  return text.replace(/<([^<>\s][^<>]*)>/g, (whole, inner: string) => {
    const bar = inner.indexOf("|");
    const target = bar >= 0 ? inner.slice(0, bar) : inner;
    const label = bar >= 0 ? inner.slice(bar + 1) : undefined;
    if (/^(?:https?:\/\/|mailto:)/.test(target)) {
      const text = decode(label?.trim() || "");
      return link(target, !text || text === target ? linkLabel(target) : text);
    }
    if (target.startsWith("@")) return `@${label?.trim() || "someone"}`;
    if (target.startsWith("#")) return `#${label?.trim() || "channel"}`;
    if (target.startsWith("!")) return `@${(label || target.slice(1)).split("^")[0]}`;
    return whole;
  });
}

/** Run a text transform only outside fenced code blocks and inline code spans. */
function transformOutsideCode(text: string, fn: (segment: string) => string) {
  const parts = text.split(/(```[\s\S]*?```|`[^`\n]+`)/g);
  return parts.map((part, index) => (index % 2 === 1 ? part : fn(part))).join("");
}

/** Plain text for one-line places like the thread list: links become their labels. */
export function slackPlain(text: string) {
  return decode(tokens(text, (_, label) => label))
    .replace(/\s+/g, " ")
    .trim();
}

/** A thread's latest line for the list: plain words, emphasis marks dropped. */
export function slackPreview(text: string) {
  return slackPlain(
    text.replace(/(^|[^\w*_~])([*_~])(?=\S)([^*_~\n]*?\S)\2(?=[^\w*_~]|$)/g, "$1$3"),
  );
}

function startOfDay(date: Date) {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
}

/**
 * When a thread last moved, from its Slack timestamp (seconds): the time today,
 * "Yesterday", the weekday within the week, then the date.
 */
export function slackRowTime(ts: string, now = new Date()) {
  const seconds = Number(ts);
  if (!/^\d+(?:\.\d+)?$/.test(ts) || !Number.isFinite(seconds)) return "";
  const date = new Date(seconds * 1000);
  const days = Math.round((startOfDay(now) - startOfDay(date)) / 86_400_000);
  if (days <= 0) return date.toLocaleTimeString("en-US", { hour: "numeric", minute: "2-digit" });
  if (days === 1) return "Yesterday";
  if (days < 7) return date.toLocaleDateString("en-US", { weekday: "short" });
  return date.toLocaleDateString("en-US", {
    month: "short",
    day: "numeric",
    ...(date.getFullYear() === now.getFullYear() ? {} : { year: "numeric" }),
  });
}

/**
 * Whether a thread paused for over an hour between two messages, so a long
 * Slack thread can show where one stretch of updates ends and the next begins.
 */
export function slackTimeBreak(previous: string, current: string) {
  const gap = Date.parse(current) - Date.parse(previous);
  return Number.isFinite(gap) && gap > 60 * 60 * 1000;
}

export function slackMarkdown(text: string) {
  const formatSegment = (segment: string) => {
    let out = tokens(
      segment,
      (url, label) => `[${label.replace(/[[\]]/g, "")}](${url.replace(/\)/g, "%29")})`,
    );
    out = decode(out);
    // Emphasis: Slack's *bold*, _italic_ and ~strike~, only where they hug words.
    const edge = "(^|[\\s(\"'“‘])";
    const end = "(?=$|[\\s.,!?;:)\"'”’])";
    out = out
      .replace(new RegExp(`${edge}\\*(?=\\S)([^*\\n]*?\\S)\\*${end}`, "gm"), "$1**$2**")
      .replace(new RegExp(`${edge}_(?=\\S)([^_\\n]*?\\S)_${end}`, "gm"), "$1*$2*")
      .replace(new RegExp(`${edge}~(?=\\S)([^~\\n]*?\\S)~${end}`, "gm"), "$1~~$2~~");
    // Line breaks that were flattened into runs of spaces: a list item starts
    // its own line, and a run after the end of a sentence starts a paragraph.
    out = out
      .replace(/[ \t]{2,}(?=(?:\d{1,2}[.)]|[•◦▪‣-])\s)/g, "\n")
      .replace(/([.!?:…)\]])[ \t]{2,}(?=\S)/g, "$1\n\n")
      .replace(/[ \t]{2,}/g, " ");
    // Slack bullets become list items, and a list sits on its own after a sentence.
    out = out
      .replace(/^[ \t]*[•◦▪‣][ \t]+/gm, "- ")
      .replace(/^[ \t]*(\d{1,2})\)[ \t]+/gm, "$1. ")
      .replace(/([^\n])\n((?:- |\d{1,2}\. ))/g, "$1\n\n$2")
      .replace(/^((?:- |\d{1,2}\. ).*)\n\n(?=(?:- |\d{1,2}\. ))/gm, "$1\n");
    return out;
  };
  return transformOutsideCode(text, formatSegment).trim();
}

/**
 * Bare addresses in a message become links that read as their short address,
 * the way Messages shows them. Markdown links and code are left alone: only an
 * address at the start of the text or after a space counts as bare.
 */
export function linkify(text: string) {
  return transformOutsideCode(text, (segment) =>
    segment.replace(/(^|\s)(https?:\/\/[^\s<>]+)/g, (_, before: string, found: string) => {
      const url = found.replace(/[.,!?;:'"”’)\]]+$/, "");
      const label = linkLabel(url).replace(/[[\]]/g, "");
      return `${before}[${label}](${url.replace(/\)/g, "%29")})${found.slice(url.length)}`;
    }),
  );
}
