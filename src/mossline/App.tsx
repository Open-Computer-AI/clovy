import { isTauri } from "@tauri-apps/api/core";
import { IconArrowDown } from "central-icons/IconArrowDown";
import { IconArrowUp } from "central-icons/IconArrowUp";
import { IconCall } from "central-icons/IconCall";
import { IconCallCancel } from "central-icons/IconCallCancel";
import { IconChevronDownSmall } from "central-icons/IconChevronDownSmall";
import { IconChevronLeftSmall } from "central-icons/IconChevronLeftSmall";
import { IconCrossSmall } from "central-icons/IconCrossSmall";
import { IconGlobe } from "central-icons/IconGlobe";
import { IconSettingsGear4 } from "central-icons/IconSettingsGear4";
import { IconStudioDisplay } from "central-icons/IconStudioDisplay";
import {
  type CSSProperties,
  Fragment,
  type FormEvent,
  type PointerEvent,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { handleTitlebarPointerDown, SidebarToggleGlyph } from "../app/app-helpers";
import {
  SIDEBAR_COLLAPSE_WIDTH,
  SIDEBAR_DEFAULT_WIDTH,
  SIDEBAR_MIN_WIDTH,
  sidebarMaxWidth,
} from "../app/app-shell";
import { handleSidebarResizeStart } from "../app/sidebar-resize";
import { AgentThinking } from "../components/agent/AgentThinking";
import { AgentChatTurnRow } from "../components/agent/chat-turns/AgentChatTurnRow";
import { AgentAttachmentTile } from "../components/agent/composer/AgentAttachmentTile";
import {
  AgentComposerAttachButton,
  AgentComposerAttachFiles,
} from "../components/agent/composer/AgentComposerAttachmentControls";
import { ClovyWordmark } from "../components/brand/ClovyLogo";
import { CommandPrompt, SidebarSearch } from "../components/sidebar/SidebarSearch";
import { HoverTip } from "../components/ui/HoverTip";
import { Spinner } from "../components/ui/Spinner";
import type { AgentChatTurn } from "../lib/agent-chat-runtime";
import { clovyHomeDayKey, clovyHomeDayLabel } from "../lib/clovy-home";
import { isMacLikePlatform, isPrimaryShortcut } from "../lib/platform";
import { useDismiss } from "../lib/use-dismiss";
import { useScrollFade } from "../lib/use-scroll-fade";
import { AgentEditor, type EditorTarget } from "./AgentEditor";
import { BrowserResizeHandle } from "./BrowserResizeHandle";
import { CallPanel } from "./CallPanel";
import { MessageMedia, ReplyQuoteRow } from "./MessageMedia";
import { FACES, flyFamily } from "./familyMotion";
import { prefersReducedMotion, usePresence, VIEWER_MS } from "./motion";
import { DotComputer } from "./DotComputer";
import { GrokComputer } from "./GrokComputer";
import {
  stopGrokVoiceUnless,
  toggleGrokVoice,
  useGrokVoice,
  type VoiceStatus,
  voiceSupported,
} from "./grokVoice";
import {
  type AgentId,
  agentIds,
  agentInfo,
  type Appearance,
  type Connection,
  conversationPhase,
  dotIds,
  type DotProfile,
  type Entry,
  familyLabels,
  foldFrom,
  type GrokPresentation,
  isBuiltinAgent,
  isDot,
  isGrok,
  localValue,
  matchesAgent,
  type Pending,
  type Provider,
  providers,
  quotedReplies,
  saveValue,
  type SidebarFamily,
  sidebarLayout,
  syncLabels,
  type SyncPhase,
  unreadCount,
} from "./model";
import { Settings } from "./Settings";
import { SlackInbox } from "./SlackInbox";
import { linkify } from "./slackFormat";
import {
  AutomationRun,
  BotExchange,
  groupTranscript,
  itemMessages,
  TranscriptEventRow,
  type GrokActions,
  Tapbacks,
  VoiceRun,
} from "./TranscriptRows";
import { useInbox } from "./useInbox";
import { UnreadCount, unreadLabel } from "./UnreadCount";
import { useSlackInbox } from "./useSlackInbox";

type View = "settings" | "instinctSlack" | AgentId;

const grokActivityLabels = { idle: "Idle", working: "Working", waiting: "Waiting for input" };
const grokShapes = new Set([
  "blob",
  "sphere",
  "pebble",
  "squircle",
  "tablet",
  "wedge",
  "hex",
  "cloud",
  "teardrop",
]);

/** In sample mode, how many replies each unread sample chat shows. */
const sampleUnreadCounts: Partial<Record<AgentId, number>> = { fo: 3, dot: 1 };

function Avatar({
  id,
  dot,
  dotTyping,
  grok,
  animate = false,
}: {
  id: AgentId;
  dot?: DotProfile;
  dotTyping?: boolean;
  grok?: GrokPresentation;
  animate?: boolean;
}) {
  const profile = grok?.profile;
  if (isGrok(id) && profile?.shape && grokShapes.has(profile.shape) && profile.color) {
    return (
      <span
        className="mossline-avatar mossline-grok-avatar"
        data-shape={profile.shape}
        data-activity={grok?.activity ?? undefined}
        data-animate={animate || undefined}
        style={{ color: profile.color }}
        aria-hidden="true"
      >
        <i />
      </span>
    );
  }
  const fallback = `/agent-icons/${isGrok(id) ? "grok" : isDot(id) ? "dot" : id}.png`;
  const avatar = isDot(id) ? dot?.avatar : undefined;
  return (
    <img
      className={isDot(id) ? "mossline-avatar mossline-dot-avatar" : "mossline-avatar"}
      data-agent={id}
      src={avatar || fallback}
      data-responding={isDot(id) && dotTyping && animate ? true : undefined}
      onError={(event) => {
        if (event.currentTarget.getAttribute("src") === avatar) event.currentTarget.src = fallback;
      }}
      alt=""
      draggable={false}
    />
  );
}

const noSubmission = {};

/** Your sent message is matched by its text: its ID changes once the provider confirms it. */
function keyOf(entry: Entry) {
  return "self" in entry && entry.self && !entry.event ? `self:${entry.text}` : entry.id;
}

function toConversationTurn(
  entry: Exclude<Entry, { approval: string }>,
  id: AgentId,
): AgentChatTurn {
  if ("activities" in entry) {
    return {
      id: entry.id,
      createdAt: "",
      role: "assistant",
      status: "complete",
      parts: entry.activities,
    };
  }
  const text = entry.displayText ?? entry.text;
  const files = entry.attachmentNames ?? (entry.attachmentName ? [entry.attachmentName] : []);
  if (entry.self && files.length) {
    return {
      id: entry.id,
      createdAt: entry.timestamp ?? "",
      role: "user",
      status: "complete",
      parts: [
        ...(files.includes(text) ? [] : [{ type: "text" as const, text }]),
        ...files.map((name, index) => ({
          type: "attachment" as const,
          name,
          path: `${entry.id}:${index}`,
          kind: "file" as const,
        })),
      ],
    };
  }
  // Photos, files and link previews are drawn as themselves (MessageMedia), so
  // the placeholder and an address the preview card already shows step aside.
  const shown = Boolean(entry.link || entry.attachments?.length);
  const attachment =
    entry.attachment && !shown && text !== "Attachment in ChatGPT"
      ? isDot(id)
        ? "Attachment in ChatGPT"
        : "Attachment in Messages"
      : "";
  const imessage = (providers.imessage.agents as readonly string[]).includes(id);
  const words = entry.link && /^https?:\/\/\S+$/.test(text.trim()) ? "" : text;
  const body = [imessage ? linkify(words) : words, attachment].filter(Boolean).join("\n\n");
  return {
    id: entry.id,
    createdAt: entry.timestamp ?? "",
    role: entry.self ? "user" : "assistant",
    status: "complete",
    parts: body || !shown ? [{ type: "text", text: body }] : [],
  };
}

function Composer({
  name,
  value,
  setValue,
  submit,
  blocked,
  notice,
  mode,
  placeholder,
  attachment,
  attachmentLimit,
  attachmentHelp,
  setAttachment,
  voiceStatus,
}: {
  name: string;
  value: string;
  setValue: (text: string) => void;
  submit: (event: FormEvent) => void;
  blocked: boolean;
  notice?: string;
  mode: "sample" | "live";
  placeholder: string;
  attachment?: File;
  attachmentLimit?: number;
  attachmentHelp?: string;
  setAttachment: (file?: File) => void;
  voiceStatus?: VoiceStatus;
}) {
  const field = useRef<HTMLTextAreaElement>(null);
  const box = useRef<HTMLDivElement>(null);
  const picker = useRef<HTMLInputElement>(null);
  const [attachOpen, setAttachOpen] = useState(false);
  const [attachmentError, setAttachmentError] = useState("");
  const closeAttach = useCallback(() => setAttachOpen(false), []);
  const showAttach = Boolean(attachmentLimit || attachmentHelp);
  useDismiss(box, attachOpen, closeAttach);
  const measure = useCallback(() => {
    const input = field.current;
    const frame = box.current;
    if (!input || !frame) return;
    // Use the compact width to decide whether to wrap. Measuring the expanded
    // width would let the controls jump between rows near the wrap point.
    frame.removeAttribute("data-multiline");
    input.style.height = "auto";
    const style = getComputedStyle(input);
    const padding =
      (Number.parseFloat(style.paddingTop) || 0) + (Number.parseFloat(style.paddingBottom) || 0);
    const singleLine = Math.ceil(
      Math.max(
        Number.parseFloat(style.minHeight) || 0,
        (Number.parseFloat(style.lineHeight) || 20) + padding,
      ),
    );
    frame.toggleAttribute("data-multiline", input.scrollHeight > singleLine + 1);
    input.style.height = `${input.scrollHeight}px`;
  }, []);
  // biome-ignore lint/correctness/useExhaustiveDependencies: Measure the DOM after React updates the draft.
  useLayoutEffect(() => {
    measure();
  }, [measure, value, showAttach]);
  useLayoutEffect(() => {
    const frame = box.current;
    if (!frame || typeof ResizeObserver === "undefined") return;
    let width = frame.clientWidth;
    const observer = new ResizeObserver(() => {
      if (frame.clientWidth === width) return;
      width = frame.clientWidth;
      measure();
    });
    observer.observe(frame);
    return () => observer.disconnect();
  }, [measure]);
  return (
    <form
      className="agent-composer mossline-compose"
      onSubmit={(event) => {
        closeAttach();
        setAttachmentError("");
        submit(event);
      }}
    >
      {(attachmentError || notice) && (
        <div className="agent-composer-notice" role="status">
          {attachmentError || notice}
        </div>
      )}
      <div
        className="agent-composer-box mossline-compose-box"
        data-attachments={showAttach || undefined}
        data-stacked={attachment ? "true" : undefined}
        ref={box}
      >
        {attachment && (
          <div className="agent-composer-attachments">
            <AgentAttachmentTile
              name={attachment.name}
              onRemove={() => {
                setAttachmentError("");
                setAttachment();
              }}
            />
          </div>
        )}
        {showAttach && (
          <AgentComposerAttachButton
            label="Add attachments"
            open={attachOpen}
            onClick={() => setAttachOpen((open) => !open)}
          />
        )}
        <div className="agent-composer-editor-root">
          <label className="mossline-sr" htmlFor="mossline-draft">
            Message {name}
          </label>
          <textarea
            ref={field}
            id="mossline-draft"
            className="agent-composer-editor"
            value={value}
            rows={1}
            maxLength={10000}
            placeholder={placeholder}
            onChange={(event) => setValue(event.currentTarget.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) {
                event.preventDefault();
                event.currentTarget.form?.requestSubmit();
              }
            }}
          />
        </div>
        <div className="agent-composer-actions">
          <button
            type="submit"
            className="agent-composer-send"
            disabled={blocked || (!value.trim() && !attachment)}
            aria-label="Send message"
          >
            <IconArrowUp size={18} />
          </button>
        </div>
        {showAttach && attachOpen && (
          <div
            className="agent-attach-menu mossline-attach-menu"
            role="menu"
            aria-label="Add attachments"
          >
            <AgentComposerAttachFiles
              disabled={!attachmentLimit}
              onClick={() => {
                closeAttach();
                picker.current?.click();
              }}
            />
            {attachmentHelp && (
              <p className="mossline-attach-help" role="note">
                {attachmentHelp}
              </p>
            )}
          </div>
        )}
      </div>
      {attachmentLimit && (
        <input
          ref={picker}
          type="file"
          aria-label="Choose an attachment"
          hidden
          onChange={(event) => {
            const input = event.currentTarget;
            const file = input.files?.[0];
            input.value = "";
            if (!file) return;
            if (!file.size || file.size > attachmentLimit) {
              setAttachmentError(
                `Choose a non-empty file up to ${attachmentLimit / (1024 * 1024)} MiB.`,
              );
              return;
            }
            setAttachmentError("");
            setAttachment(file);
            field.current?.focus();
          }}
        />
      )}
      {voiceStatus && voiceStatus !== "idle" && voiceStatus !== "error" ? (
        <p className="mossline-compose-caption" role="status">
          {voiceStatus === "connecting"
            ? `Calling ${name}…`
            : voiceStatus === "listening"
              ? `On a call with ${name} · listening`
              : `On a call with ${name} · speaking`}
        </p>
      ) : (
        mode === "sample" && <p className="mossline-compose-caption">Sample replies</p>
      )}
    </form>
  );
}

function Thread({
  id,
  name,
  entries,
  pending,
  animate,
  connection,
  grok,
  connect,
  phase,
  olderDot,
  syncError,
  retry,
  bots,
  actions,
}: {
  id: AgentId;
  name: string;
  entries: Entry[];
  bots?: Partial<Record<AgentId, GrokPresentation>>;
  /** A live Grok bot's cards and files, when Clovy may act on them. */
  actions?: GrokActions;
  pending?: Pending;
  animate: boolean;
  connection?: Connection;
  grok?: GrokPresentation;
  connect: () => void;
  phase: SyncPhase;
  olderDot?: {
    loading: boolean;
    exhausted: boolean;
    count: number;
    error?: string;
    load: () => void;
  };
  syncError?: string;
  retry: () => void;
}) {
  const scroll = useRef<HTMLDivElement>(null);
  const fade = useScrollFade(scroll);
  const [unseen, setUnseen] = useState(false);
  const items = useMemo(() => groupTranscript(entries), [entries]);
  const quoted = useMemo(() => quotedReplies(entries), [entries]);
  const loaded = useMemo(() => new Set(entries.map((entry) => entry.id)), [entries]);
  /** Bring a message into view and flash it, for a reply's quote. */
  const jumpTo = (id: string) => {
    const row = scroll.current?.querySelector(`[data-entry="${CSS.escape(id)}"]`);
    if (!(row instanceof HTMLElement)) return;
    row.scrollIntoView({ block: "center", behavior: prefersReducedMotion() ? "auto" : "smooth" });
    row.removeAttribute("data-flash");
    void row.offsetWidth;
    row.setAttribute("data-flash", "");
    window.setTimeout(() => row.removeAttribute("data-flash"), 1600);
  };
  const [fileError, setFileError] = useState<{ id: string; text: string }>();
  const botAvatar = useCallback((bot: AgentId) => <Avatar id={bot} grok={bots?.[bot]} />, [bots]);
  const follow = useRef(true);
  follow.current = !fade.bottom;
  useLayoutEffect(() => {
    const viewport = scroll.current;
    if (!viewport || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      if (follow.current) viewport.scrollTop = viewport.scrollHeight;
    });
    observer.observe(viewport);
    if (viewport.firstElementChild) observer.observe(viewport.firstElementChild);
    return () => observer.disconnect();
  }, []);
  // What the thread held last render, to tell messages that just came in (they
  // ease in) from older pages loaded above (which must not move your place).
  const seen = useRef<{ keys: Set<string>; first?: string; last?: string; height: number }>();
  const entryItems = useMemo(
    () => items.flatMap((item) => (item.kind === "entry" ? [item.entry] : [])),
    [items],
  );
  const lastSeen = seen.current?.last;
  const lastSeenAt = lastSeen ? entryItems.findIndex((entry) => entry.id === lastSeen) : -1;
  // Once a message is marked as arrived it stays marked, so a re-render
  // mid-animation cannot cut its ease-in short.
  const arrived = useRef(new Set<string>()).current;
  const fresh = new Set(
    seen.current && lastSeenAt >= 0
      ? entryItems
          .slice(lastSeenAt + 1)
          .filter((entry) => !seen.current?.keys.has(keyOf(entry)))
          .map((entry) => entry.id)
      : [],
  );
  for (const id of fresh) arrived.add(id);
  useLayoutEffect(() => {
    const viewport = scroll.current;
    const previous = seen.current;
    seen.current = {
      keys: new Set(entryItems.map(keyOf)),
      first: entryItems[0]?.id,
      last: entryItems.at(-1)?.id,
      height: viewport?.scrollHeight ?? 0,
    };
    if (!items.length && !pending?.id) return;
    if (!viewport) return;
    const prepended =
      previous?.first !== undefined &&
      previous.first !== entryItems[0]?.id &&
      entryItems.some((entry) => entry.id === previous.first) &&
      previous.last === entryItems.at(-1)?.id;
    if (prepended) {
      // Older messages went in above: hold what you were reading in place.
      viewport.scrollTop += viewport.scrollHeight - previous.height;
      return;
    }
    if (follow.current) viewport.scrollTop = viewport.scrollHeight;
    else setUnseen(true);
  }, [items, entryItems, pending?.id]);
  useEffect(() => {
    if (!fade.bottom) setUnseen(false);
  }, [fade.bottom]);
  return (
    <div className="mossline-thread-stage">
      <div className="mossline-thread scroll-fade-mask" {...fade.props} ref={scroll}>
        <section className="agent-main" aria-label={`${name} conversation`}>
          <div className="agent-timeline" data-home="true">
            {olderDot && (
              <div className="mossline-older-history">
                {olderDot.exhausted || olderDot.loading ? (
                  <p role="status">
                    {olderDot.loading
                      ? `Loading older messages… ${olderDot.count} loaded`
                      : olderDot.count
                        ? `${olderDot.count} older messages loaded`
                        : "No older messages"}
                  </p>
                ) : (
                  <button className="mossline-subtle" type="button" onClick={olderDot.load}>
                    {olderDot.error ? "Retry loading older messages" : "Load older messages"}
                  </button>
                )}
                {olderDot.error && (
                  <p role="status" className="settings-row-error">
                    {olderDot.error}
                  </p>
                )}
              </div>
            )}
            {!entries.length && (
              <div
                className="mossline-empty"
                aria-busy={phase === "syncing" || phase === "checking"}
              >
                <Avatar id={id} dot={connection?.dotProfile} grok={grok} />
                <h2>
                  {phase === "ready"
                    ? "No messages yet"
                    : phase === "setup"
                      ? `Connect ${name}`
                      : syncLabels[phase]}
                </h2>
                {phase === "syncing" && <p>Loading recent messages from {name}.</p>}
                {phase === "setup" && (
                  <>
                    <p>{connection?.detail}</p>
                    <button className="primary-action" type="button" onClick={connect}>
                      Open connection settings
                    </button>
                  </>
                )}
                {phase === "paused" && (
                  <>
                    <p>{syncError}</p>
                    <button className="primary-action" type="button" onClick={retry}>
                      Retry sync
                    </button>
                  </>
                )}
              </div>
            )}
            {items.map((item, index) => {
              const first = itemMessages(item)[0];
              const createdAt = first && "timestamp" in first ? (first.timestamp ?? "") : "";
              const previous = index ? itemMessages(items[index - 1]).at(-1) : undefined;
              const previousDate = previous && "timestamp" in previous ? previous.timestamp : "";
              const day = clovyHomeDayKey(createdAt);
              const separator = day && previousDate && day !== clovyHomeDayKey(previousDate) && (
                <div className="agent-home-day">{clovyHomeDayLabel(createdAt)}</div>
              );
              const row = (() => {
                if (item.kind === "bots")
                  return <BotExchange messages={item.messages} avatar={botAvatar} />;
                if (item.kind === "automations") return <AutomationRun messages={item.messages} />;
                if (item.kind === "voices") return <VoiceRun messages={item.messages} />;
                const entry = item.entry;
                if ("approval" in entry)
                  return (
                    <details className="agent-assistant-turn agent-tool-disclosure mossline-approval">
                      <summary>Needs you</summary>
                      <p>{entry.approval}</p>
                    </details>
                  );
                if ("event" in entry && entry.event)
                  return <TranscriptEventRow message={entry} name={name} actions={actions} />;
                const turn = toConversationTurn(entry, id);
                const nextItem = items[index + 1];
                const next = nextItem?.kind === "entry" ? nextItem.entry : undefined;
                const continuesUserRun =
                  next &&
                  "self" in next &&
                  next.self &&
                  !next.event &&
                  (!day || !next.timestamp || day === clovyHomeDayKey(next.timestamp));
                const fileIds = actions && "text" in entry ? entry.attachmentIds : undefined;
                return (
                  <>
                    <AgentChatTurnRow
                      turn={turn}
                      entryId={entry.id}
                      arrived={arrived.has(entry.id)}
                      quote={
                        "self" in entry && entry.replyTo && quoted.has(entry.id)
                          ? (() => {
                              const original = entry.replyTo;
                              return (
                                <ReplyQuoteRow
                                  quote={original}
                                  name={name}
                                  onJump={
                                    loaded.has(original.id) ? () => jumpTo(original.id) : undefined
                                  }
                                />
                              );
                            })()
                          : undefined
                      }
                      media={
                        "self" in entry && (entry.link || entry.attachments?.length) ? (
                          <MessageMedia agent={id} link={entry.link} files={entry.attachments} />
                        ) : undefined
                      }
                      homeUserRunEnd={turn.role === "user" && !continuesUserRun}
                      reactions={
                        "reactions" in entry && entry.reactions?.length ? (
                          <Tapbacks
                            reactions={entry.reactions}
                            name={name}
                            side={turn.role === "user" ? "user" : "agent"}
                            fresh={Boolean(seen.current?.keys.has(keyOf(entry)))}
                          />
                        ) : undefined
                      }
                      approvalSubmitting={noSubmission}
                      clarifySubmitting={noSubmission}
                      sudoSubmitting={noSubmission}
                      secretSubmitting={noSubmission}
                      thinkingOpen={() => false}
                      onThinkingOpenChange={() => {}}
                      onApproval={() => {}}
                      onClarify={() => {}}
                      onSudo={() => {}}
                      onSecret={() => {}}
                      onOpenArtifact={
                        fileIds
                          ? (artifact) => {
                              // Each file tile's path is "<message id>:<index>".
                              const fileId = fileIds[Number(artifact.path.split(":").at(-1))];
                              if (!fileId) return;
                              setFileError(undefined);
                              actions?.openFile(fileId).catch((error) =>
                                setFileError({
                                  id: entry.id,
                                  text:
                                    error instanceof Error && error.message
                                      ? error.message
                                      : `${artifact.name} did not open.`,
                                }),
                              );
                            }
                          : undefined
                      }
                    />
                    {fileError?.id === entry.id && (
                      <p className="mossline-ask-error mossline-file-error" role="alert">
                        {fileError.text}
                      </p>
                    )}
                  </>
                );
              })();
              return (
                <Fragment key={item.kind === "entry" ? item.entry.id : item.id}>
                  {separator}
                  {row}
                </Fragment>
              );
            })}
            <AgentThinking
              variant="typing-bubble"
              visible={Boolean(pending)}
              animate={animate}
              label={
                pending?.state === "queued"
                  ? "Queued"
                  : pending?.state === "sending"
                    ? "Sending…"
                    : "Waiting for reply"
              }
            />
          </div>
        </section>
      </div>
      {unseen && fade.bottom && (
        <button
          className="agent-scroll-to-latest mossline-newest"
          type="button"
          data-visible="true"
          aria-label="Latest messages"
          onClick={() => {
            if (scroll.current) scroll.current.scrollTop = scroll.current.scrollHeight;
          }}
        >
          <IconArrowDown size={16} />
        </button>
      )}
    </div>
  );
}

export function Mossline() {
  const nativeTitlebar = isTauri() && isMacLikePlatform();
  const [view, setView] = useState<View>("instinct");
  const [agentPanel, setAgentPanel] = useState<"editor" | "computer" | null>(null);
  const [lastAgent, setLastAgent] = useState<AgentId>("instinct");
  const [narrowChat, setNarrowChat] = useState(false);
  const [narrowLayout, setNarrowLayout] = useState(() => matchMedia("(max-width: 620px)").matches);
  const [sidebarWidth, setSidebarWidth] = useState(SIDEBAR_DEFAULT_WIDTH);
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  const [sidebarResizing, setSidebarResizing] = useState(false);
  const [sidebarTransition, setSidebarTransition] = useState<"none" | "smooth">("none");
  const [query, setQuery] = useState("");
  const [searchOpen, setSearchOpen] = useState(false);
  const [activeResult, setActiveResult] = useState(0);
  const [aliases, setAliases] = useState<Partial<Record<AgentId, string>>>(() =>
    localValue("agentAliases", {}),
  );
  const [appearance, setAppearance] = useState<Appearance>(() =>
    localValue("appearance", "system"),
  );
  const [showOrb, setShowOrb] = useState(() => localValue("showOrb", true));
  const [folds, setFolds] = useState<Partial<Record<SidebarFamily, boolean>>>(() =>
    localValue("sidebarFolds", {}),
  );
  const [drafts, setDrafts] = useState(() => localValue<Record<string, string>>("drafts", {}));
  const [attachments, setAttachments] = useState<Partial<Record<string, File>>>({});
  const [linked, setLinked] = useState<AgentId[]>(() => localValue("sampleLinked", []));
  const [sampleUnread, setSampleUnread] = useState<AgentId[]>(["fo", "dot"]);
  const [provider, setProvider] = useState<Provider | null>(null);
  const search = useRef<HTMLInputElement>(null);
  const searchInput = useRef<HTMLInputElement>(null);
  const browserButton = useRef<HTMLButtonElement>(null);
  const sidebarButton = useRef<HTMLButtonElement>(null);
  const active = view === "settings" || view === "instinctSlack" ? lastAgent : view;
  const closeEditor = useCallback(() => {
    setAgentPanel((current) => (current === "editor" ? null : current));
  }, []);
  const openSearch = useCallback(() => {
    setQuery("");
    setActiveResult(0);
    setSearchOpen(true);
  }, []);
  const closeSearch = useCallback(() => {
    setQuery("");
    setSearchOpen(false);
    (sidebarCollapsed ? sidebarButton.current : search.current)?.focus();
  }, [sidebarCollapsed]);
  const inbox = useInbox(
    active,
    view === "settings" || view === "instinctSlack" || (narrowLayout && !narrowChat) ? null : view,
  );
  const slack = useSlackInbox(
    inbox.mode,
    view === "instinctSlack" && (!narrowLayout || narrowChat),
  );
  const draftKey = `${inbox.mode}:${active}`;
  const voice = useGrokVoice();
  // A call belongs to one bot: switching agents or leaving live mode hangs up.
  useEffect(() => {
    stopGrokVoiceUnless(inbox.mode === "live" ? active : "");
  }, [active, inbox.mode]);

  useEffect(() => {
    const media = matchMedia("(max-width: 620px)");
    const resize = () => setNarrowLayout(media.matches);
    resize();
    media.addEventListener("change", resize);
    return () => media.removeEventListener("change", resize);
  }, []);

  useEffect(() => {
    const preference = matchMedia("(prefers-color-scheme: dark)");
    function apply() {
      const next = appearance === "dark" || (appearance === "system" && preference.matches);
      document.documentElement.dataset.theme = next ? "dark" : "light";
    }
    apply();
    preference.addEventListener("change", apply);
    return () => preference.removeEventListener("change", apply);
  }, [appearance]);

  useEffect(() => {
    if (searchOpen) searchInput.current?.focus();
  }, [searchOpen]);

  useEffect(() => {
    const handle = (event: KeyboardEvent) => {
      const primarySearch = event.key.toLowerCase() === "k" && isPrimaryShortcut(event);
      const quickSearch =
        event.key === "/" &&
        !(
          event.target instanceof Element &&
          event.target.closest("input, textarea, [contenteditable]")
        );
      if (primarySearch || quickSearch) {
        event.preventDefault();
        openSearch();
      }
    };
    window.addEventListener("keydown", handle);
    return () => window.removeEventListener("keydown", handle);
  }, [openSearch]);

  function draft(value: string, key = draftKey) {
    setDrafts((current) => {
      const next = { ...current, [key]: value };
      saveValue("drafts", next);
      return next;
    });
  }

  function open(id: AgentId) {
    setAgentPanel(null);
    setLastAgent(id);
    setView(id);
    setNarrowChat(true);
    setProvider(null);
    setSampleUnread((current) => current.filter((value) => value !== id));
  }

  function settings() {
    setAgentPanel(null);
    setProvider(null);
    setView("settings");
    setNarrowChat(true);
  }

  function connect(id: AgentId) {
    settings();
    setProvider(isDot(id) ? "dot" : isGrok(id) ? "grok" : "imessage");
  }

  function resizeSidebar(event: PointerEvent<HTMLDivElement>, distanceToBrowserLimit?: number) {
    const fromBrowser = distanceToBrowserLimit !== undefined;
    if (fromBrowser && sidebarCollapsed) return;
    const openWidth = Math.min(sidebarWidth, sidebarMaxWidth());
    return handleSidebarResizeStart(event, sidebarCollapsed ? 0 : openWidth, {
      collapseWidth: SIDEBAR_COLLAPSE_WIDTH,
      minWidth: SIDEBAR_MIN_WIDTH,
      maxWidth: sidebarMaxWidth,
      projectWidth: fromBrowser
        ? (deltaX) => (-deltaX > distanceToBrowserLimit ? SIDEBAR_COLLAPSE_WIDTH : openWidth)
        : undefined,
      onStart: () => {
        if (fromBrowser) return;
        setSidebarResizing(true);
        setSidebarTransition("none");
      },
      onEnd: (width) => {
        setSidebarResizing(false);
        setSidebarTransition(width === 0 ? "smooth" : "none");
        setSidebarCollapsed(width === 0);
        if (width > 0) setSidebarWidth(width);
      },
    });
  }

  async function submit(event: FormEvent) {
    event.preventDefault();
    const key = draftKey;
    const original = drafts[key] ?? "";
    const message = original.trim();
    const file = attachments[key];
    if ((!message && !file) || blocked) return;
    draft("", key);
    if (file) setAttachments((current) => ({ ...current, [key]: undefined }));
    if (!(await inbox.send(active, message, file))) {
      if (file) {
        setAttachments((current) => (current[key] ? current : { ...current, [key]: file }));
      }
      setDrafts((current) => {
        if (current[key]) return current;
        const next = { ...current, [key]: original };
        saveValue("drafts", next);
        return next;
      });
    }
  }

  const connection = inbox.connections[active];
  const sync = inbox.sync[active];
  const usingLive = inbox.mode === "live";
  const bots = usingLive ? inbox.grokBots : [];
  const dot = usingLive ? connection?.dotProfile : undefined;
  const grok = usingLive ? inbox.grok : {};
  const activity = grok[active]?.activity;
  const info = agentInfo(active, bots, dot);
  const name = aliases[active] || info.name;
  const responding = isDot(active) && inbox.dotTyping[active];
  const canWatchDot =
    usingLive && view === active && isDot(active) && Boolean(connection?.dotComputer);
  const canWatchGrok =
    usingLive && view === active && isGrok(active) && Boolean(connection?.ready && connection.feed);
  const allIds: AgentId[] = [
    ...agentIds.filter((id) => !isDot(id) && !isGrok(id)),
    ...(usingLive ? dotIds(inbox.connections) : ["dot" as const]),
    ...(bots.length ? bots.map((bot) => bot.id) : ["grok" as const]),
  ];
  // A Dot account removed in settings leaves the sidebar on the next poll; if
  // it was the open conversation, move to the first Dot still there.
  const shownDots = allIds.filter(isDot);
  const goneDot = isDot(lastAgent) && !shownDots.includes(lastAgent) ? shownDots[0] : undefined;
  useEffect(() => {
    if (!goneDot) return;
    setLastAgent(goneDot);
    setView((current) => (isDot(current as AgentId) ? goneDot : current));
  }, [goneDot]);
  const viewerLabel = canWatchDot
    ? "Your Dot’s browser"
    : canWatchGrok
      ? "Shared Grok computer"
      : undefined;
  const viewing = agentPanel === "computer" && Boolean(viewerLabel);
  const editorPresence = usePresence(agentPanel === "editor");
  const viewerPresence = usePresence(viewing, VIEWER_MS);
  // Columns ease only while the view opens or closes, never while you drag
  // its edge, so resizing stays glued to the pointer.
  const [viewerMoving, setViewerMoving] = useState(false);
  const viewerToggled = useRef(viewing);
  useEffect(() => {
    if (viewerToggled.current === viewing) return;
    viewerToggled.current = viewing;
    setViewerMoving(true);
    const timer = window.setTimeout(() => setViewerMoving(false), VIEWER_MS + 40);
    return () => window.clearTimeout(timer);
  }, [viewing]);
  const showViewer = () => {
    setAgentPanel("computer");
    browserButton.current?.focus();
  };
  const closeViewer = useCallback(() => {
    setAgentPanel(null);
    browserButton.current?.focus();
  }, []);
  useEffect(() => {
    if (!viewing || searchOpen) return;
    function dismiss(event: KeyboardEvent) {
      if (event.key === "Escape" && !event.defaultPrevented) closeViewer();
    }
    window.addEventListener("keydown", dismiss);
    return () => window.removeEventListener("keydown", dismiss);
  }, [viewing, searchOpen, closeViewer]);
  const identity = (id: AgentId) =>
    agentInfo(id, bots, usingLive ? inbox.connections[id]?.dotProfile : undefined);
  const searchItems = searchOpen
    ? allIds
        .filter((id) => {
          const needle = query.trim().toLowerCase();
          return (
            Boolean(aliases[id]?.toLowerCase().includes(needle)) ||
            matchesAgent(
              id,
              query,
              inbox.messages(id),
              bots,
              usingLive ? inbox.connections[id]?.dotProfile : undefined,
            )
          );
        })
        .map((id) => ({
          id,
          label: aliases[id] || identity(id).name,
          meta: identity(id).channel,
          searchText: "",
          icon: <Avatar id={id} dot={inbox.connections[id]?.dotProfile} grok={grok[id]} />,
          action: () => open(id),
        }))
    : [];
  const searchGroups = searchItems.length ? [{ title: "Agents", items: searchItems }] : [];
  const rename = (label: string) => {
    const next = { ...aliases, [active]: label || undefined };
    setAliases(next);
    saveValue("agentAliases", next);
  };
  // Dot and Grok rename at the provider; iMessage and Slack agents only in Clovy.
  const editorTarget: EditorTarget =
    usingLive && isDot(active) && connection?.dotComputer
      ? { kind: "dot", route: active }
      : usingLive && isGrok(active) && connection?.ready && connection.feed
        ? { kind: "grok", route: active }
        : { kind: "local" };
  const profileSaved = () => {
    inbox.recheck();
    // The Dots bridge copies ChatGPT's new name into Matrix on its next poll.
    if (isDot(active)) window.setTimeout(inbox.recheck, 4000);
  };
  const phase = usingLive ? conversationPhase(connection, sync, inbox.serviceNotice) : "ready";
  const ready = !usingLive || Boolean(connection?.ready && sync?.messages && !inbox.serviceNotice);
  const syncError = inbox.serviceNotice || sync?.error;
  const placeholder = ready
    ? `Message ${name}…`
    : phase === "setup"
      ? `Connect ${name} to send…`
      : syncLabels[phase];
  const currentPending = inbox.pending[active];
  const canVoice = usingLive && isGrok(active) && ready && voiceSupported();
  const voiceStatus: VoiceStatus = voice.agentId === active ? voice.status : "idle";
  const blocked =
    !ready ||
    Boolean(currentPending && (inbox.mode === "sample" || currentPending.state === "sending"));

  /** Replies waiting in a chat you haven't opened since they came in. */
  const unreadCountFor = (id: AgentId) => {
    if (!usingLive) return sampleUnread.includes(id) ? (sampleUnreadCounts[id] ?? 1) : 0;
    const marker = inbox.readMarkers[id];
    return marker?.unread ? Math.max(1, unreadCount(inbox.messages(id), marker.read)) : 0;
  };
  /** One agent's sidebar row. Inside a family the family name is the header, so
   * a Dot row names just the Dot and puts its account beside it. */
  const agentRow = (id: AgentId, inFamily = false) => {
    const unread = unreadCountFor(id);
    const hasUnread = unread > 0;
    const unreadId = `mossline-unread-${id}`;
    const profile = usingLive ? inbox.connections[id]?.dotProfile : undefined;
    const account =
      inFamily && isDot(id) && !aliases[id] ? profile?.accountLabel || "Account 1" : "";
    const label = aliases[id] || (account ? profile?.name || "Dot" : identity(id).name);
    return (
      <button
        className="sidebar-nav-item"
        data-active={view === id || undefined}
        type="button"
        aria-current={view === id ? "page" : undefined}
        aria-label={account ? aliases[id] || identity(id).name : undefined}
        aria-describedby={hasUnread ? unreadId : undefined}
        onClick={() => open(id)}
      >
        <Avatar
          id={id}
          dot={profile}
          dotTyping={isDot(id) ? inbox.dotTyping[id] : undefined}
          grok={grok[id]}
          animate={isDot(id) && showOrb}
        />
        <span className="sidebar-nav-label">
          {label}
          {account && <span className="mossline-nav-detail"> {account}</span>}
        </span>
        {hasUnread ? (
          <>
            <UnreadCount count={unread} />
            <span id={unreadId} hidden>
              {unreadLabel(unread)}
            </span>
          </>
        ) : (
          usingLive &&
          conversationPhase(inbox.connections[id], inbox.sync[id]) === "syncing" && (
            <Spinner className="mossline-nav-status" aria-hidden />
          )
        )}
      </button>
    );
  };

  return (
    <div
      className="app-shell mossline-shell"
      data-native-titlebar={nativeTitlebar || undefined}
      data-pane={narrowChat ? "detail" : "rail"}
      data-sidebar={sidebarCollapsed ? "collapsed" : "expanded"}
      data-sidebar-resizing={sidebarResizing || undefined}
      data-sidebar-transition={sidebarTransition}
      style={
        {
          "--sidebar-w-current": sidebarCollapsed ? "0px" : `${sidebarWidth}px`,
          // The sidebar's content keeps this width while the rail animates, so
          // it slides under the edge instead of re-wrapping every frame.
          "--mossline-sidebar-open": `${sidebarWidth}px`,
        } as CSSProperties
      }
    >
      {nativeTitlebar && (
        <div
          className="titlebar-drag"
          aria-hidden
          data-tauri-drag-region
          onPointerDown={handleTitlebarPointerDown}
        />
      )}
      <button
        type="button"
        className="chrome-sidebar-toggle"
        aria-label={sidebarCollapsed ? "Show sidebar" : "Hide sidebar"}
        aria-pressed={sidebarCollapsed}
        aria-controls="mossline-sidebar"
        ref={sidebarButton}
        onClick={() => {
          setSidebarTransition("smooth");
          if (sidebarCollapsed) {
            setSidebarWidth((width) =>
              Math.min(sidebarMaxWidth(), Math.max(width, SIDEBAR_DEFAULT_WIDTH)),
            );
          }
          setSidebarCollapsed(!sidebarCollapsed);
        }}
      >
        <SidebarToggleGlyph />
      </button>
      <aside className="sidebar mossline-sidebar" id="mossline-sidebar" aria-label="Sidebar">
        <header className="sidebar-header">
          <div className="sidebar-brand">
            <ClovyWordmark className="sidebar-brand-mark" label="Clovy" variant="mono" />
          </div>
        </header>
        <SidebarSearch
          query={query}
          onQueryChange={setQuery}
          onOpen={openSearch}
          inputRef={search}
        />
        <nav className="sidebar-nav mossline-agents" aria-label="Inbox">
          {sidebarLayout(allIds).map((item) => {
            if (item.kind === "agent")
              return (
                <Fragment key={item.id}>
                  {agentRow(item.id)}
                  {item.id === "instinct" && (
                    <button
                      type="button"
                      className="sidebar-nav-item mossline-nav-child"
                      data-active={view === "instinctSlack" || undefined}
                      aria-current={view === "instinctSlack" ? "page" : undefined}
                      aria-label="Instinct · Slack"
                      onClick={() => {
                        setAgentPanel(null);
                        setView("instinctSlack");
                        setNarrowChat(true);
                      }}
                    >
                      <span className="mossline-nav-thread" aria-hidden="true" />
                      <span className="sidebar-nav-label">Slack</span>
                      {slack.unreadTotal > 0 && (
                        <>
                          <UnreadCount count={slack.unreadTotal} />
                          <span className="mossline-sr">{unreadLabel(slack.unreadTotal)}</span>
                        </>
                      )}
                    </button>
                  )}
                </Fragment>
              );
            const { family, ids } = item;
            const isFolded = folds[family] ?? ids.length >= foldFrom;
            const label = familyLabels[family];
            const shows = (id: AgentId) => !isFolded || id === view;
            // A folded family adds up what its hidden members are holding.
            const unread = isFolded
              ? ids.reduce((sum, id) => sum + (id === view ? 0 : unreadCountFor(id)), 0)
              : 0;
            return (
              <section key={family} className="mossline-family" data-folded={isFolded || undefined}>
                <button
                  type="button"
                  className="mossline-family-header"
                  aria-expanded={!isFolded}
                  aria-controls={`mossline-family-${family}`}
                  onClick={(event) => {
                    const next = { ...folds, [family]: !isFolded };
                    flyFamily(event.currentTarget.closest("section"), ids, !isFolded, () => {
                      setFolds(next);
                      saveValue("sidebarFolds", next);
                    });
                  }}
                >
                  <span className="mossline-family-name">{label}</span>
                  <span className="mossline-family-count">{ids.length}</span>
                  <IconChevronDownSmall size={14} className="mossline-family-chevron" aria-hidden />
                  {isFolded && (
                    <span className="mossline-family-faces" aria-hidden="true">
                      {ids.slice(0, FACES).map((id) => (
                        <span key={id} data-face={id}>
                          <Avatar
                            id={id}
                            dot={usingLive ? inbox.connections[id]?.dotProfile : undefined}
                            grok={grok[id]}
                          />
                        </span>
                      ))}
                    </span>
                  )}
                  {unread > 0 && (
                    <>
                      <UnreadCount count={unread} />
                      <span className="mossline-sr">
                        {unreadLabel(unread)} in {label}
                      </span>
                    </>
                  )}
                </button>
                <div id={`mossline-family-${family}`} className="mossline-family-members">
                  {ids.map((id) => (
                    // Folded rows stay rendered so they close up smoothly;
                    // inert keeps them out of the tab order meanwhile.
                    <div
                      key={id}
                      className="mossline-family-row"
                      data-row={id}
                      data-hidden={shows(id) ? undefined : ""}
                      {...({ inert: shows(id) ? undefined : "" } as Record<
                        string,
                        string | undefined
                      >)}
                    >
                      <div>{agentRow(id, true)}</div>
                    </div>
                  ))}
                </div>
              </section>
            );
          })}
        </nav>
        <div className="mossline-sidebar-bottom">
          <button
            className="mossline-nav"
            type="button"
            aria-current={view === "settings" ? "page" : undefined}
            onClick={settings}
          >
            <IconSettingsGear4 size={16} />
            Settings
          </button>
          {inbox.mode === "sample" && <p>Sample inbox</p>}
        </div>
      </aside>
      {/* biome-ignore lint/a11y/useSemanticElements: This focusable splitter adjusts sidebar width. */}
      <div
        className="sidebar-resize-handle"
        role="separator"
        tabIndex={0}
        aria-orientation="vertical"
        aria-label="Resize sidebar"
        aria-controls="mossline-sidebar"
        aria-valuenow={sidebarWidth}
        aria-valuemin={SIDEBAR_MIN_WIDTH}
        aria-valuemax={Math.max(sidebarWidth, sidebarMaxWidth())}
        onPointerDown={(event) => resizeSidebar(event)}
        onKeyDown={(event) => {
          if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
          event.preventDefault();
          setSidebarTransition("none");
          const step = event.key === "ArrowLeft" ? -16 : 16;
          setSidebarWidth((width) =>
            Math.min(sidebarMaxWidth(), Math.max(SIDEBAR_MIN_WIDTH, width + step)),
          );
        }}
      />
      <main className="mossline-panel">
        {view === "instinctSlack" ? (
          <SlackInbox
            slack={slack}
            avatar={<Avatar id="instinct" />}
            back={() => setNarrowChat(false)}
            conversation={
              <>
                <Thread
                  key={slack.selected}
                  id="instinct"
                  name="Instinct · Slack"
                  entries={slack.messages}
                  animate={false}
                  connect={() => {}}
                  phase={slack.loading && !slack.messages.length ? "syncing" : "ready"}
                  retry={() => {}}
                />
                <Composer
                  key={slack.selected}
                  name="Instinct on Slack"
                  value={slack.value}
                  setValue={slack.setDraft}
                  submit={(event) => {
                    event.preventDefault();
                    void slack.send();
                  }}
                  blocked={slack.sample || slack.sending || slack.loading}
                  placeholder="Reply in thread…"
                  mode="live"
                  notice={slack.error}
                  setAttachment={() => {}}
                />
              </>
            }
          />
        ) : view === "settings" ? (
          <>
            <button
              type="button"
              className="icon-button mossline-back mossline-settings-back"
              aria-label="Back to inbox"
              onClick={() => setNarrowChat(false)}
            >
              <IconChevronLeftSmall size={16} />
            </button>
            <Settings
              appearance={appearance}
              setAppearance={(value) => {
                setAppearance(value);
                saveValue("appearance", value);
              }}
              showOrb={showOrb}
              setShowOrb={(value) => {
                setShowOrb(value);
                saveValue("showOrb", value);
              }}
              mode={inbox.mode}
              setMode={(next) => {
                if (next === "sample" && !isBuiltinAgent(lastAgent)) setLastAgent("grok");
                return inbox.changeMode(next);
              }}
              connections={inbox.connections}
              sync={inbox.sync}
              beeper={inbox.beeper}
              linked={linked}
              confirm={(ids) => {
                const next = [...new Set([...linked, ...ids])];
                setLinked(next);
                saveValue("sampleLinked", next);
              }}
              open={open}
              recheck={inbox.recheck}
              serviceNotice={inbox.serviceNotice}
              checking={inbox.checking}
              provider={provider}
              selectProvider={setProvider}
            />
          </>
        ) : (
          <div
            className="agent-workspace mossline-agent-layout"
            data-home="true"
            data-viewing={viewing || undefined}
            data-viewer-moving={viewerMoving || undefined}
          >
            {(viewerLabel || canVoice) && (
              <div className="mossline-header-tools">
                {canVoice && (
                  <HoverTip
                    tip={
                      voiceStatus === "idle" || voiceStatus === "error"
                        ? `Call ${name}`
                        : voiceStatus === "connecting"
                          ? `Calling ${name}… · tap to cancel`
                          : "End call"
                    }
                    compact
                  >
                    <button
                      type="button"
                      className="icon-button mossline-voice"
                      data-state={voiceStatus}
                      aria-pressed={voiceStatus === "listening" || voiceStatus === "speaking"}
                      aria-label={
                        voiceStatus === "idle" || voiceStatus === "error"
                          ? `Start voice call with ${name}`
                          : `End voice call with ${name}`
                      }
                      onClick={() => void toggleGrokVoice(active)}
                    >
                      {voiceStatus === "idle" || voiceStatus === "error" ? (
                        <IconCall size={18} />
                      ) : (
                        <IconCallCancel size={18} />
                      )}
                    </button>
                  </HoverTip>
                )}
                {viewerLabel && (
                  <HoverTip
                    className="mossline-browser-toggle"
                    tip={viewing ? "Close computer" : viewerLabel}
                    compact
                  >
                    <button
                      type="button"
                      className="icon-button"
                      ref={browserButton}
                      aria-label={viewing ? "Close computer view" : `Open ${viewerLabel}`}
                      aria-expanded={viewing}
                      aria-controls={viewing ? "mossline-browser-panel" : undefined}
                      onClick={viewing ? closeViewer : showViewer}
                    >
                      {viewing ? <IconCrossSmall size={16} /> : <IconStudioDisplay size={18} />}
                    </button>
                  </HoverTip>
                )}
              </div>
            )}
            {canVoice &&
              (voiceStatus === "connecting" ||
                voiceStatus === "listening" ||
                voiceStatus === "speaking") && (
                <CallPanel
                  name={name}
                  avatar={<Avatar id={active} grok={grok[active]} />}
                  onEnd={() => void toggleGrokVoice(active)}
                />
              )}
            <div className="mossline-conversation">
              <header className="detail-bar mossline-agent-header">
                <button
                  type="button"
                  className="icon-button mossline-back"
                  aria-label="Back to inbox"
                  onClick={() => {
                    setAgentPanel(null);
                    setNarrowChat(false);
                  }}
                >
                  <IconChevronLeftSmall size={16} />
                </button>
                <button
                  type="button"
                  className="mossline-agent-identity"
                  aria-label={`Edit ${name}`}
                  aria-haspopup="dialog"
                  aria-expanded={agentPanel === "editor"}
                  onClick={() => setAgentPanel("editor")}
                >
                  <Avatar
                    id={active}
                    dot={dot}
                    dotTyping={responding}
                    grok={grok[active]}
                    animate={showOrb}
                  />
                  <span className="mossline-agent-name">
                    <span>{name}</span>
                    {/* Matches the Messages header chevron: 3.5 × 9.5 pt, 1.5 pt stroke. */}
                    <svg width="5" height="11" viewBox="0 0 5 11" fill="none" aria-hidden="true">
                      <path
                        d="M1 1l3 4.5L1 10"
                        stroke="currentColor"
                        strokeWidth="1.5"
                        strokeLinecap="round"
                        strokeLinejoin="round"
                      />
                    </svg>
                  </span>
                </button>
                <span className="mossline-sr" aria-live="polite">
                  {responding
                    ? "Responding…"
                    : activity && activity !== "idle"
                      ? grokActivityLabels[activity]
                      : ""}
                </span>
                {editorPresence.mounted && (
                  <AgentEditor
                    key={active}
                    closing={editorPresence.closing}
                    target={editorTarget}
                    name={name}
                    providerName={
                      // Dot's own name, without the "· Account 2" tag Clovy adds.
                      editorTarget.kind === "dot" ? dot?.name || "Dot" : info.name
                    }
                    channel={info.channel}
                    alias={aliases[active] || ""}
                    renderAvatar={(preview) => (
                      <Avatar
                        id={active}
                        dot={dot}
                        grok={preview ? { profile: preview } : grok[active]}
                      />
                    )}
                    onRename={rename}
                    onSaved={profileSaved}
                    onClose={closeEditor}
                  />
                )}
              </header>
              <Thread
                key={view + inbox.mode}
                id={view}
                name={name}
                entries={inbox.messages(view)}
                pending={currentPending}
                animate={showOrb}
                connection={usingLive ? connection : undefined}
                grok={grok[view]}
                connect={() => connect(view)}
                phase={phase}
                olderDot={isDot(view) ? inbox.olderDot : inbox.olderGrok(view)}
                syncError={syncError}
                retry={inbox.recheck}
                bots={grok}
                actions={
                  usingLive && (isGrok(view) || isDot(view))
                    ? {
                        answer: (entryId, action, value) =>
                          inbox.answerCard(view, entryId, action, value),
                        openFile: (entryId) => inbox.openBotFile(view, entryId),
                      }
                    : undefined
                }
              />
              <Composer
                key={draftKey}
                name={name}
                value={drafts[draftKey] || ""}
                setValue={draft}
                submit={submit}
                blocked={blocked}
                placeholder={placeholder}
                notice={
                  (voiceStatus === "error" ? voice.error : undefined) ||
                  inbox.alerts[active] ||
                  (usingLive && sync?.messages?.length ? syncError : undefined)
                }
                voiceStatus={canVoice ? voiceStatus : undefined}
                mode={inbox.mode}
                attachment={attachments[draftKey]}
                attachmentLimit={usingLive ? connection?.attachmentLimit : undefined}
                attachmentHelp={
                  usingLive && isGrok(active) && !connection?.attachmentLimit
                    ? "File uploads are unavailable through the Grok connector."
                    : undefined
                }
                setAttachment={(file) =>
                  setAttachments((current) => ({ ...current, [draftKey]: file }))
                }
              />
            </div>
            {viewerPresence.mounted && (
              <>
                <BrowserResizeHandle onDragStart={resizeSidebar} />
                <aside
                  className="mossline-viewer-pane"
                  id="mossline-browser-panel"
                  aria-label={viewerLabel}
                  data-closing={viewerPresence.closing || undefined}
                >
                  <div className="mossline-viewer-toolbar">
                    <IconGlobe size={16} />
                    <strong>{viewerLabel}</strong>
                  </div>
                  {canWatchDot && isDot(active) ? (
                    <DotComputer key={active} route={active} />
                  ) : canWatchGrok ? (
                    <GrokComputer />
                  ) : null}
                </aside>
              </>
            )}
          </div>
        )}
      </main>
      {searchOpen && (
        <CommandPrompt
          inputRef={searchInput}
          placeholder="Search agents or messages…"
          query={query}
          groups={searchGroups}
          items={searchItems}
          activeIndex={Math.min(activeResult, Math.max(0, searchItems.length - 1))}
          onQueryChange={(value) => {
            setQuery(value);
            setActiveResult(0);
          }}
          onActiveIndexChange={setActiveResult}
          onClose={closeSearch}
          onSelect={(item) => {
            item.action();
            closeSearch();
          }}
        />
      )}
    </div>
  );
}
