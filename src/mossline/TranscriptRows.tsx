import { IconCall } from "central-icons/IconCall";
import { IconChatBubbles } from "central-icons/IconChatBubbles";
import { IconInfoSimple } from "central-icons/IconInfoSimple";
import { IconLightning } from "central-icons/IconLightning";
import { IconListBullets } from "central-icons/IconListBullets";
import { IconShieldCheck } from "central-icons/IconShieldCheck";
import { IconShieldCrossed } from "central-icons/IconShieldCrossed";
import { type ReactNode, useState } from "react";
import { ResolvedActionRow } from "../components/agent/chat-turns/ActionCardPrimitives";
import { ApprovalPart } from "../components/agent/chat-turns/AgentActionCards";
import { FileTypeIcon } from "../components/agent/FileTypeIcon";
import { MarkdownContent } from "../components/agent/MarkdownContent";
import type { AgentApprovalChoice, AgentChatPart } from "../lib/agent-chat-runtime";
import type {
  AgentId,
  BotLink,
  CardAction,
  Entry,
  GrokAsk,
  Message,
  Reaction,
  TranscriptEvent,
} from "./model";

/*
 * Grok's transcript holds more than chat bubbles: calls, automation changes,
 * notices, answered questions, approvals, files, and messages between bots.
 * Each one renders as Clovy's quiet meta row, the same one a tool run uses,
 * so it reads as part of the conversation without competing with it.
 */

type Glyph = typeof IconCall;

/** What Clovy may do with a live Grok bot's or Dot's open cards and files. */
export type GrokActions = {
  answer: (entryId: string, action: CardAction, value?: string) => Promise<void>;
  openFile: (entryId: string) => Promise<unknown>;
};

const failure = (error: unknown, fallback: string) =>
  error instanceof Error && error.message ? error.message : fallback;

export type TranscriptItem =
  | { kind: "entry"; entry: Entry }
  | { kind: "bots"; id: string; messages: Message[] }
  | { kind: "automations"; id: string; messages: Message[] }
  | { kind: "voices"; id: string; messages: Message[] };

const isMessage = (entry: Entry | undefined): entry is Message => Boolean(entry && "text" in entry);
const botLink = (entry: Entry | undefined) =>
  isMessage(entry) && !entry.event ? (entry.from ?? entry.to) : undefined;
const isAutomation = (entry: Entry | undefined) =>
  isMessage(entry) && entry.event?.type === "automation";
const isVoice = (entry: Entry | undefined) => isMessage(entry) && entry.event?.type === "voice";

/** Fold each run of bot-to-bot messages, automation changes, or voice calls into one row. */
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
    } else if (isVoice(entry) && isMessage(entry)) {
      if (last?.kind === "voices") last.messages.push(entry);
      else items.push({ kind: "voices", id: `voices-${entry.id}`, messages: [entry] });
    } else {
      items.push({ kind: "entry", entry });
    }
  }
  // A lone automation change or call needs no fold.
  return items.map((item) =>
    (item.kind === "automations" || item.kind === "voices") && item.messages.length === 1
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
const approved = new Set(["approved", "accepted", "accept", "allowed", "completed", "done"]);

/** How a past approval ended. One without a status is one Grok approved. */
function outcome(status?: string) {
  if (declined.has(status ?? ""))
    return { label: "Declined", icon: IconShieldCrossed, tone: "declined" } as const;
  if (!status || approved.has(status))
    return { label: "Approved", icon: IconShieldCheck, tone: "done" } as const;
  return {
    // ChatGPT marks a confirmation "resolved" once answered, without saying how.
    label: status === "pending" ? "Waiting" : status === "resolved" ? "Answered" : "Closed",
    icon: IconShieldCheck,
    tone: undefined,
  };
}

/** A file the bot posted: Clovy's attachment tile, which opens it when it can. */
function BotFile({
  entryId,
  name,
  open,
}: {
  entryId: string;
  name: string;
  open?: GrokActions["openFile"];
}) {
  const [opening, setOpening] = useState(false);
  const [error, setError] = useState<string>();
  const content = (
    <>
      <span className="agent-attachment-file-icon" aria-hidden="true">
        <FileTypeIcon name={name} size={18} />
      </span>
      <span className="agent-user-attachment-name">{name}</span>
    </>
  );
  return (
    <article className="agent-assistant-turn mossline-transcript-row">
      <div className="agent-assistant-turn-body">
        <div className="agent-user-attachments">
          {open ? (
            <button
              type="button"
              className="agent-user-attachment mossline-transcript-file"
              title={name}
              aria-label={`Open ${name}`}
              aria-busy={opening || undefined}
              disabled={opening}
              onClick={() => {
                setOpening(true);
                setError(undefined);
                open(entryId)
                  .catch((reason) => setError(failure(reason, `${name} did not open.`)))
                  .finally(() => setOpening(false));
              }}
            >
              {content}
            </button>
          ) : (
            <span className="agent-user-attachment mossline-transcript-file" title={name}>
              {content}
            </span>
          )}
        </div>
        {error && (
          <p className="mossline-ask-error" role="alert">
            {error}
          </p>
        )}
      </div>
    </article>
  );
}

type Question = Extract<GrokAsk, { ask: "question" }>;
type Picked = { values: string[]; labels: string[] } | null;

/**
 * Grok's question widget in Clovy's clarify card. A stepped widget walks its
 * questions one at a time and sends every answer together; a plain question
 * is the one-step case. A single choice moves on at once, a multi-select
 * question toggles choices first.
 */
function QuestionCard({
  ask,
  name,
  answer,
}: {
  ask: Question;
  name: string;
  answer: (action: CardAction, value?: string) => Promise<void>;
}) {
  const steps = ask.steps?.length ? ask.steps : [ask];
  const stepped = steps.length > 1;
  const [rawIndex, setIndex] = useState(0);
  const index = Math.min(rawIndex, steps.length - 1);
  const [answers, setAnswers] = useState<Picked[]>([]);
  const step = steps[index];
  const [typing, setTyping] = useState(!step.options.length && step.allowCustom);
  const [draft, setDraft] = useState("");
  const [picked, setPicked] = useState<string[]>([]);
  const [sending, setSending] = useState(false);
  const [sent, setSent] = useState<Picked[]>();
  const [error, setError] = useState<string>();
  const last = index === steps.length - 1;

  function go(to: number, all: Picked[]) {
    const clamped = Math.max(0, Math.min(to, steps.length - 1));
    const next = steps[clamped];
    const saved = all[clamped];
    const matching =
      saved?.values.filter((value) => next.options.some((o) => o.value === value)) ?? [];
    const custom =
      saved && next.allowCustom
        ? (saved.values.find((value) => !next.options.some((o) => o.value === value)) ?? "")
        : "";
    setIndex(clamped);
    setPicked(matching);
    setDraft(custom);
    setTyping(Boolean(custom) || (!next.options.length && next.allowCustom));
  }

  function send(all: Picked[]) {
    const lines = steps.flatMap((question, at) => {
      const chosen = all[at];
      if (!chosen) return [];
      const value = chosen.values.join(", ");
      return [stepped ? `${question.prompt}\n${value}` : value];
    });
    setSending(true);
    setError(undefined);
    answer(lines.length ? "answer" : "dismiss", lines.length ? lines.join("\n\n") : undefined)
      .then(() => setSent(all))
      .catch((reason) => setError(failure(reason, `${name} did not get your answer. Try again.`)))
      .finally(() => setSending(false));
  }

  /** Keep this step's answer, then move on, or send them all after the last. */
  function choose(chosen: Picked) {
    const all = steps.map((_, at) => (at === index ? chosen : (answers[at] ?? null)));
    setAnswers(all);
    if (last) send(all);
    else go(index + 1, all);
  }

  const option = (value: string) => step.options.find((candidate) => candidate.value === value);

  if (sent) {
    const answered = sent.some(Boolean);
    return (
      <ResolvedActionRow label={answered ? "Answered" : "Skipped"} detail={ask.prompt}>
        {steps.map((question, at) => (
          // A card's questions never reorder.
          // biome-ignore lint/suspicious/noArrayIndexKey: see above.
          <div key={at}>
            <p>{question.prompt}</p>
            {sent[at] ? (
              <p className="agent-clarify-answer">{sent[at]?.labels.join(", ")}</p>
            ) : stepped ? (
              <p className="agent-clarify-answer">Skipped</p>
            ) : null}
          </div>
        ))}
      </ResolvedActionRow>
    );
  }

  const footer = (submit: ReactNode) => (
    <div>
      {index > 0 ? (
        <button
          type="button"
          className="btn btn-ghost mossline-ask-back"
          disabled={sending}
          onClick={() => go(index - 1, answers)}
        >
          Back
        </button>
      ) : null}
      {typing && step.options.length ? (
        <button
          type="button"
          className="btn btn-ghost"
          disabled={sending}
          onClick={() => {
            setDraft("");
            setTyping(false);
          }}
        >
          Choices
        </button>
      ) : null}
      {ask.skip === false ? null : (
        <button
          type="button"
          className="btn btn-ghost"
          disabled={sending}
          onClick={() => choose(null)}
        >
          Skip
        </button>
      )}
      {submit}
    </div>
  );
  const onward = sending ? "Sending" : last ? "Send" : "Next";

  return (
    <article className="agent-clarify-card mossline-ask" data-status="pending">
      <div>
        <div className="agent-tool-title mossline-ask-title">
          <span>{stepped ? ask.prompt : `${name} asks`}</span>
          {stepped ? (
            <span className="mossline-ask-progress">{`${index + 1} of ${steps.length}`}</span>
          ) : null}
        </div>
        <p className="agent-clarify-question">{step.prompt}</p>
        {!typing && step.options.length ? (
          <div className="agent-clarify-choices">
            {step.options.map((choice, at) => {
              const on = picked.includes(choice.value);
              return (
                <button
                  type="button"
                  key={choice.value}
                  disabled={sending}
                  aria-pressed={step.multiSelect ? on : undefined}
                  onClick={() =>
                    step.multiSelect
                      ? setPicked((all) =>
                          on
                            ? all.filter((value) => value !== choice.value)
                            : [...all, choice.value],
                        )
                      : choose({ values: [choice.value], labels: [choice.label] })
                  }
                >
                  <span>{step.multiSelect && on ? "✓" : at + 1}</span>
                  {choice.label}
                </button>
              );
            })}
            {step.allowCustom ? (
              <button type="button" disabled={sending} onClick={() => setTyping(true)}>
                <span>+</span>
                Other
              </button>
            ) : null}
          </div>
        ) : null}
        {typing ? (
          <form
            className="agent-clarify-form"
            onSubmit={(event) => {
              event.preventDefault();
              const text = draft.trim();
              if (text) choose({ values: [text], labels: [text] });
            }}
          >
            <textarea
              className="dialog-textarea agent-clarify-textarea"
              value={draft}
              disabled={sending}
              rows={3}
              placeholder="Type your answer"
              onChange={(event) => setDraft(event.currentTarget.value)}
            />
            {footer(
              <button
                type="submit"
                className="btn btn-secondary"
                disabled={sending || !draft.trim()}
              >
                {onward}
              </button>,
            )}
          </form>
        ) : (
          <div className="agent-clarify-form">
            {footer(
              step.multiSelect ? (
                <button
                  type="button"
                  className="btn btn-secondary"
                  disabled={sending || !picked.length}
                  onClick={() => {
                    const values = step.options
                      .map((choice) => choice.value)
                      .filter((value) => picked.includes(value));
                    choose({
                      values,
                      labels: values.map((value) => option(value)?.label ?? value),
                    });
                  }}
                >
                  {onward}
                </button>
              ) : null,
            )}
          </div>
        )}
        {error && (
          <p className="mossline-ask-error" role="alert">
            {error}
          </p>
        )}
      </div>
    </article>
  );
}

const verbs: Record<AgentApprovalChoice, CardAction> = {
  once: "approve",
  session: "session",
  always: "always",
  deny: "deny",
};

/** A bot asking to run something: Clovy's own approval card. */
function ApprovalCard({
  ask,
  id,
  name,
  answer,
}: {
  ask: Extract<GrokAsk, { ask: "approval" }>;
  id: string;
  name: string;
  answer: (action: CardAction) => Promise<void>;
}) {
  const [submitting, setSubmitting] = useState<AgentApprovalChoice>();
  const [choice, setChoice] = useState<AgentApprovalChoice>();
  const [error, setError] = useState<string>();
  const part: Extract<AgentChatPart, { type: "approval" }> = {
    type: "approval",
    id,
    runId: id,
    command: ask.target ?? "",
    description: ask.title,
    allowPermanent: ask.always !== false,
    allowSession: ask.session === true,
    choice,
    status: choice ? "resolved" : "pending",
  };
  return (
    <>
      <ApprovalPart
        part={part}
        submitting={submitting}
        explain={false}
        onApproval={(_, next) => {
          setSubmitting(next);
          setError(undefined);
          answer(verbs[next])
            .then(() => setChoice(next))
            .catch((reason) => setError(failure(reason, `${name} did not take that. Try again.`)))
            .finally(() => setSubmitting(undefined));
        }}
      />
      {error && (
        <p className="mossline-ask-error" role="alert">
          {error}
        </p>
      )}
    </>
  );
}

/** An open card: answered here when Clovy can, pointed at the bot's app when it can't. */
function AskCard({
  message,
  ask,
  name,
  actions,
}: {
  message: Message;
  ask: GrokAsk;
  name: string;
  actions?: GrokActions;
}) {
  const answer = (action: CardAction, value?: string) =>
    actions ? actions.answer(message.id, action, value) : Promise.resolve();
  if (!actions || ask.ask === "owner")
    return (
      <Turn>
        <MetaRow
          icon={IconListBullets}
          label={ask.ask === "owner" ? ask.text : ask.ask === "question" ? ask.prompt : ask.title}
          detail={ask.ask === "owner" ? undefined : `Answer in ${name}`}
          wrap
        />
      </Turn>
    );
  return (
    <article className="agent-assistant-turn mossline-transcript-row">
      <div className="agent-assistant-turn-body agent-assistant-turn-body-action-card">
        {ask.ask === "question" ? (
          <QuestionCard ask={ask} name={name} answer={answer} />
        ) : (
          <ApprovalCard ask={ask} id={message.id} name={name} answer={answer} />
        )}
      </div>
    </article>
  );
}

/** A single transcript event as a meta row, a live card, or a file Grok sent. */
export function TranscriptEventRow({
  message,
  name,
  actions,
}: {
  message: Message;
  name: string;
  actions?: GrokActions;
}) {
  const event = message.event;
  if (!event) return null;
  if (event.type === "file")
    return <BotFile entryId={message.id} name={event.name} open={actions?.openFile} />;
  if (event.type === "ask")
    return <AskCard message={message} ask={event} name={name} actions={actions} />;
  return (
    <Turn>
      {event.type === "call" ? (
        <CallRow event={event} name={name} />
      ) : event.type === "automation" ? (
        <MetaRow icon={IconLightning} label={`${event.action} automation ${event.name}`} />
      ) : event.type === "voice" ? (
        <VoiceRow message={message} />
      ) : event.type === "notice" ? (
        <MetaRow icon={IconInfoSimple} label={message.text} wrap />
      ) : event.type === "approval" ? (
        <MetaRow
          icon={outcome(event.status).icon}
          tone={outcome(event.status).tone}
          label={`${outcome(event.status).label} · ${event.title}`}
          detail={event.target}
        />
      ) : (
        <MetaRow
          icon={IconListBullets}
          label={`${name} asked · ${event.prompt}`}
          detail={event.answer ? `You chose ${event.answer}` : undefined}
        >
          {event.options.length ? (
            <ul className="mossline-choice">
              {event.options.map((option, idx) => (
                // biome-ignore lint/suspicious/noArrayIndexKey: static option labels may duplicate.
                <li key={`${option}-${idx}`}>{option}</li>
              ))}
            </ul>
          ) : undefined}
        </MetaRow>
      )}
    </Turn>
  );
}

/** A call with Dot: the start of ChatGPT's summary, opening to all of it. */
function VoiceRow({ message }: { message: Message }) {
  return (
    <MetaRow icon={IconCall} label="Voice call" detail={message.text.split("\n")[0]}>
      <MarkdownContent markdown={message.text} repairProse />
    </MetaRow>
  );
}

export function VoiceRun({ messages }: { messages: Message[] }) {
  return (
    <Turn>
      <MetaRow icon={IconCall} label={`${messages.length} voice calls`}>
        {messages.map((message) => (
          <VoiceRow key={message.id} message={message} />
        ))}
      </MetaRow>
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

/**
 * Tapbacks, the way Messages draws them: a small round bubble on the message's
 * top corner with a two-dot tail pointing back at it. On your messages they sit
 * at the top left; on the agent's, at the top right.
 */
export function Tapbacks({
  reactions,
  name,
  side,
  fresh = false,
}: {
  reactions: Reaction[];
  name: string;
  side: "user" | "agent";
  /** Put on while you watch, so it pops in; ones already there when the chat opened don't. */
  fresh?: boolean;
}) {
  const [popped] = useState(fresh);
  const label = reactions
    .map((reaction) => `${reaction.self ? "You" : name} reacted ${reaction.emoji}`)
    .join(", ");
  return (
    <span
      className="mossline-tapbacks"
      data-side={side}
      data-new={popped || undefined}
      role="img"
      aria-label={label}
      title={label}
    >
      {reactions.map((reaction, idx) => (
        <span
          // biome-ignore lint/suspicious/noArrayIndexKey: multiple reactions can share sender/emoji.
          key={`${reaction.self}-${reaction.emoji}-${idx}`}
          className="mossline-tapback"
          data-self={reaction.self || undefined}
          aria-hidden
        >
          {reaction.emoji}
        </span>
      ))}
    </span>
  );
}
