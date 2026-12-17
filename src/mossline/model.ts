import type { AgentChatToolPart } from "../lib/agent-chat-runtime";
import type { AgentGroup } from "./groups";

export const agents = {
  instinct: { name: "Instinct", channel: "iMessage", delay: 3600 },
  fo: { name: "Fo", channel: "iMessage", delay: 14800 },
  boardy: { name: "Boardy", channel: "iMessage", delay: 4200 },
  dot: { name: "Dot", channel: "ChatGPT", delay: 4000 },
  grok: { name: "Grok Bot", channel: "Grok", delay: 4500 },
} as const;
export type BuiltinAgentId = keyof typeof agents;
export type DotAgentId = "dot" | `dot-${string}`;
export type FoChatId = `fo-${string}`;
export type AgentId = BuiltinAgentId | DotAgentId | `grok-${string}` | FoChatId;
export const agentIds = Object.keys(agents) as BuiltinAgentId[];
export type GrokBot = { id: "grok" | `grok-${string}`; name: string };
export type GrokAccountInfo = {
  id: string;
  label: string;
  ready: boolean;
  botsCount: number;
  canRemove: boolean;
};
/** How a Fo chat reached Fo: in Fo's app, by iMessage, by email or by phone. */
export type FoChatKind = "chat" | "sms" | "email" | "call";
/** One chat in your Fo account. Pinned chats come first. `at` is its last activity. */
export type FoChat = {
  id: FoChatId;
  name: string;
  pinned: boolean;
  kind?: FoChatKind;
  at?: string;
  accountId?: string;
  accountName?: string;
};
export type FoAccountInfo = {
  id: string;
  account: string;
  signedIn: boolean;
  chatCount?: number;
  canRemove?: boolean;
  error?: string;
};
/** Fo's apps list this many recent chats before "View all". */
export const FO_RECENTS = 3;

/** The Fo chats the sidebar lists: every pinned one, the newest others, and the open one. */
export function foSidebarChats(chats: readonly FoChat[], active?: AgentId): FoChat[] {
  const pinned = chats.filter((chat) => chat.pinned);
  const recent = chats.filter((chat) => !chat.pinned).slice(0, FO_RECENTS);
  const shown = [...pinned, ...recent];
  const open = chats.find((chat) => chat.id === active);
  return open && !shown.includes(open) ? [...shown, open] : shown;
}
/** How Fo reaches Clovy: your iMessage chat with Fo, or your Fo account. */
export type FoRoute = "imessage" | "account";
export type FoState = {
  route: FoRoute;
  signedIn: boolean;
  account: string;
  accounts?: FoAccountInfo[];
  chats: FoChat[];
  error?: string;
};
export type DotProfile = {
  name?: string;
  avatar?: string;
  activityKey?: string;
  accountLabel?: string;
  appearance?: Record<string, unknown>;
};

export function isBuiltinAgent(id: AgentId): id is BuiltinAgentId {
  return Object.hasOwn(agents, id);
}

export function isGrok(id: AgentId) {
  return id === "grok" || id.startsWith("grok-");
}

export function isDot(id: AgentId): id is DotAgentId {
  return id === "dot" || id.startsWith("dot-");
}

export function isFoChat(id: AgentId): id is FoChatId {
  return id.startsWith("fo-");
}

/** Fo shows as a group of your Fo chats once you use your Fo account. */
export function usingFoAccount(fo?: FoState) {
  return fo?.route === "account" && fo.signedIn;
}

export function agentInfo(
  id: AgentId,
  bots: readonly { id: AgentId; name: string }[],
  dot?: DotProfile,
) {
  if (isFoChat(id)) {
    const chat = bots.find((candidate) => candidate.id === id);
    return { ...agents.fo, channel: "Fo", name: chat?.name || "Fo chat" };
  }
  if (isDot(id)) {
    const name = dot?.name || "Dot";
    return { ...agents.dot, name: dot?.accountLabel ? `${name} · ${dot.accountLabel}` : name };
  }
  const bot = bots.find((candidate) => candidate.id === id);
  if (bot) return { ...agents.grok, name: bot.name };
  return isBuiltinAgent(id) ? agents[id] : agents.grok;
}

/**
 * The sidebar groups agents by family: the maker that runs them. A family
 * becomes a group only once it has two members; until then its one agent is
 * a plain row. Solo agents come first, then groups, each in a fixed order so
 * nothing moves when a message arrives.
 */
export type SidebarFamily = "fo" | "dot" | "grok";
export const familyLabels: Record<SidebarFamily, string> = { fo: "Fo", dot: "Dot", grok: "Grok" };
export type SidebarItem =
  | { kind: "agent"; id: AgentId }
  | { kind: "family"; family: SidebarFamily; ids: AgentId[] }
  | { kind: "group"; group: AgentGroup; ids: AgentId[] };

export function agentFamily(id: AgentId): SidebarFamily | undefined {
  return isFoChat(id) ? "fo" : isDot(id) ? "dot" : isGrok(id) ? "grok" : undefined;
}

/**
 * `always` names families that stay a group whatever their size, first among
 * the groups: Fo's group holds "New chat" even before your first chat.
 *
 * Groups you made come before the service families, in your order, holding
 * the members that are here now; an agent in none of them falls through to
 * its service's family. A group whose members are all gone stays saved but
 * is not shown, so it returns with them.
 */
export function sidebarLayout(
  ids: AgentId[],
  always: SidebarFamily[] = [],
  groups: readonly AgentGroup[] = [],
): SidebarItem[] {
  const present = new Set(ids);
  const placed = new Set<AgentId>();
  const yours = groups.flatMap((group) => {
    const members = group.members.filter((id) => present.has(id) && !placed.has(id));
    for (const id of members) placed.add(id);
    // A group you just made is empty until you drag agents in; one whose
    // agents are all gone (signed out, removed) stays out of the way.
    const show = members.length > 0 || group.members.length === 0;
    return show ? [{ kind: "group" as const, group, ids: members }] : [];
  });
  const loose = ids.filter((id) => !placed.has(id));
  const families = new Map<SidebarFamily, AgentId[]>(always.map((family) => [family, []]));
  for (const id of loose) {
    const family = agentFamily(id);
    if (family) families.set(family, [...(families.get(family) ?? []), id]);
  }
  const isGroup = (family: SidebarFamily, members: AgentId[]) =>
    always.includes(family) || members.length > 1;
  const grouped = (id: AgentId) => {
    const family = agentFamily(id);
    return Boolean(family && isGroup(family, families.get(family) ?? []));
  };
  return [
    ...loose.filter((id) => !grouped(id)).map((id) => ({ kind: "agent" as const, id })),
    ...yours,
    ...[...families]
      .filter(([family, members]) => isGroup(family, members))
      .map(([family, members]) => ({ kind: "family" as const, family, ids: members })),
  ];
}

/** Big families start folded; you can open or fold any group and it stays that way. */
export const foldFrom = 5;

export const providers = {
  imessage: {
    label: "iMessage",
    agents: ["instinct", "fo", "boardy"],
    hint: "Choose the conversations you already use in Messages.",
  },
  dot: {
    label: "ChatGPT Dot",
    agents: ["dot"],
    hint: "Use the ChatGPT account that owns your primary Dot.",
  },
  grok: {
    label: "Grok Bot",
    agents: ["grok"],
    hint: "Reuse your existing Grok sign-in.",
  },
  fo: {
    label: "Fo",
    agents: ["fo"],
    hint: "Sign in with your Fo account, or use your iMessage chat with Fo.",
  },
} as const;
export type Provider = keyof typeof providers;

export type Message = {
  id: string;
  clientNonce?: string;
  text: string;
  displayText?: string;
  self: boolean;
  timestamp?: string | null;
  attachment?: boolean;
  attachmentName?: string;
  /** Every file on the message, when Grok reports more than one. */
  attachmentNames?: string[];
  /** Grok's ID for each of those files, in order, so Clovy can open them. */
  attachmentIds?: string[];
  /** Where the row sits in Grok's conversation, for loading what came before it. */
  seq?: string;
  /** Another bot that wrote this message, or that Grok wrote it to. */
  from?: BotLink;
  to?: BotLink;
  /** A Grok transcript row that is not a chat message. */
  event?: TranscriptEvent;
  /** Tapbacks on this message, one per person: the agent's first, then yours. */
  reactions?: Reaction[];
  /** The preview Messages saved for a link in this message. */
  link?: LinkPreview;
  /** Photos and files sent in Messages, drawn the way Messages draws them. */
  attachments?: SharedFile[];
  /** The message this one answers, when it was sent as an inline reply. */
  replyTo?: ReplyQuote;
};
export type ReplyQuote = { id: string; self: boolean; text: string };
export type Reaction = { emoji: string; self: boolean };
/** `image` and `icon` are attachment IDs of the pictures Messages saved for the link. */
export type LinkPreview = {
  url: string;
  title?: string;
  summary?: string;
  site?: string;
  image?: string;
  icon?: string;
};
export type SharedFile = { id: string; name: string; mime: string; size?: number };
export type BotLink = { id: AgentId; name: string };
export type TranscriptEvent =
  | {
      type: "call";
      durationMs: number;
      ending?: string;
      turns: { speaker: "user" | "assistant"; text: string }[];
    }
  | { type: "automation"; action: string; name: string }
  | { type: "notice" }
  /** A voice call with Dot, as the summary ChatGPT wrote of it. */
  | { type: "voice" }
  | { type: "approval"; title: string; target?: string; status?: string }
  | { type: "choice"; prompt: string; options: string[]; answer?: string }
  | { type: "file"; name: string }
  | ({ type: "ask" } & GrokAsk);
/** One question of a bot's question card. */
export type GrokQuestion = {
  prompt: string;
  options: { label: string; value: string }[];
  multiSelect: boolean;
  allowCustom: boolean;
};
/**
 * A card from Grok or Dot that is still waiting for you. Clovy answers
 * questions and approvals; the rest wait in the bot's own app. `skip` is
 * false when the question cannot be dismissed; an approval offers "always"
 * unless `always` is false, and "this session" only when `session` is true.
 */
export type GrokAsk =
  | ({ ask: "question"; steps?: GrokQuestion[]; skip?: boolean } & GrokQuestion)
  | { ask: "approval"; title: string; target?: string; always?: boolean; session?: boolean }
  | { ask: "owner"; text: string };
export type CardAction = "answer" | "dismiss" | "approve" | "session" | "always" | "deny";
/**
 * True for what the bot said back: its messages, the files it sends, and the
 * questions it waits on.
 * Calls, notices and other transcript rows never mark a chat unread or end
 * the wait for a reply.
 */
export function isReply(message: Message) {
  return (
    !message.self &&
    (!message.event || message.event.type === "file" || message.event.type === "ask")
  );
}
/**
 * How many replies came in after `read`, the last reply you saw. When `read` has
 * scrolled out of the loaded window, replies newer than it still count.
 */
/**
 * Inline replies whose quote is worth showing. A reply to the other side's
 * latest message right above it needs no quote, since that is what it reads
 * as anyway (Instinct answers most messages that way); one that reaches
 * further back, or answers its own side, shows what it is answering. A run of
 * messages answering the same one shows the quote once, on the first.
 */
export function quotedReplies(entries: Entry[]) {
  const quoted = new Set<string>();
  entries.forEach((entry, index) => {
    if (!("self" in entry) || !entry.replyTo) return;
    let other: Entry | undefined;
    let repeated = false;
    for (let back = index - 1; back >= 0; back -= 1) {
      const earlier = entries[back];
      if ("self" in earlier && earlier.self === entry.self) {
        repeated ||= earlier.replyTo?.id === entry.replyTo.id;
        continue;
      }
      other = earlier;
      break;
    }
    if (repeated) return;
    if (entry.replyTo.self === entry.self || other?.id !== entry.replyTo.id) quoted.add(entry.id);
  });
  return quoted;
}

export function unreadCount(entries: Entry[], read?: Pick<Message, "id" | "timestamp">) {
  if (!read) return 0;
  const replies = entries.filter(
    (entry): entry is Message =>
      !("activities" in entry) && !("approval" in entry) && isReply(entry),
  );
  const at = replies.findIndex((reply) => reply.id === read.id);
  if (at >= 0) return replies.length - at - 1;
  const since = Date.parse(read.timestamp ?? "");
  if (Number.isNaN(since)) return 0;
  return replies.filter((reply) => Date.parse(reply.timestamp ?? "") > since).length;
}
/**
 * Everything the agent has answered with: its replies, plus each reaction it
 * put on a message. A reaction is an answer too (👀 means it saw the message,
 * ✅ that it's done), so it also ends the wait for a reply.
 */
export function responses(messages: Message[]) {
  return messages.flatMap((message) => [
    ...(isReply(message) ? [message.id] : []),
    ...(message.reactions ?? [])
      .filter((reaction) => !reaction.self)
      .map((reaction) => `${message.id} ${reaction.emoji}`),
  ]);
}
export type Entry =
  | Message
  | { id: string; activities: AgentChatToolPart[] }
  | { id: string; approval: string };
export type Connection = {
  label: string;
  ready: boolean;
  detail?: string;
  canLink?: boolean;
  /** Messages history is closed to Clovy until Full Disk Access is allowed. */
  needsAccess?: boolean;
  feed?: boolean;
  older?: boolean;
  archiveKey?: string;
  dotProfile?: DotProfile;
  dotComputer?: boolean;
  dotLive?: boolean;
  /** A Dot account's number ("Account 2"); it keeps it when others sign in. */
  dotNumber?: number;
  /** A Dot account with a ChatGPT sign-in in the bridge, working or not. */
  canRemove?: boolean;
  attachmentLimit?: number;
  /** A Fo chat whose reply is still streaming in. */
  responding?: boolean;
};
export type Connections = Partial<Record<AgentId, Connection>>;
export function dotIds(connections: Connections) {
  const number = (id: string) =>
    connections[id as DotAgentId]?.dotNumber ?? Number.MAX_SAFE_INTEGER;
  const ids = Object.keys(connections)
    .filter((id): id is DotAgentId => id.startsWith("dot-"))
    .sort((a, b) => number(a) - number(b) || a.localeCompare(b));
  // The primary slot always comes back from Agent Hub. With no ChatGPT account
  // signed in to it (removed, or never used) it is only a placeholder, so it is
  // left out once another account has a Dot.
  const primary = connections.dot;
  const empty = primary?.label === "Sign in" && !primary.canRemove;
  return empty && ids.length ? ids : ["dot" as const, ...ids];
}
/** A sign-in has finished and Agent Hub is joining that account's Dot. */
export function linkingDot(connections: Connections) {
  return Object.entries(connections).some(
    ([id, connection]) => isDot(id as AgentId) && connection?.label === "Waiting for Dot",
  );
}

/** A Fo reply is streaming in: worth checking every second, like a Dot linking. */
export function foReplying(connections: Connections) {
  return Object.values(connections).some((connection) => connection?.responding);
}
export type GrokProfile = { shape?: string; color?: string };
/** The shapes and colors Grok's sidebar draws (same values as Agent Hub's grok_avatar.mjs). */
export const grokAvatarShapes = [
  "blob",
  "pebble",
  "squircle",
  "tablet",
  "wedge",
  "hex",
  "cloud",
  "teardrop",
] as const;
export const grokAvatarColors = {
  black: "#000",
  gray: "#777777",
  brown: "#936439",
  red: "#ff263c",
  orange: "#ff6700",
  yellow: "#ff9800",
  green: "#00c972",
  cyan: "#00bca6",
  blue: "#1084fe",
  violet: "#9159fe",
  magenta: "#ff309b",
} as const;
export type GrokAvatarColor = keyof typeof grokAvatarColors;
export type DotPresetCharacter = { id: string; title: string };
/** What the profile editor reads and writes for a Grok bot or a Dot. */
export type EditableProfile = {
  name: string;
  avatarShape?: string | null;
  avatarColor?: string | null;
  rendered?: boolean;
  character?: string | null;
  characters?: DotPresetCharacter[];
  kept?: boolean;
  locked?: boolean;
  appearance?: Record<string, unknown> | null;
  keptAppearance?: Record<string, unknown> | null;
};
export type GrokActivity = "idle" | "working" | "waiting";
export type GrokPresentation = { profile?: GrokProfile; activity?: GrokActivity | null };
export type GrokUpdate = {
  revision: number;
  reset?: boolean;
  bots?: Partial<Record<AgentId, GrokPresentation & { messages?: Message[] }>>;
};
export type ConversationSync = {
  messages?: Message[];
  error?: string;
};
export type InboxSync = Partial<Record<AgentId, ConversationSync>>;
export const syncLabels = {
  checking: "Checking connection…",
  setup: "Needs setup",
  syncing: "Syncing history…",
  paused: "Sync paused",
  ready: "Up to date",
} as const;
export type SyncPhase = keyof typeof syncLabels;

export function conversationPhase(
  connection?: Connection,
  sync?: ConversationSync,
  serviceError?: string,
): SyncPhase {
  if (serviceError) return "paused";
  if (!connection || ["Checking", "Starting", "Waiting for Dot"].includes(connection.label)) {
    return "checking";
  }
  if (!connection.ready) return "setup";
  if (sync?.error) return "paused";
  return sync?.messages ? "ready" : "syncing";
}

export type Mode = "sample" | "live";
export type Pending = {
  id: string;
  state: "sending" | "accepted" | "queued";
  since: number;
  known?: Set<string>;
};
export type Appearance = "system" | "light" | "dark";

const entries = (id: AgentId, lines: [boolean, string][]) =>
  lines.map(
    ([self, text], index): Message => ({
      id: `${id}-${index}`,
      self,
      text,
      timestamp: new Date(Date.now() - (17 - index * 2) * 60000).toISOString(),
    }),
  );

function action(index: number, name: string, text: string): AgentChatToolPart {
  return { id: `dot-action-${index}`, name, text, status: "complete", type: "tool" };
}

export const sampleThreads: Record<BuiltinAgentId, Entry[]> = {
  instinct: entries("instinct", [
    [true, "Can you help me get tomorrow into a shape I can actually follow?"],
    [
      false,
      "Start with the proposal review. Send the scope note right after, and leave a short block for the handoff. The research notes can wait until Friday.",
    ],
    [true, "Perfect. Could you make that a checklist?"],
    [
      false,
      "• Review the proposal before 10\n• Send the scope note after the review\n• Keep 30 minutes open for the handoff",
    ],
  ]),
  fo: entries("fo", [
    [true, "Help me follow up after yesterday’s meeting. Two lines, friendly."],
    [
      false,
      "Really enjoyed talking yesterday. I’ll send a cleaner version of the scope tomorrow so we can pick it up from there.",
    ],
  ]),
  boardy: entries("boardy", [
    [true, "What should I include when I ask for an intro?"],
    [false, "Give me the kind of person you want to meet and one clear reason to connect."],
  ]),
  dot: (() => {
    const [request, reply] = entries("dot", [
      [true, "Pull my notes together for tomorrow’s review."],
      [
        false,
        "Start with the scope decision, then confirm who owns the pilot and what date works. I put the open questions under the agenda.",
      ],
    ]);
    return [
      request,
      {
        id: "dot-fixture-activities",
        activities: [
          action(
            1,
            "Read review notes",
            "Collected the decisions and open questions from the sample notes.",
          ),
          action(2, "Group decisions", "Sorted decisions by owner."),
          action(3, "Draft agenda", "Put the scope decision first."),
          action(4, "Check open questions", "One question still needs a date."),
        ],
      },
      reply,
    ];
  })(),
  grok: [
    ...entries("grok", [
      [true, "Give me the short version of launch prep."],
      [false, "The checklist is ready. The release note is drafted. The demo needs one last pass."],
    ]),
    { id: "grok-preview-approval", approval: "Review the draft before the agent shares it." },
  ],
};

export const sampleReplies: Record<BuiltinAgentId, string> = {
  instinct:
    "Keep the first block for the proposal and put the handoff straight after lunch. That leaves the rest of the day flexible.",
  fo: "I’d send: “Really enjoyed the conversation. I’ll send the revised scope tomorrow, and we can take it from there once you’ve had a look.”",
  boardy:
    "A sentence about what you’re working on and why you want to meet them is enough to get started.",
  dot: "Keep the review to three points: what we decided, what needs an owner, and what we can test this week.",
  grok: "The draft is ready for review. Open the checklist first and confirm the demo before sharing it.",
};

export function localValue<T>(key: string, fallback: T): T {
  try {
    const value = localStorage.getItem(`mossline:${key}`);
    return value === null ? fallback : (JSON.parse(value) as T);
  } catch {
    return fallback;
  }
}

export function saveValue<T>(key: string, value: T) {
  try {
    localStorage.setItem(`mossline:${key}`, JSON.stringify(value));
  } catch {
    /* Preferences are optional. */
  }
}

/** One thread entry with its search text read and lowered once. */
export type IndexedEntry = {
  entry: Entry;
  /** Text the Messages results search and snippet: displayText ?? text, or approval. */
  messageText: string;
  messageLower: string;
  /** Text the agent filter searches: raw text only, never displayText. */
  agentLower: string;
};

/**
 * Read and lowercase each entry's search text once, so searching on every
 * keystroke reuses these strings instead of re-lowering every message in
 * every thread for every character typed.
 */
export function indexThread(thread: readonly Entry[]): IndexedEntry[] {
  return thread.map((entry) => {
    const messageText =
      "text" in entry
        ? (entry.displayText ?? entry.text)
        : "approval" in entry
          ? entry.approval
          : "";
    return {
      entry,
      messageText,
      messageLower: messageText.toLowerCase(),
      agentLower: "text" in entry ? entry.text.toLowerCase() : "",
    };
  });
}

/** Whether any indexed entry's raw text contains the lowered needle. */
export function threadMatchesNeedle(thread: readonly IndexedEntry[], needle: string) {
  return thread.some((indexed) => indexed.agentLower.includes(needle));
}

export function matchesAgent(
  id: AgentId,
  query: string,
  thread: Entry[],
  bots: readonly { id: AgentId; name: string }[] = [],
  dot?: DotProfile,
) {
  const needle = query.trim().toLowerCase();
  const { name, channel } = agentInfo(id, bots, dot);
  return (
    !needle ||
    `${name} ${channel}`.toLowerCase().includes(needle) ||
    threadMatchesNeedle(indexThread(thread), needle)
  );
}

export function waitMotion(id: string, elapsed: number) {
  if (elapsed < 700) return undefined;
  if (elapsed >= 35000) return "breathing";
  const variants = ["working", "solving", "breathing"];
  const seed = Array.from(id).reduce((value, char) => (value * 31 + char.charCodeAt(0)) >>> 0, 0);
  return variants[((seed % variants.length) + (elapsed >= 12000 ? 1 : 0)) % variants.length];
}

/**
 * Whether older messages went in above what was on screen, so the chat should
 * hold your place. Usually they land before the first message; in a Slack
 * thread the first message stays first and older replies land just under it,
 * so a longer chat with the same newest message counts too.
 */
export function olderInserted(
  previous: { first?: string; last?: string; count: number } | undefined,
  ids: readonly string[],
) {
  if (!previous || !ids.length) return false;
  if (previous.first !== undefined && previous.first !== ids[0] && ids.includes(previous.first))
    return true;
  return previous.last !== undefined && ids.at(-1) === previous.last && ids.length > previous.count;
}
