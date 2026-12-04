import { IconCall } from "central-icons/IconCall";
import { IconChatBubbles } from "central-icons/IconChatBubbles";
import { IconInfoSimple } from "central-icons/IconInfoSimple";
import { IconLightning } from "central-icons/IconLightning";
import { IconListBullets } from "central-icons/IconListBullets";
import { IconShieldCheck } from "central-icons/IconShieldCheck";
import { IconShieldCrossed } from "central-icons/IconShieldCrossed";
import type { ReactNode } from "react";
import { FileTypeIcon } from "../components/agent/FileTypeIcon";
import { MarkdownContent } from "../components/agent/MarkdownContent";
import type { AgentId, BotLink, Entry, Message, TranscriptEvent } from "./model";

/*
 * Grok's transcript holds more than chat bubbles: calls, automation changes,
 * notices, answered questions, approvals, files, and messages between bots.
 * Each one renders as Clovy's quiet meta row, the same one a tool run uses,
 * so it reads as part of the conversation without competing with it.
 */

type Glyph = typeof IconCall;

export type TranscriptItem =
  | { kind: "entry"; entry: Entry }
  | { kind: "bots"; id: string; messages: Message[] }
  | { kind: "automations"; id: string; messages: Message[] };

const isMessage = (entry: Entry | undefined): entry is Message => Boolean(entry && "text" in entry);
const botLink = (entry: Entry | undefined) =>
  isMessage(entry) && !entry.event ? (entry.from ?? entry.to) : undefined;
const isAutomation = (entry: Entry | undefined) =>
  isMessage(entry) && entry.event?.type === "automation";

/** Fold each run of bot-to-bot messages, and each run of automation changes, into one row. */
export function groupTranscript(entries: Entry[]): TranscriptItem[] {
  const items: TranscriptItem[] = [];
  for (const entry of entries) {
    const last = items.at(-1);
    if (botLink(entry) && isMessage(entry)) {
      if (last?.kind === "bots") last.messages.push(entry);
      else items.push({ kind: "bots", id: `bots-${entry.id}`, messages: [entry] });
    } else if (isAutomation(entry) && isMessage(entry)) {
      if (last?.kind === "automations") last.messages.push(entry);
      else items.push({ kind: "automations", id: `automations-${entry.id}`, messages: [entry] });
    } else {
      items.push({ kind: "entry", entry });
    }
  }
  // A lone automation change needs no fold.
  return items.map((item) =>
    item.kind === "automations" && item.messages.length === 1
      ? { kind: "entry", entry: item.messages[0] }
      : item,
  );
}

export function itemMessages(item: TranscriptItem): Entry[] {
  return item.kind === "entry" ? [item.entry] : item.messages;
}

function Turn({ children }: { children: ReactNode }) {
  return (
    <article className="agent-assistant-turn mossline-transcript-row">
      <div className="agent-assistant-turn-body">
        <div className="agent-tool-stack">{children}</div>
      </div>
    </article>
  );
}

function MetaIcon({ icon: Icon, expandable }: { icon: Glyph; expandable: boolean }) {
  return (
    <span className="agent-tool-icon">
      <Icon size={15} className="agent-tool-icon-glyph" />
      {expandable && (
        <>
          <span className="agent-tool-icon-expand">+</span>
          <span className="agent-tool-icon-minimize">−</span>
        </>
      )}
    </span>
  );
}

/** One meta line; with children it opens like a tool run's output. */
function MetaRow({
  icon,
  label,
  detail,
  children,
  wrap = false,
  tone,
}: {
  icon: Glyph;
  label: ReactNode;
  detail?: ReactNode;
  children?: ReactNode;
  wrap?: boolean;
  tone?: "done" | "declined";
}) {
  const summary = (expandable: boolean) => (
    <>
      <MetaIcon icon={icon} expandable={expandable} />
      <span className="agent-tool-name" data-wrap={wrap || undefined}>
        {label}
      </span>
      {detail && <span className="mossline-meta-detail">{detail}</span>}
    </>
  );
  if (!children)
    return (
      <div className="agent-tool-disclosure agent-tool-disclosure-static" data-tone={tone}>
        {summary(false)}
      </div>
    );
  return (
    <details className="agent-tool-disclosure" data-tone={tone}>
      <summary>{summary(true)}</summary>
      <div className="agent-tool-fold-body">{children}</div>
    </details>
  );
}

function clock(ms: number) {
  const seconds = Math.round(ms / 1000);
  const minutes = Math.floor(seconds / 60);
  return `${minutes}:${String(seconds % 60).padStart(2, "0")}`;
}

function Said({ who, text }: { who: string; text: string }) {
  return (
    <div className="mossline-said">
      <span className="mossline-said-who">{who}</span>
      <MarkdownContent markdown={text} repairProse />
    </div>
  );
}

function CallRow({
  event,
  name,
}: {
  event: Extract<TranscriptEvent, { type: "call" }>;
  name: string;
}) {
  const turns = event.turns.length;
  return (
    <MetaRow
      icon={IconCall}
      label={`Voice call · ${clock(event.durationMs)}`}
      detail={turns ? `${turns} ${turns === 1 ? "turn" : "turns"}` : "No one spoke"}
    >
      {turns
        ? event.turns.map((turn, index) => (
            <Said
              // Turns carry no ID, and a call's transcript never reorders.
              // biome-ignore lint/suspicious/noArrayIndexKey: see above.
              key={index}
              who={turn.speaker === "user" ? "You" : name}
              text={turn.text}
            />
          ))
        : undefined}
    </MetaRow>
  );
}

const declined = new Set(["denied", "declined", "rejected", "blocked"]);

/** A single transcript event as a meta row, or a file Grok sent as a file tile. */
export function TranscriptEventRow({ message, name }: { message: Message; name: string }) {
  const event = message.event;
  if (!event) return null;
  if (event.type === "file")
    return (
      <article className="agent-assistant-turn mossline-transcript-row">
        <div className="agent-assistant-turn-body">
          <div className="agent-user-attachments">
            <span className="agent-user-attachment mossline-transcript-file" title={event.name}>
              <span className="agent-attachment-file-icon" aria-hidden="true">
                <FileTypeIcon name={event.name} size={18} />
              </span>
              <span className="agent-user-attachment-name">{event.name}</span>
            </span>
          </div>
        </div>
      </article>
    );
  return (
    <Turn>
      {event.type === "call" ? (
        <CallRow event={event} name={name} />
      ) : event.type === "automation" ? (
        <MetaRow icon={IconLightning} label={`${event.action} automation ${event.name}`} />
      ) : event.type === "notice" ? (
        <MetaRow icon={IconInfoSimple} label={message.text} wrap />
      ) : event.type === "approval" ? (
        <MetaRow
          icon={declined.has(event.status ?? "") ? IconShieldCrossed : IconShieldCheck}
          tone={declined.has(event.status ?? "") ? "declined" : "done"}
          label={`${declined.has(event.status ?? "") ? "Declined" : "Approved"} · ${event.title}`}
          detail={event.target}
        />
      ) : (
        <MetaRow icon={IconListBullets} label={`${name} asked · ${event.prompt}`}>
          {event.options.length ? (
            <ul className="mossline-choice">
              {event.options.map((option) => (
                <li key={option}>{option}</li>
              ))}
            </ul>
          ) : undefined}
        </MetaRow>
      )}
    </Turn>
  );
}

export function AutomationRun({ messages }: { messages: Message[] }) {
  return (
    <Turn>
      <MetaRow icon={IconLightning} label={`${messages.length} automation changes`}>
        {messages.map((message) =>
          message.event?.type === "automation" ? (
            <MetaRow
              key={message.id}
              icon={IconLightning}
              label={`${message.event.action} automation ${message.event.name}`}
            />
          ) : null,
        )}
      </MetaRow>
    </Turn>
  );
}

function names(bots: BotLink[]) {
  if (bots.length === 1) return bots[0].name;
  if (bots.length === 2) return `${bots[0].name} and ${bots[1].name}`;
  return `${bots.length} bots`;
}

/** Grok's "2 messages with 2 bots": what Grok and the other bots said to each other. */
export function BotExchange({
  messages,
  avatar,
}: {
  messages: Message[];
  avatar: (id: AgentId) => ReactNode;
}) {
  const bots = [
    ...new Map(
      messages.flatMap((message) => {
        const bot = message.from ?? message.to;
        return bot ? [[bot.id, bot] as const] : [];
      }),
    ).values(),
  ];
  const only = messages.length === 1 ? messages[0] : undefined;
  const label = only
    ? `Message ${only.from ? "from" : "to"} ${(only.from ?? only.to)?.name}`
    : `${messages.length} messages with ${names(bots)}`;
  return (
    <Turn>
      <details className="agent-tool-disclosure mossline-bot-exchange">
        <summary>
          <MetaIcon icon={IconChatBubbles} expandable />
          <span className="mossline-bot-faces" aria-hidden="true">
            {bots.slice(0, 3).map((bot) => (
              <span key={bot.id}>{avatar(bot.id)}</span>
            ))}
          </span>
          <span className="agent-tool-name">{label}</span>
        </summary>
        <div className="agent-tool-fold-body">
          {messages.map((message) => (
            <Said
              key={message.id}
              who={message.from ? `From ${message.from.name}` : `To ${message.to?.name}`}
              text={message.displayText ?? message.text}
            />
          ))}
        </div>
      </details>
    </Turn>
  );
}
