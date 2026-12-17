import { isTauri } from "@tauri-apps/api/core";
import { IconArrowCornerDownRight } from "central-icons/IconArrowCornerDownRight";
import { IconArrowDown } from "central-icons/IconArrowDown";
import { IconArrowUndoUp } from "central-icons/IconArrowUndoUp";
import { IconArrowUp } from "central-icons/IconArrowUp";
import { IconCall } from "central-icons/IconCall";
import { IconCallCancel } from "central-icons/IconCallCancel";
import { IconChevronDownSmall } from "central-icons/IconChevronDownSmall";
import { IconChevronLeftSmall } from "central-icons/IconChevronLeftSmall";
import { IconCrossSmall } from "central-icons/IconCrossSmall";
import { IconGlobe } from "central-icons/IconGlobe";
import { IconMagnifyingGlass } from "central-icons/IconMagnifyingGlass";
import { IconMicrophone } from "central-icons/IconMicrophone";
import { IconPencil } from "central-icons/IconPencil";
import { IconPlusSmall } from "central-icons/IconPlusSmall";
import { IconPin } from "central-icons/IconPin";
import { IconBubble3 } from "central-icons/IconBubble3";
import { IconDotGrid1x3Horizontal } from "central-icons/IconDotGrid1x3Horizontal";
import { IconBug } from "central-icons/IconBug";
import { IconSettingsGear4 } from "central-icons/IconSettingsGear4";
import { IconStudioDisplay } from "central-icons/IconStudioDisplay";
import { IconTrashCan } from "central-icons/IconTrashCan";
import {
  type ClipboardEvent,
  type CSSProperties,
  type DragEvent,
  Fragment,
  type FormEvent,
  type MutableRefObject,
  type PointerEvent,
  type ReactNode,
  type RefObject,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { createDrafts, type Drafts, useDraft } from "./drafts";
import { handleSidebarResizeStart } from "../app/sidebar-resize";
import { AgentThinking } from "../components/agent/AgentThinking";
import { AgentChatTurnRow } from "../components/agent/chat-turns/AgentChatTurnRow";
import { AgentAttachmentTile } from "../components/agent/composer/AgentAttachmentTile";
import {
  AgentComposerAttachButton,
  AgentComposerAttachFiles,
} from "../components/agent/composer/AgentComposerAttachmentControls";
import { ClovyWordmark } from "../components/brand/ClovyLogo";
import {
  CommandPrompt,
  type CommandPromptGroup,
  type CommandPromptItem,
  SidebarSearch,
} from "../components/sidebar/SidebarSearch";
import {
  handleTitlebarPointerDown,
  SIDEBAR_COLLAPSE_WIDTH,
  SIDEBAR_DEFAULT_WIDTH,
  SIDEBAR_MIN_WIDTH,
  SidebarContextMenu,
  SidebarToggleGlyph,
  sidebarMaxWidth,
} from "./shellChrome";
import { HoverTip } from "../components/ui/HoverTip";
import { Spinner } from "../components/ui/Spinner";
import type { AgentChatTurn } from "../lib/agent-chat-runtime";
import { clovyHomeDayKey, clovyHomeDayLabel } from "../lib/clovy-home";
import {
  isLinuxPlatform,
  isMacLikePlatform,
  isPrimaryShortcut,
  primaryShortcutLabel,
} from "../lib/platform";
import { useDismiss } from "../lib/use-dismiss";
import { useScrollFade } from "../lib/use-scroll-fade";
import {
  AgentEditor,
  type AvatarPreview,
  clearEditorProfileCache,
  type EditorTarget,
} from "./AgentEditor";
import { AgentInspector } from "./AgentInspector";
import { BrowserResizeHandle } from "./BrowserResizeHandle";
import { CallPanel } from "./CallPanel";
import { DotCharacter } from "./DotCharacter";
import { ErrorBoundary } from "./ErrorBoundary";
import { GrokAvatar } from "./GrokAvatar";
import { MessageMedia, ReplyQuoteRow } from "./MessageMedia";
import {
  type DotWorkingStatus,
  mapDotActivityKind,
  OrbitActivityKind,
  type OrbitActivityKindValue,
} from "./orbitState";
import { FACES, flyFamily } from "./familyMotion";
import { type AgentActivity, GroupPeek } from "./GroupPeek";
import {
  type AgentGroup,
  createGroup,
  deleteGroup,
  groupFoldKey,
  groupOf,
  moveToGroup,
  NEW_GROUP_NAME,
  renameGroup,
  savedGroups,
  ungroup,
} from "./groups";
import { prefersReducedMotion, usePresence, VIEWER_MS } from "./motion";
import { agentConnected, type ConnectInput, onboardingAgents } from "./onboarding/connected";
import { onboardingForced, statusSettling, useOnboardingGate } from "./onboarding/gate";
import { Onboarding } from "./onboarding/Onboarding";
import { DotComputer } from "./DotComputer";
import { GrokComputer } from "./GrokComputer";
import {
  openMicrophoneSettings,
  stopGrokVoiceUnless,
  toggleGrokVoice,
  useGrokVoice,
  type VoiceStatus,
  voiceSupported,
} from "./grokVoice";
import { useDictation } from "./useDictation";
import {
  type AgentId,
  agentIds,
  agentFamily,
  agentInfo,
  type Appearance,
  type Connection,
  conversationPhase,
  dotIds,
  type DotProfile,
  type Entry,
  familyLabels,
  type FoChat,
  type FoChatId,
  foldFrom,
  type GrokPresentation,
  indexThread,
  isBuiltinAgent,
  isDot,
  isFoChat,
  isGrok,
  isReply,
  localValue,
  type Pending,
  type Provider,
  providers,
  quotedReplies,
  saveValue,
  type SidebarFamily,
  threadMatchesNeedle,
  sidebarLayout,
  syncLabels,
  olderInserted,
  type SyncPhase,
  unreadCount,
  usingFoAccount,
} from "./model";
import { FoHistory } from "./FoHistory";
import {
  freshReplies,
  notifyReply,
  onOpenAgent,
  replyPreview,
  showUnreadTotal,
} from "./replyAlerts";
import { ReportBug } from "./ReportBug";
import { UpdateRow } from "./UpdateRow";
import { Dialog } from "../components/ui/Dialog";
import { Settings } from "./Settings";
import { ScrollLoader } from "./ScrollLoader";
import { SlackInbox, slackThreadTitle } from "./SlackInbox";
import { ThreadTabStrip } from "./ThreadTabStrip";
import {
  activeTab,
  closeOtherTabs,
  closeTab,
  cycleTabs,
  newTab,
  openTarget,
  reorderTabs,
  type ThreadTabs,
  useThreadTabs,
} from "./threadTabs";
import { linkify, slackTimeBreak } from "./slackFormat";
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
import { type DropTarget, useAgentDrag } from "./useAgentDrag";
import { type FailedSend, inboxRequest, useInbox } from "./useInbox";
import { UnreadCount, unreadLabel } from "./UnreadCount";
import { type SlackThread, useSlackInbox } from "./useSlackInbox";

/** A page in the main panel, or the agent whose conversation is open. */
type View = "instinctSlack" | "foHistory" | AgentId;
const pages: readonly View[] = ["instinctSlack", "foHistory"];

const grokActivityLabels = { idle: "Idle", working: "Working", waiting: "Waiting for input" };

/** In sample mode, how many replies each unread sample chat shows. */
const sampleUnreadCounts: Partial<Record<AgentId, number>> = { fo: 3, dot: 1 };

function dotActivityKind(
  entries: Entry[],
  typing?: boolean,
  status?: DotWorkingStatus | null,
): OrbitActivityKindValue {
  const hasOpenAsk = entries.some(
    (entry) => "self" in entry && !entry.self && entry.event?.type === "ask",
  );
  return mapDotActivityKind({ status, typing, hasOpenAsk });
}

function Avatar({
  id,
  dot,
  dotTyping,
  dotActivity,
  dotPreview,
  grok,
  animate = false,
  live3d = false,
  interactive = false,
  presentation = "avatar",
}: {
  id: AgentId;
  dot?: DotProfile;
  dotTyping?: boolean;
  dotActivity?: OrbitActivityKindValue;
  dotPreview?: Extract<AvatarPreview, { kind: "dot" }>;
  grok?: GrokPresentation;
  animate?: boolean;
  live3d?: boolean;
  interactive?: boolean;
  presentation?: "avatar" | "editor";
}) {
  const profile = grok?.profile;
  if (isGrok(id) && profile?.shape && profile.color) {
    return (
      // The renderer cannot morph every pair of shapes. Start a fresh
      // controller when switching shapes, but keep activity updates live.
      <GrokAvatar
        key={profile.shape}
        shape={profile.shape}
        color={profile.color}
        activity={grok?.activity}
        animate={animate}
        interactive={interactive}
      />
    );
  }
  const fallback = `/agent-icons/${isGrok(id) ? "grok" : isDot(id) ? "dot" : isFoChat(id) ? "fo" : id}.png`;
  if (isDot(id)) {
    const appearance = dotPreview !== undefined ? dotPreview.appearance : dot?.appearance;
    const avatarSrc = dotPreview?.avatar ?? dot?.avatar;
    const activityKind =
      dotActivity ?? (dotTyping ? OrbitActivityKind.Working : OrbitActivityKind.None);
    return (
      <DotCharacter
        appearance={appearance}
        avatarSrc={avatarSrc}
        fallbackSrc={fallback}
        activityKind={activityKind}
        presentation={presentation}
        live={
          live3d ||
          presentation === "editor" ||
          (animate && activityKind !== OrbitActivityKind.None)
        }
        interactive={live3d && presentation === "avatar"}
        dataAgent={id}
        dataResponding={Boolean(dotTyping && animate)}
      />
    );
  }
  return (
    <img className="mossline-avatar" data-agent={id} src={fallback} alt="" draggable={false} />
  );
}

const noSubmission = {};

/** Key every transcript entry by its unique ID so duplicate messages never collide. */
function keyOf(entry: Entry) {
  return entry.id;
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
  if (files.length) {
    return {
      id: entry.id,
      createdAt: entry.timestamp ?? "",
      role: entry.self ? "user" : "assistant",
      status: "complete",
      parts: [
        ...(files.includes(text) || !text.trim() ? [] : [{ type: "text" as const, text }]),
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

const COMPOSER_MAX_HEIGHT = 220;
const COMPOSER_MAX_CHARS = 10000;
const COMPOSER_WARN_CHARS = 8500;

function formatMiB(bytes: number) {
  return Number((bytes / (1024 * 1024)).toFixed(1));
}

function DraftIndicator({ drafts, draftKey }: { drafts: Drafts; draftKey: string }) {
  const value = useDraft(drafts, draftKey);
  return value.trim() ? (
    <span className="mossline-draft-dot" title="Unsent draft" aria-hidden="true" />
  ) : null;
}

function Composer({
  agentId,
  name,
  drafts,
  draftKey,
  submit,
  blocked,
  notice,
  micDenied,
  mode,
  placeholder,
  attachment,
  attachmentLimit,
  attachmentHelp,
  setAttachment,
  voiceStatus,
  cancelSending,
}: {
  agentId: string;
  name: string;
  drafts: Drafts;
  draftKey: string;
  submit: (event: FormEvent) => void;
  blocked: boolean;
  notice?: string;
  micDenied?: boolean;
  mode: "sample" | "live";
  placeholder: string;
  attachment?: File;
  attachmentLimit?: number;
  attachmentHelp?: string;
  setAttachment: (file?: File) => void;
  voiceStatus?: VoiceStatus;
  cancelSending?: () => void;
}) {
  const value = useDraft(drafts, draftKey);
  const setValue = useCallback((text: string) => drafts.write(draftKey, text), [drafts, draftKey]);
  const field = useRef<HTMLTextAreaElement>(null);
  const box = useRef<HTMLDivElement>(null);
  const picker = useRef<HTMLInputElement>(null);
  const dragDepth = useRef(0);
  const valueRef = useRef(value);
  valueRef.current = value;
  const [attachOpen, setAttachOpen] = useState(false);
  const [attachmentError, setAttachmentError] = useState("");
  const [dragOver, setDragOver] = useState(false);
  const [previewUrl, setPreviewUrl] = useState<string | null>(null);
  const closeAttach = useCallback(() => setAttachOpen(false), []);
  const showAttach = Boolean(attachmentLimit || attachmentHelp);
  useDismiss(box, attachOpen, closeAttach);

  const appendTranscript = useCallback(
    (spoken: string) => {
      const clean = spoken.trim();
      if (!clean) return;
      const current = valueRef.current;
      const next = current.trim() ? `${current.trimEnd()} ${clean}` : clean;
      setValue(next.slice(0, COMPOSER_MAX_CHARS));
      requestAnimationFrame(() => field.current?.focus());
    },
    [setValue],
  );
  const dictation = useDictation({ agentId, mode, onTranscript: appendTranscript });
  const activeNotice = (dictation.status === "error" ? dictation.error : undefined) || notice;
  const showMicSettings = Boolean(
    (dictation.status === "error" && dictation.micDenied) || micDenied,
  );
  const inVoiceCall =
    voiceStatus === "connecting" || voiceStatus === "listening" || voiceStatus === "speaking";

  useEffect(() => {
    if (!attachment?.type.startsWith("image/")) {
      setPreviewUrl(null);
      return;
    }
    const url = URL.createObjectURL(attachment);
    setPreviewUrl(url);
    return () => URL.revokeObjectURL(url);
  }, [attachment]);

  const acceptFile = useCallback(
    (file?: File | null) => {
      if (!file) return false;
      if (!attachmentLimit) {
        if (attachmentHelp) setAttachmentError(attachmentHelp);
        return false;
      }
      if (!file.size || file.size > attachmentLimit) {
        setAttachmentError(`Choose a non-empty file up to ${formatMiB(attachmentLimit)} MiB.`);
        return false;
      }
      setAttachmentError("");
      setAttachment(file);
      field.current?.focus();
      return true;
    },
    [attachmentHelp, attachmentLimit, setAttachment],
  );

  const measure = useCallback(() => {
    const input = field.current;
    const frame = box.current;
    if (!input || !frame) return;
    const expanded = frame.hasAttribute("data-multiline");
    const style = getComputedStyle(input);
    const padding =
      (Number.parseFloat(style.paddingTop) || 0) + (Number.parseFloat(style.paddingBottom) || 0);
    const singleLine = Math.ceil(
      Math.max(
        Number.parseFloat(style.minHeight) || 0,
        (Number.parseFloat(style.lineHeight) || 20) + padding,
      ),
    );
    // A fitted row needs no style writes until it overflows. An expanded
    // draft can shrink, so measure its natural height before deciding.
    if (!expanded && input.clientHeight === singleLine && input.scrollHeight <= singleLine) return;
    input.style.height = "auto";
    // If it still wraps at full width, it cannot fit beside the controls.
    // Otherwise check the compact width to avoid oscillating near the break.
    if (expanded && input.scrollHeight <= singleLine + 1) frame.removeAttribute("data-multiline");
    if (!frame.hasAttribute("data-multiline") && input.scrollHeight > singleLine + 1) {
      frame.setAttribute("data-multiline", "");
    }
    const contentHeight = input.scrollHeight;
    const clamped = Math.min(contentHeight, COMPOSER_MAX_HEIGHT);
    input.style.height = `${clamped}px`;
    input.style.overflowY = contentHeight > COMPOSER_MAX_HEIGHT ? "auto" : "hidden";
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

  const onDragEnter = (event: DragEvent<HTMLFormElement>) => {
    if (!attachmentLimit || !event.dataTransfer?.types.includes("Files")) return;
    event.preventDefault();
    dragDepth.current += 1;
    setDragOver(true);
  };
  const onDragOver = (event: DragEvent<HTMLFormElement>) => {
    if (!attachmentLimit || !event.dataTransfer?.types.includes("Files")) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = "copy";
  };
  const onDragLeave = (event: DragEvent<HTMLFormElement>) => {
    if (!attachmentLimit) return;
    event.preventDefault();
    dragDepth.current = Math.max(0, dragDepth.current - 1);
    if (dragDepth.current === 0) setDragOver(false);
  };
  const onDrop = (event: DragEvent<HTMLFormElement>) => {
    if (!attachmentLimit) return;
    event.preventDefault();
    dragDepth.current = 0;
    setDragOver(false);
    const file = event.dataTransfer?.files?.[0];
    if (file) acceptFile(file);
  };
  const onPaste = (event: ClipboardEvent<HTMLTextAreaElement>) => {
    if (!attachmentLimit) return;
    const directFile = event.clipboardData?.files?.[0];
    if (directFile) {
      event.preventDefault();
      acceptFile(directFile);
      return;
    }
    const items = event.clipboardData?.items;
    if (!items) return;
    for (const item of Array.from(items)) {
      if (item.kind === "file") {
        const pasted = item.getAsFile();
        if (pasted) {
          event.preventDefault();
          acceptFile(pasted);
          return;
        }
      }
    }
  };

  return (
    <form
      className="agent-composer mossline-compose"
      data-drag-over={dragOver || undefined}
      onDragEnter={onDragEnter}
      onDragOver={onDragOver}
      onDragLeave={onDragLeave}
      onDrop={onDrop}
      onSubmit={(event) => {
        closeAttach();
        setAttachmentError("");
        submit(event);
      }}
    >
      {dragOver && (
        <div className="mossline-drop-overlay" aria-hidden="true">
          <span>Drop file to attach</span>
        </div>
      )}
      {attachmentError && (
        <div className="agent-composer-notice" role="status">
          {attachmentError}
        </div>
      )}
      {dictation.status === "recording" && dictation.interim && (
        <div
          className="agent-composer-notice mossline-dictation-preview"
          role="status"
          aria-live="polite"
        >
          <span>{dictation.interim}</span>
        </div>
      )}
      {activeNotice && (
        <div className="agent-composer-notice" role="status">
          <span>{activeNotice}</span>
          {showMicSettings && (
            <button
              type="button"
              className="mossline-inline-action mossline-mic-settings-btn"
              onClick={() => void openMicrophoneSettings().catch(() => {})}
            >
              Open Microphone Settings
            </button>
          )}
          {cancelSending && (
            <button type="button" className="mossline-inline-action" onClick={cancelSending}>
              Cancel
            </button>
          )}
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
            {previewUrl && (
              <img className="mossline-composer-preview" src={previewUrl} alt={attachment.name} />
            )}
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
            onClick={() => {
              if (attachmentLimit) {
                closeAttach();
                setAttachmentError("");
                picker.current?.click();
                return;
              }
              setAttachOpen((open) => !open);
            }}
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
            maxLength={COMPOSER_MAX_CHARS}
            placeholder={placeholder}
            onChange={(event) => setValue(event.currentTarget.value)}
            onPaste={onPaste}
            onKeyDown={(event) => {
              if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) {
                event.preventDefault();
                event.currentTarget.form?.requestSubmit();
              }
            }}
          />
        </div>
        <div className="agent-composer-actions">
          {value.length >= COMPOSER_WARN_CHARS && (
            <span
              className="mossline-char-count"
              data-limit={value.length >= COMPOSER_MAX_CHARS || undefined}
              aria-live="polite"
            >
              {value.length.toLocaleString()} / {COMPOSER_MAX_CHARS.toLocaleString()}
            </span>
          )}
          {dictation.supported &&
            !inVoiceCall &&
            (dictation.status === "recording" ? (
              <div className="mossline-dictation-active">
                <button
                  type="button"
                  className="mossline-dictation-cancel"
                  aria-label="Cancel dictation"
                  onClick={dictation.cancel}
                >
                  <IconCrossSmall size={14} />
                </button>
                <button
                  type="button"
                  className="mossline-dictation-stop"
                  aria-label="Stop dictating and transcribe"
                  onClick={() => void dictation.stop()}
                >
                  <span className="mossline-dictation-bars" aria-hidden="true">
                    {[0.55, 1, 0.78, 0.45].map((weight) => (
                      <i
                        key={weight}
                        style={{
                          transform: `scaleY(${Math.max(0.25, Math.min(1, dictation.level * weight + 0.18))})`,
                        }}
                      />
                    ))}
                  </span>
                  <span className="mossline-dictation-clock">
                    {Math.floor(dictation.elapsed / 60)}:
                    {String(dictation.elapsed % 60).padStart(2, "0")}
                  </span>
                </button>
              </div>
            ) : dictation.status === "transcribing" ? (
              <span
                className="mossline-dictation-busy"
                role="status"
                aria-label="Transcribing speech"
              >
                <Spinner size="sm" />
                <span>Transcribing…</span>
              </span>
            ) : (
              <HoverTip tip="Dictate (speech to text)" compact>
                <button
                  type="button"
                  className="mossline-dictate-btn"
                  aria-label="Dictate message"
                  disabled={blocked}
                  onClick={() => {
                    dictation.clearError();
                    void dictation.start();
                  }}
                >
                  <IconMicrophone size={17} />
                </button>
              </HoverTip>
            ))}
          <button
            type="submit"
            className="agent-composer-send"
            disabled={
              blocked ||
              dictation.status === "recording" ||
              dictation.status === "transcribing" ||
              (!value.trim() && !attachment)
            }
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
          className="mossline-sr"
          tabIndex={-1}
          onChange={(event) => {
            const input = event.currentTarget;
            const file = input.files?.[0];
            input.value = "";
            acceptFile(file);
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
  working,
  scrollPositions,
  scrollKey,
  initialJumpId,
  onJumped,
  unreadStartId,
  failed,
  onRetryFailed,
  onDismissFailed,
  findOpen,
  onCloseFind,
  markPauses,
}: {
  id: AgentId;
  name: string;
  entries: Entry[];
  /** Put a time line where the chat paused for over an hour, not just between days. */
  markPauses?: boolean;
  /** A Dot that is replying right now, and what it says it is doing, if anything. */
  working?: { status: string };
  bots?: Partial<Record<AgentId, GrokPresentation>>;
  /** A live Grok bot's cards and files, when Clovy may act on them. */
  actions?: GrokActions;
  pending?: Pending;
  animate: boolean;
  connection?: Connection;
  grok?: GrokPresentation;
  connect: () => void;
  phase: SyncPhase;
  /** Older messages above the first one shown, loaded as you scroll up to them. */
  olderDot?: {
    loading: boolean;
    exhausted: boolean;
    error?: string;
    load?: () => void;
  };
  syncError?: string;
  retry: () => void;
  scrollPositions?: MutableRefObject<Map<string, number>>;
  scrollKey?: string;
  initialJumpId?: string | null;
  onJumped?: () => void;
  unreadStartId?: string;
  failed?: FailedSend[];
  onRetryFailed?: (failedId: string) => void;
  onDismissFailed?: (failedId: string) => void;
  findOpen?: boolean;
  onCloseFind?: () => void;
}) {
  const scroll = useRef<HTMLDivElement>(null);
  const fade = useScrollFade(scroll);
  const [unseen, setUnseen] = useState(false);
  const [findQuery, setFindQuery] = useState("");
  const [findIndex, setFindIndex] = useState(0);
  const findInput = useRef<HTMLInputElement>(null);
  const flashTimer = useRef<number | null>(null);
  const flashRow = useRef<HTMLElement | null>(null);
  const restoredScroll = useRef(false);
  const items = useMemo(() => groupTranscript(entries), [entries]);
  const quoted = useMemo(() => quotedReplies(entries), [entries]);
  const loaded = useMemo(() => new Set(entries.map((entry) => entry.id)), [entries]);

  const entryItems = useMemo(
    () => items.flatMap((item) => (item.kind === "entry" ? [item.entry] : [])),
    [items],
  );

  const findNeedle = findOpen ? findQuery.trim().toLowerCase() : "";
  const findMatches = useMemo(() => {
    if (!findNeedle) return [];
    const matched: string[] = [];
    for (const entry of entryItems) {
      const text =
        "text" in entry
          ? (entry.displayText ?? entry.text)
          : "approval" in entry
            ? entry.approval
            : "";
      if (text.toLowerCase().includes(findNeedle)) matched.push(entry.id);
    }
    return matched;
  }, [entryItems, findNeedle]);

  /** Bring a message into view and flash it, for a reply's quote, search, or find. */
  const jumpTo = useCallback((targetId: string) => {
    const row = scroll.current?.querySelector(`[data-entry="${CSS.escape(targetId)}"]`);
    if (!(row instanceof HTMLElement)) return false;
    row.scrollIntoView({ block: "center", behavior: prefersReducedMotion() ? "auto" : "smooth" });
    if (flashTimer.current !== null) window.clearTimeout(flashTimer.current);
    flashRow.current?.removeAttribute("data-flash");
    row.removeAttribute("data-flash");
    void row.offsetWidth;
    row.setAttribute("data-flash", "");
    flashRow.current = row;
    flashTimer.current = window.setTimeout(() => {
      row.removeAttribute("data-flash");
      if (flashRow.current === row) flashRow.current = null;
      flashTimer.current = null;
    }, 1600);
    return true;
  }, []);

  useEffect(
    () => () => {
      if (flashTimer.current !== null) window.clearTimeout(flashTimer.current);
      const viewport = scroll.current;
      if (viewport && scrollPositions && scrollKey) {
        const atBottom = viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight <= 24;
        if (atBottom) scrollPositions.current.delete(scrollKey);
        else scrollPositions.current.set(scrollKey, viewport.scrollTop);
      }
    },
    [scrollKey, scrollPositions],
  );

  useEffect(() => {
    if (!findOpen) {
      setFindQuery("");
      setFindIndex(0);
      return;
    }
    findInput.current?.focus();
    findInput.current?.select();
  }, [findOpen]);

  useEffect(() => {
    if (!findNeedle || !findMatches.length) return;
    const clamped = Math.min(findIndex, findMatches.length - 1);
    if (clamped !== findIndex) {
      setFindIndex(clamped);
      return;
    }
    jumpTo(findMatches[clamped]);
  }, [findIndex, findMatches, findNeedle, jumpTo]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: retry jump once target entry renders in transcript.
  useEffect(() => {
    if (!initialJumpId) return;
    if (jumpTo(initialJumpId)) onJumped?.();
  }, [initialJumpId, jumpTo, onJumped, entryItems]);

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
  const lastSeen = seen.current?.last;
  const lastSeenAt = lastSeen ? entryItems.findIndex((entry) => entry.id === lastSeen) : -1;
  // Once a message is marked as arrived it stays marked, so a re-render
  // mid-animation cannot cut its ease-in short.
  const arrived = useRef(new Set<string>()).current;
  const freshEntries =
    seen.current && lastSeenAt >= 0
      ? entryItems.slice(lastSeenAt + 1).filter((entry) => !seen.current?.keys.has(keyOf(entry)))
      : [];
  const freshSelf = freshEntries.some((entry) => "self" in entry && entry.self);
  const freshOther = freshEntries.some((entry) => !("self" in entry && entry.self));
  for (const entry of freshEntries) arrived.add(entry.id);
  const failedCount = failed?.length ?? 0;
  useLayoutEffect(() => {
    const viewport = scroll.current;
    const previous = seen.current;
    seen.current = {
      keys: new Set(entryItems.map(keyOf)),
      first: entryItems[0]?.id,
      last: entryItems.at(-1)?.id,
      height: viewport?.scrollHeight ?? 0,
    };
    if (!items.length && !pending?.id && !failedCount) return;
    if (!viewport) return;
    if (!previous && !restoredScroll.current) {
      restoredScroll.current = true;
      const saved = scrollKey ? scrollPositions?.current.get(scrollKey) : undefined;
      if (saved !== undefined) {
        viewport.scrollTop = saved;
        return;
      }
      viewport.scrollTop = viewport.scrollHeight;
      return;
    }
    const prepended = olderInserted(
      previous && { ...previous, count: previous.keys.size },
      entryItems.map((entry) => entry.id),
    );
    if (prepended && previous) {
      // Older messages went in above: hold what you were reading in place.
      viewport.scrollTop += viewport.scrollHeight - previous.height;
      return;
    }
    if (follow.current || freshSelf) {
      viewport.scrollTop = viewport.scrollHeight;
      if (freshSelf) setUnseen(false);
    } else if (freshOther) {
      setUnseen(true);
    }
  }, [
    items,
    entryItems,
    pending?.id,
    failedCount,
    freshSelf,
    freshOther,
    scrollKey,
    scrollPositions,
  ]);
  useEffect(() => {
    if (!fade.bottom) setUnseen(false);
  }, [fade.bottom]);
  return (
    <div className="mossline-thread-stage">
      {findOpen && (
        <search className="mossline-find-bar" aria-label="Find in conversation">
          <IconMagnifyingGlass size={14} aria-hidden />
          <input
            ref={findInput}
            type="search"
            className="mossline-find-input"
            value={findQuery}
            placeholder="Find in thread…"
            aria-label="Find in thread"
            onChange={(event) => {
              setFindQuery(event.currentTarget.value);
              setFindIndex(0);
            }}
            onKeyDown={(event) => {
              if (event.key === "Escape") {
                event.preventDefault();
                event.stopPropagation();
                onCloseFind?.();
                return;
              }
              if (event.key === "Enter" && findMatches.length) {
                event.preventDefault();
                setFindIndex((current) =>
                  event.shiftKey
                    ? (current - 1 + findMatches.length) % findMatches.length
                    : (current + 1) % findMatches.length,
                );
              }
            }}
          />
          {findNeedle && (
            <span className="mossline-find-count" aria-live="polite">
              {findMatches.length
                ? `${Math.min(findIndex + 1, findMatches.length)} / ${findMatches.length}`
                : "No matches"}
            </span>
          )}
          <button
            type="button"
            className="icon-button mossline-find-step"
            aria-label="Previous match"
            disabled={!findMatches.length}
            onClick={() =>
              setFindIndex((current) => (current - 1 + findMatches.length) % findMatches.length)
            }
          >
            <IconArrowUp size={13} />
          </button>
          <button
            type="button"
            className="icon-button mossline-find-step"
            aria-label="Next match"
            disabled={!findMatches.length}
            onClick={() => setFindIndex((current) => (current + 1) % findMatches.length)}
          >
            <IconArrowDown size={13} />
          </button>
          <button
            type="button"
            className="icon-button mossline-find-step"
            aria-label="Close find"
            onClick={() => onCloseFind?.()}
          >
            <IconCrossSmall size={13} />
          </button>
        </search>
      )}
      <div className="mossline-thread scroll-fade-mask" {...fade.props} ref={scroll}>
        <section className="agent-main" aria-label={`${name} conversation`}>
          <div className="agent-timeline" data-home="true">
            {olderDot && !olderDot.exhausted && (
              <ScrollLoader
                onLoad={olderDot.load}
                loading={olderDot.loading}
                error={olderDot.error}
                label="Loading older messages"
              />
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
                {(phase === "syncing" || phase === "checking") && (
                  <div className="mossline-thread-skeleton" aria-hidden="true">
                    <div className="mossline-skeleton-row mossline-skeleton-row-self">
                      <span className="mossline-skeleton mossline-skeleton-bubble" />
                    </div>
                    <div className="mossline-skeleton-row">
                      <span className="mossline-skeleton mossline-skeleton-line" />
                      <span className="mossline-skeleton mossline-skeleton-line mossline-skeleton-line-md" />
                      <span className="mossline-skeleton mossline-skeleton-line mossline-skeleton-line-sm" />
                    </div>
                    <div className="mossline-skeleton-row mossline-skeleton-row-self">
                      <span className="mossline-skeleton mossline-skeleton-bubble mossline-skeleton-bubble-sm" />
                    </div>
                  </div>
                )}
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
              const separator = day &&
                previousDate &&
                (day !== clovyHomeDayKey(previousDate) ||
                  (markPauses && slackTimeBreak(previousDate, createdAt))) && (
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
                      highlight={findNeedle ? findQuery.trim() : undefined}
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
              const unreadDivider =
                unreadStartId && item.kind === "entry" && item.entry.id === unreadStartId ? (
                  <div className="mossline-unread-divider">
                    <span>New messages</span>
                  </div>
                ) : null;
              return (
                <Fragment key={item.kind === "entry" ? item.entry.id : item.id}>
                  {separator}
                  {unreadDivider}
                  {row}
                </Fragment>
              );
            })}
            {failed?.map((item) => (
              <div key={item.id} className="mossline-failed-send" role="alert">
                <div className="mossline-failed-send-bubble">
                  {item.text && <p>{item.text}</p>}
                  {item.attachmentName && (
                    <span className="mossline-failed-send-file">{item.attachmentName}</span>
                  )}
                </div>
                <div className="mossline-failed-send-meta">
                  <span>{item.error || "Message not delivered"}</span>
                  {onRetryFailed && (
                    <button
                      type="button"
                      className="mossline-inline-action"
                      onClick={() => onRetryFailed(item.id)}
                    >
                      Retry
                    </button>
                  )}
                  {onDismissFailed && (
                    <button
                      type="button"
                      className="mossline-inline-action mossline-inline-dismiss"
                      onClick={() => onDismissFailed(item.id)}
                    >
                      Dismiss
                    </button>
                  )}
                </div>
              </div>
            ))}
            <AgentThinking
              variant="typing-bubble"
              visible={Boolean(pending || working)}
              animate={animate}
              status={pending?.state === "queued" ? undefined : working?.status || undefined}
              label={
                pending?.state === "queued"
                  ? "Queued"
                  : pending?.state === "sending"
                    ? "Sending…"
                    : working?.status || "Waiting for reply"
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

/** One agent as the search prompt needs it, snapshotted when the prompt opens. */
type SearchAgent = {
  id: AgentId;
  label: string;
  meta: string;
  /** Lowered alias, so a keystroke never re-lowers it. */
  aliasLower: string;
  /** Lowered "name channel", the text the agent filter searches. */
  nameChannelLower: string;
  icon: ReactNode;
  thread: Entry[];
};

/**
 * The Ctrl+K prompt, owning its typed query. Keeping the query here (not in
 * Mossline) means each character re-renders only this prompt: the sidebar and
 * the open thread behind it stay put. Threads are lowered once per snapshot
 * (see indexThread); a keystroke is then just includes() over cached strings.
 */
function SearchPrompt({
  agents,
  slackThreads,
  slackUnreadTotal,
  foAccount,
  sidebarCollapsed,
  viewerLabel,
  viewing,
  inputRef,
  onClose,
  onOpenAgent,
  onOpenMessage,
  onOpenSlack,
  onOpenSlackThread,
  onNewFoChat,
  onFoHistory,
  onConnect,
  onNewGroup,
  onSettings,
  onToggleTheme,
  onToggleSidebar,
  onShowViewer,
  onCloseViewer,
  onOpenShortcuts,
}: {
  agents: SearchAgent[];
  slackThreads: SlackThread[];
  slackUnreadTotal: number;
  foAccount: boolean;
  sidebarCollapsed: boolean;
  viewerLabel?: string;
  viewing: boolean;
  inputRef: RefObject<HTMLInputElement>;
  onClose: (restoreFocus: boolean) => void;
  onOpenAgent: (id: AgentId) => void;
  onOpenMessage: (id: AgentId, entryId: string) => void;
  onOpenSlack: () => void;
  onOpenSlackThread: (thread: SlackThread) => void;
  onNewFoChat: () => void;
  onFoHistory: () => void;
  onConnect: (id: AgentId) => void;
  onNewGroup: () => void;
  onSettings: () => void;
  onToggleTheme: () => void;
  onToggleSidebar: () => void;
  onShowViewer: () => void;
  onCloseViewer: () => void;
  onOpenShortcuts: () => void;
}) {
  const [query, setQuery] = useState("");
  const [activeResult, setActiveResult] = useState(0);
  const indexedAgents = useMemo(
    () => agents.map((agent) => ({ ...agent, indexed: indexThread(agent.thread) })),
    [agents],
  );
  const indexedSlack = useMemo(
    () => slackThreads.map((thread) => ({ thread, lower: thread.text.toLowerCase() })),
    [slackThreads],
  );

  const { searchGroups, searchItems } = useMemo(() => {
    const needle = query.trim().toLowerCase();
    const groupsOut: CommandPromptGroup[] = [];

    const agentItems: CommandPromptItem[] = indexedAgents
      .filter(
        (agent) =>
          !needle ||
          agent.aliasLower.includes(needle) ||
          agent.nameChannelLower.includes(needle) ||
          threadMatchesNeedle(agent.indexed, needle),
      )
      .map((agent) => ({
        id: `agent:${agent.id}`,
        label: agent.label,
        meta: agent.meta,
        searchText: "",
        icon: agent.icon,
        action: () => onOpenAgent(agent.id),
      }));
    if (!needle || "instinct slack threads".includes(needle)) {
      agentItems.push({
        id: "agent:instinctSlack",
        label: "Instinct · Slack",
        meta: slackUnreadTotal > 0 ? `${slackUnreadTotal} unread` : "Slack",
        searchText: "",
        icon: <Avatar id="instinct" />,
        action: onOpenSlack,
      });
    }
    if (agentItems.length) groupsOut.push({ title: "Agents", items: agentItems });

    if (needle.length >= 2) {
      const messageItems: CommandPromptItem[] = [];
      for (const agent of indexedAgents) {
        const { indexed } = agent;
        for (let i = indexed.length - 1; i >= 0 && messageItems.length < 8; i -= 1) {
          const { entry, messageText: text, messageLower: lower } = indexed[i];
          if (!text) continue;
          const at = lower.indexOf(needle);
          if (at < 0) continue;
          const start = Math.max(0, at - 24);
          const snippet = `${start > 0 ? "…" : ""}${text.slice(start, start + 96).replace(/\s+/g, " ")}${start + 96 < text.length ? "…" : ""}`;
          messageItems.push({
            id: `msg:${agent.id}:${entry.id}`,
            label: snippet,
            meta: agent.label,
            searchText: "",
            icon: agent.icon,
            action: () => onOpenMessage(agent.id, entry.id),
          });
        }
        if (messageItems.length >= 8) break;
      }
      if (messageItems.length) groupsOut.push({ title: "Messages", items: messageItems });

      const slackMatches = indexedSlack
        .filter(({ lower }) => lower.includes(needle))
        .slice(0, 5)
        .map(({ thread }) => ({
          id: `slack:${thread.id}`,
          label: thread.text.replace(/\s+/g, " ").slice(0, 96) || "Slack thread",
          meta: thread.replies > 0 ? `${thread.replies} replies` : "Slack",
          searchText: "",
          icon: <Avatar id="instinct" />,
          action: () => onOpenSlackThread(thread),
        }));
      if (slackMatches.length) groupsOut.push({ title: "Slack threads", items: slackMatches });
    }

    const actions: CommandPromptItem[] = [
      ...(foAccount
        ? [
            {
              id: "action:new-fo",
              label: "New Fo chat",
              meta: "Fo",
              searchText: "new fo chat start conversation",
              icon: <IconPlusSmall size={16} />,
              action: onNewFoChat,
            },
            {
              id: "action:fo-history",
              label: "View all Fo chats",
              meta: "Fo",
              searchText: "view all fo history chats",
              icon: <IconDotGrid1x3Horizontal size={16} />,
              action: onFoHistory,
            },
          ]
        : []),
      {
        id: "action:add-dot",
        label: "Add Dot account",
        meta: "ChatGPT",
        searchText: "add dot account chatgpt connect new",
        icon: <IconPlusSmall size={16} />,
        action: () => onConnect("dot"),
      },
      {
        id: "action:add-grok",
        label: "Add Grok account",
        meta: "Grok Bot",
        searchText: "add grok bot account connect new",
        icon: <IconPlusSmall size={16} />,
        action: () => onConnect("grok"),
      },
      {
        id: "action:add-fo",
        label: "Add Fo account",
        meta: "Fo",
        searchText: "add fo wajo account connect new",
        icon: <IconPlusSmall size={16} />,
        action: () => onConnect("fo"),
      },
      {
        id: "action:new-group",
        label: "New group",
        meta: "Sidebar",
        searchText: "new group folder organize agents",
        icon: <IconPlusSmall size={16} />,
        action: onNewGroup,
      },
      {
        id: "action:settings",
        label: "Settings",
        meta: primaryShortcutLabel(","),
        searchText: "settings preferences connections accounts",
        icon: <IconSettingsGear4 size={16} />,
        action: onSettings,
      },
      {
        id: "action:theme",
        label:
          document.documentElement.dataset.theme === "dark"
            ? "Switch to light theme"
            : "Switch to dark theme",
        meta: "Appearance",
        searchText: "theme dark light appearance mode",
        icon: <IconSettingsGear4 size={16} />,
        action: onToggleTheme,
      },
      {
        id: "action:sidebar",
        label: sidebarCollapsed ? "Show sidebar" : "Hide sidebar",
        meta: primaryShortcutLabel("B"),
        searchText: "sidebar toggle show hide collapse",
        icon: <SidebarToggleGlyph />,
        action: onToggleSidebar,
      },
      ...(viewerLabel
        ? [
            {
              id: "action:computer",
              label: viewing ? "Close computer view" : `Open ${viewerLabel}`,
              meta: `${primaryShortcutLabel("⇧B")}`,
              searchText: "computer browser viewer screen",
              icon: <IconStudioDisplay size={16} />,
              action: viewing ? onCloseViewer : onShowViewer,
            },
          ]
        : []),
      {
        id: "action:shortcuts",
        label: "Keyboard shortcuts",
        meta: primaryShortcutLabel("/"),
        searchText: "keyboard shortcuts hotkeys help keys",
        icon: <IconMagnifyingGlass size={15} />,
        action: onOpenShortcuts,
      },
    ].filter(
      (item) =>
        !needle || item.label.toLowerCase().includes(needle) || item.searchText.includes(needle),
    );
    if (actions.length) groupsOut.push({ title: "Actions", items: actions });

    return {
      searchGroups: groupsOut,
      searchItems: groupsOut.flatMap((group) => group.items),
    };
  }, [
    query,
    indexedAgents,
    indexedSlack,
    slackUnreadTotal,
    foAccount,
    sidebarCollapsed,
    viewerLabel,
    viewing,
    onOpenAgent,
    onOpenMessage,
    onOpenSlack,
    onOpenSlackThread,
    onNewFoChat,
    onFoHistory,
    onConnect,
    onNewGroup,
    onSettings,
    onToggleTheme,
    onToggleSidebar,
    onShowViewer,
    onCloseViewer,
    onOpenShortcuts,
  ]);

  const handleClose = useCallback(() => onClose(true), [onClose]);
  const handleSelect = useCallback(
    (item: CommandPromptItem) => {
      onClose(false);
      item.action();
    },
    [onClose],
  );

  return (
    <CommandPrompt
      inputRef={inputRef}
      placeholder="Search agents, messages, or actions…"
      query={query}
      groups={searchGroups}
      items={searchItems}
      activeIndex={Math.min(activeResult, Math.max(0, searchItems.length - 1))}
      onQueryChange={(value) => {
        setQuery(value);
        setActiveResult(0);
      }}
      onActiveIndexChange={setActiveResult}
      onClose={handleClose}
      onSelect={handleSelect}
    />
  );
}

export function Mossline() {
  const nativeTitlebar = isTauri() && isMacLikePlatform();
  const [view, setView] = useState<View>("instinct");
  // Settings opens as a dialog over whatever you were looking at.
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [agentPanel, setAgentPanel] = useState<"editor" | "computer" | null>(null);
  const [lastAgent, setLastAgent] = useState<AgentId>("instinct");
  const [narrowChat, setNarrowChat] = useState(false);
  const [narrowLayout, setNarrowLayout] = useState(() => matchMedia("(max-width: 620px)").matches);
  const [sidebarWidth, setSidebarWidth] = useState(SIDEBAR_DEFAULT_WIDTH);
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  const [sidebarResizing, setSidebarResizing] = useState(false);
  const [sidebarTransition, setSidebarTransition] = useState<"none" | "smooth">("none");
  const [searchOpen, setSearchOpen] = useState(false);
  const [inspectorOpen, setInspectorOpen] = useState(false);
  const [findOpen, setFindOpen] = useState(false);
  const [shortcutsOpen, setShortcutsOpen] = useState(false);
  const [jumpTarget, setJumpTarget] = useState<{ agent: AgentId; entryId: string } | null>(null);
  const [unreadDivider, setUnreadDivider] = useState<{ agent: AgentId; entryId: string } | null>(
    null,
  );
  const scrollPositions = useRef(new Map<string, number>());
  const recheckTimer = useRef<number | null>(null);
  const [aliases, setAliases] = useState<Partial<Record<AgentId, string>>>(() =>
    localValue("agentAliases", {}),
  );
  const [appearance, setAppearance] = useState<Appearance>(() =>
    localValue("appearance", "system"),
  );
  const [showOrb, setShowOrb] = useState(() => localValue("showOrb", true));
  // Service families fold under their own name; your groups under groupFoldKey().
  const [folds, setFolds] = useState<Partial<Record<SidebarFamily | string, boolean>>>(() =>
    localValue("sidebarFolds", {}),
  );
  const [groups, setGroups] = useState<AgentGroup[]>(() =>
    savedGroups(localValue<unknown>("agentGroups", null)),
  );
  const [renaming, setRenaming] = useState<string | null>(null);
  const [rowMenu, setRowMenu] = useState<
    | { kind: "agent"; id: AgentId; anchor: HTMLElement }
    | { kind: "group"; id: string; anchor: HTMLElement }
    | { kind: "fo"; id: FoChatId; pinned: boolean; anchor: HTMLElement }
    | null
  >(null);
  const [peek, setPeek] = useState<{ key: string; anchor: HTMLElement } | null>(null);
  const peekTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const agentList = useRef<HTMLElement>(null);
  // Only the agent list scrolls; it fades at an edge with more beyond it.
  const agentFade = useScrollFade(agentList);
  const renameCancelled = useRef(false);
  const closeRowMenu = useCallback(() => setRowMenu(null), []);
  useDismiss(null, rowMenu !== null, closeRowMenu, { pointerEvent: "click" });
  const [drafts] = useState(() =>
    createDrafts(localValue("drafts", {}), (values) => saveValue("drafts", values)),
  );
  const [attachments, setAttachments] = useState<Partial<Record<string, File>>>({});
  const [linked, setLinked] = useState<AgentId[]>(() => localValue("sampleLinked", []));
  const [sampleUnread, setSampleUnread] = useState<AgentId[]>(["fo", "dot"]);
  const [provider, setProvider] = useState<Provider | null>(null);
  const [foNotice, setFoNotice] = useState("");
  const search = useRef<HTMLInputElement>(null);
  const searchInput = useRef<HTMLInputElement>(null);
  const browserButton = useRef<HTMLButtonElement>(null);
  const sidebarButton = useRef<HTMLButtonElement>(null);
  const active = pages.includes(view) ? lastAgent : (view as AgentId);
  const closeEditor = useCallback(() => {
    setAgentPanel((current) => (current === "editor" ? null : current));
  }, []);
  const openSearch = useCallback(() => {
    setShortcutsOpen(false);
    setSearchOpen(true);
  }, []);
  const closeSearch = useCallback(
    (restoreSearchFocus = true) => {
      setSearchOpen(false);
      if (restoreSearchFocus) {
        (sidebarCollapsed ? sidebarButton.current : search.current)?.focus();
      }
    },
    [sidebarCollapsed],
  );
  useEffect(
    () => () => {
      clearTimeout(peekTimer.current);
      if (recheckTimer.current !== null) window.clearTimeout(recheckTimer.current);
    },
    [],
  );
  const inbox = useInbox(
    active,
    pages.includes(view) || (narrowLayout && !narrowChat) ? null : (view as AgentId),
  );
  const slack = useSlackInbox(
    inbox.mode,
    view === "instinctSlack" && (!narrowLayout || narrowChat),
  );
  // Slack's threads and Fo's chats each keep their own tabs, as browser tabs.
  const slackTabs = useThreadTabs("slack");
  const foTabs = useThreadTabs("fo");
  // The open Slack thread is always the current tab's.
  const slackTarget = slackTabs.current.target ?? undefined;
  useEffect(() => {
    if (view === "instinctSlack" && slack.selected !== slackTarget) slack.select(slackTarget);
  }, [view, slackTarget, slack.selected, slack.select]);
  // Tabs carry each thread's latest name.
  const { retitle: retitleSlack } = slackTabs;
  useEffect(() => {
    const titles = new Map(slack.threads.map((thread) => [thread.id, slackThreadTitle(thread)]));
    retitleSlack((target) => titles.get(target));
  }, [slack.threads, retitleSlack]);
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
    if (!shortcutsOpen) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        setShortcutsOpen(false);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [shortcutsOpen]);

  function open(id: AgentId, focusDraft = false) {
    // With your Fo account, Fo is one row whose chats live in its tabs.
    if (id === "fo" && foAccount) {
      const tab = activeTab(foTabs.state);
      showFo(tab.target, tab.title);
      return;
    }
    // Capture the first unread reply before markRead clears the marker.
    const marker = inbox.mode === "live" ? inbox.readMarkers[id] : undefined;
    if (marker?.unread && marker.read) {
      const entries = inbox.messages(id);
      const readId = marker.read.id;
      const readAt = entries.findIndex((entry) => entry.id === readId);
      const firstUnread =
        readAt >= 0
          ? entries.slice(readAt + 1).find((entry) => "self" in entry && !entry.self)
          : undefined;
      setUnreadDivider(firstUnread ? { agent: id, entryId: firstUnread.id } : null);
    } else {
      setUnreadDivider(null);
    }
    setFindOpen(false);
    setSettingsOpen(false);
    setAgentPanel(null);
    setLastAgent(id);
    setView(id);
    setNarrowChat(true);
    setProvider(null);
    setSampleUnread((current) => current.filter((value) => value !== id));
    if (focusDraft) {
      window.requestAnimationFrame(() => {
        const input = document.getElementById("mossline-draft");
        if (input instanceof HTMLTextAreaElement) input.focus();
      });
    }
  }

  async function newFoChat() {
    setFoNotice("");
    try {
      const chat = await inboxRequest<FoChat>("/api/fo/chats", {});
      inbox.openFoChat(chat);
      foTabs.set((tabs) => openTarget(tabs, chat.id, chat.name));
      open(chat.id, true);
      inbox.recheck();
    } catch (error) {
      setFoNotice(error instanceof Error ? error.message : "Fo did not start a new chat.");
    }
  }

  async function pinFoChat(id: FoChatId, pinned: boolean) {
    setFoNotice("");
    try {
      await inboxRequest(`/api/fo/chats/${id}/pin`, { pinned });
      inbox.recheck();
    } catch (error) {
      setFoNotice(error instanceof Error ? error.message : "Fo did not change that pin.");
    }
  }

  function foHistory() {
    setAgentPanel(null);
    setProvider(null);
    setView("foHistory");
    setNarrowChat(true);
  }

  /** A Fo tab's chat, or Fo's list of chats for a new tab. */
  function showFo(target: string | null, title?: string) {
    if (!target) {
      foHistory();
      return;
    }
    const id = target as FoChatId;
    inbox.openFoChat(
      foChats.find((chat) => chat.id === id) ?? { id, name: title || "Fo chat", pinned: false },
    );
    open(id);
  }

  /** Change a place's tabs and show whatever tab ends up current. */
  function changeTabs(place: "slack" | "fo", change: (tabs: ThreadTabs) => ThreadTabs) {
    const tabs = place === "slack" ? slackTabs : foTabs;
    const next = change(tabs.state);
    if (next === tabs.state) return;
    tabs.set(next);
    const shown = activeTab(next);
    if (place === "slack") slack.select(shown.target ?? undefined);
    else showFo(shown.target, shown.title);
  }
  const changeTabsRef = useRef(changeTabs);
  changeTabsRef.current = changeTabs;

  const [reporting, setReporting] = useState(false);
  // Agent kinds the reporter can pick in "Report a bug", connected ones only.
  const reportAgents = useMemo(() => {
    const kinds: [string, string][] = [
      ["dot", "Dot"],
      ["grok", "Grok"],
      ["fo", "Fo"],
      ["instinct", "Instinct"],
      ["boardy", "Boardy"],
      ["slack", "Slack"],
    ];
    const ready = Object.entries(inbox.connections)
      .filter(([, state]) => state?.ready)
      .map(([id]) => id.split("-")[0]);
    return kinds.filter(([kind]) => ready.includes(kind)).map(([, label]) => label);
  }, [inbox.connections]);

  function settings() {
    setAgentPanel(null);
    setProvider(null);
    setSettingsOpen(true);
  }

  function connect(id: AgentId) {
    settings();
    setProvider(
      isDot(id) ? "dot" : isGrok(id) ? "grok" : id === "fo" || isFoChat(id) ? "fo" : "imessage",
    );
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
    const original = drafts.read(key);
    const message = original.trim();
    const file = attachments[key];
    if ((!message && !file) || blocked) return;
    drafts.write(key, "");
    if (file) setAttachments((current) => ({ ...current, [key]: undefined }));
    if (!(await inbox.send(active, message, file))) {
      if (file) {
        setAttachments((current) => (current[key] ? current : { ...current, [key]: file }));
      }
      if (!drafts.read(key)) drafts.write(key, original);
    }
  }

  const connection = inbox.connections[active];
  const sync = inbox.sync[active];
  const usingLive = inbox.mode === "live";
  const bots = usingLive ? inbox.grokBots : [];
  const dot = usingLive ? connection?.dotProfile : undefined;
  const grok = usingLive ? inbox.grok : {};
  const activity = grok[active]?.activity;
  // With your Fo account, Fo is a group of your Fo chats instead of one
  // iMessage row.
  const foAccount = usingLive && usingFoAccount(inbox.fo);
  const foChats: FoChat[] = foAccount ? (inbox.fo?.chats ?? []) : [];
  const named = [...bots, ...foChats];
  const info = agentInfo(active, named, dot);
  const name = aliases[active] || info.name;
  const responding = isDot(active) && inbox.dotTyping[active];
  /** What a replying Dot says it is doing ("🔍 Searching the web"), as ChatGPT shows it. */
  const workingText = (id: AgentId) => {
    if (!isDot(id) || !inbox.dotTyping[id]) return "";
    const status = inbox.dotWorkingStatus[id];
    return (status?.text || status?.shortText || "").trim();
  };
  const activeWorking = workingText(active);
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
    clearEditorProfileCache();
    setLastAgent(goneDot);
    setView((current) => (isDot(current as AgentId) ? goneDot : current));
  }, [goneDot]);
  // Switching Fo's route, or signing out, takes its chats away; land on Fo.
  const goneFo = !foAccount && isFoChat(lastAgent) ? ("fo" as const) : undefined;
  useEffect(() => {
    if (!goneFo) return;
    setLastAgent(goneFo);
    setView((current) => (current === "fo" || isFoChat(current as AgentId) ? goneFo : current));
  }, [goneFo]);
  /** Which place's tabs the strip shows, if the open view has them. */
  const tabPlace: "slack" | "fo" | null =
    view === "instinctSlack"
      ? "slack"
      : foAccount && (view === "foHistory" || isFoChat(view as AgentId))
        ? "fo"
        : null;
  // A Fo chat opened any other way (search, a notification) gets its tab, and
  // Fo's list shows on a list tab; the Fo row itself goes to Fo's tabs.
  const syncFoTabs = useRef(() => {});
  syncFoTabs.current = () => {
    if (!foAccount) return;
    if (view === "fo") open("fo");
    else if (isFoChat(view as AgentId)) {
      const name = foChats.find((chat) => chat.id === view)?.name;
      foTabs.set((tabs) =>
        activeTab(tabs).target === view ? tabs : openTarget(tabs, view as string, name),
      );
    } else if (view === "foHistory") {
      foTabs.set((tabs) => (activeTab(tabs).target === null ? tabs : newTab(tabs)));
    }
  };
  // biome-ignore lint/correctness/useExhaustiveDependencies: runs when the view or Fo's route changes; the ref holds the latest state.
  useEffect(() => syncFoTabs.current(), [view, foAccount]);
  // Tab shortcuts while a place with tabs is open: ⌘T, ⌘] and ⌘[. (⌘W stays the
  // window's own Close, from the app menu.)
  useEffect(() => {
    if (!tabPlace) return;
    const handle = (event: KeyboardEvent) => {
      if (event.defaultPrevented || !isPrimaryShortcut(event) || event.altKey) return;
      const change =
        event.key.toLowerCase() === "t" && !event.shiftKey
          ? newTab
          : event.key === "]" || event.key === "}"
            ? (tabs: ThreadTabs) => cycleTabs(tabs, 1)
            : event.key === "[" || event.key === "{"
              ? (tabs: ThreadTabs) => cycleTabs(tabs, -1)
              : null;
      if (!change) return;
      event.preventDefault();
      changeTabsRef.current(tabPlace, change);
    };
    window.addEventListener("keydown", handle);
    return () => window.removeEventListener("keydown", handle);
  }, [tabPlace]);

  // Groups, folds and agents arriving change the list's height without a
  // scroll, so the edge fades are measured again.
  const agentCount = allIds.length;
  const updateAgentFade = agentFade.update;
  // biome-ignore lint/correctness/useExhaustiveDependencies: these change the list's height, which is the point.
  useEffect(() => updateAgentFade(), [updateAgentFade, groups, folds, agentCount]);

  // Your groups. Every change is saved at once, like fold choices.
  function updateGroups(next: AgentGroup[]) {
    setGroups(next);
    saveValue("agentGroups", next);
  }
  function unfold(key: string) {
    setFolds((current) => {
      if (current[key] === false) return current;
      const next = { ...current, [key]: false };
      saveValue("sidebarFolds", next);
      return next;
    });
  }
  /** Start a group around one agent and put its name up for editing. */
  function startGroup(id: AgentId) {
    const group = crypto.randomUUID().slice(0, 8);
    updateGroups(createGroup(groups, group, NEW_GROUP_NAME, [id]));
    unfold(groupFoldKey(group));
    setRenaming(group);
  }
  /** An empty group at the end of yours, with its name up for editing. */
  function newGroup() {
    const group = crypto.randomUUID().slice(0, 8);
    updateGroups(createGroup(groups, group, NEW_GROUP_NAME, []));
    unfold(groupFoldKey(group));
    setRenaming(group);
  }
  function dropAgent(id: AgentId, target: DropTarget) {
    if (target.kind === "new") startGroup(id);
    else if (target.kind === "out") updateGroups(ungroup(groups, id));
    else {
      const members = groups.find((group) => group.id === target.group)?.members ?? [];
      const at = target.before ? members.indexOf(target.before) : -1;
      updateGroups(moveToGroup(groups, id, target.group, at < 0 ? undefined : at));
    }
  }
  const {
    dragging,
    target: dropTarget,
    rowProps,
    rearrange,
  } = useAgentDrag({
    list: agentList,
    // A Fo chat is a conversation, not an agent: it stays in Fo's group.
    canDrag: (id) => !isFoChat(id),
    groupOf: (id) => groupOf(groups, id)?.id,
    drop: dropAgent,
  });

  /** What an agent is doing now, from the signals each service gives. */
  const activityOf = (id: AgentId): AgentActivity => {
    if (!usingLive) return "idle";
    if (isGrok(id)) {
      const state = grok[id]?.activity;
      return state === "working" || state === "waiting" ? state : "idle";
    }
    if (isDot(id) && inbox.dotTyping[id]) return "working";
    return inbox.connections[id]?.responding ? "working" : "idle";
  };
  const activityRank: Record<AgentActivity, number> = { waiting: 0, working: 1, idle: 2 };
  const viewerLabel = canWatchDot
    ? "Your Dot’s browser"
    : canWatchGrok
      ? "Shared Grok computer"
      : undefined;
  const viewing = agentPanel === "computer" && Boolean(viewerLabel);
  const editorPresence = usePresence(agentPanel === "editor");
  const editorAgentRef = useRef<AgentId>(active);
  if (agentPanel === "editor") editorAgentRef.current = active;
  const editorAgent = editorPresence.closing ? editorAgentRef.current : active;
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
    agentInfo(id, named, usingLive ? inbox.connections[id]?.dotProfile : undefined);

  const toggleSidebar = useCallback(() => {
    setSidebarTransition("smooth");
    setSidebarCollapsed((collapsed) => {
      if (collapsed) {
        setSidebarWidth((width) =>
          Math.min(sidebarMaxWidth(), Math.max(width, SIDEBAR_DEFAULT_WIDTH)),
        );
      }
      return !collapsed;
    });
  }, []);

  const toggleTheme = useCallback(() => {
    const darkNow = document.documentElement.dataset.theme === "dark";
    const next: Appearance = darkNow ? "light" : "dark";
    setAppearance(next);
    saveValue("appearance", next);
  }, []);

  const openInstinctSlack = useCallback(() => {
    setFindOpen(false);
    setAgentPanel(null);
    setView("instinctSlack");
    setNarrowChat(true);
  }, []);

  // Snapshot for the search prompt: labels, lowered alias/name text, icons and
  // threads, taken once per Mossline render while it is open. The prompt owns
  // the typed query, so this is not rebuilt per character.
  const searchAgents: SearchAgent[] = searchOpen
    ? allIds.map((id) => {
        const info = identity(id);
        return {
          id,
          label: aliases[id] || info.name,
          meta: info.channel,
          aliasLower: aliases[id]?.toLowerCase() ?? "",
          nameChannelLower: `${info.name} ${info.channel}`.toLowerCase(),
          icon: <Avatar id={id} dot={inbox.connections[id]?.dotProfile} grok={grok[id]} />,
          thread: inbox.messages(id),
        };
      })
    : [];

  const rename = (label: string) => {
    const next = { ...aliases, [editorAgent]: label || undefined };
    setAliases(next);
    saveValue("agentAliases", next);
  };
  const editorConnection = inbox.connections[editorAgent];
  const editorDot = usingLive ? editorConnection?.dotProfile : undefined;
  const editorInfo = agentInfo(editorAgent, named, editorDot);
  const editorName = aliases[editorAgent] || editorInfo.name;
  // Dot and Grok rename at the provider; iMessage and Slack agents only in Clovy.
  const editorTarget: EditorTarget =
    usingLive && isDot(editorAgent) && editorConnection?.dotComputer
      ? { kind: "dot", route: editorAgent }
      : usingLive && isGrok(editorAgent) && editorConnection?.ready && editorConnection.feed
        ? { kind: "grok", route: editorAgent }
        : { kind: "local" };
  const profileSaved = () => {
    inbox.recheck();
    // Agent Hub reads Dot's new name and picture from ChatGPT again in the background.
    if (isDot(editorAgent)) {
      if (recheckTimer.current !== null) window.clearTimeout(recheckTimer.current);
      recheckTimer.current = window.setTimeout(() => {
        recheckTimer.current = null;
        inbox.recheck();
      }, 4000);
    }
  };
  const phase = usingLive ? conversationPhase(connection, sync, inbox.serviceNotice) : "ready";
  const ready = !usingLive || Boolean(connection?.ready && sync?.messages && !inbox.serviceNotice);
  const syncError = inbox.serviceNotice || sync?.error;
  // A Fo chat is named for its topic; the one you write to is still Fo.
  const recipient = isFoChat(active) ? "Fo" : name;
  const placeholder = ready
    ? `Message ${recipient}…`
    : phase === "setup"
      ? `Connect ${recipient} to send…`
      : syncLabels[phase];
  const currentPending = inbox.pending[active];
  const canVoice =
    usingLive &&
    ready &&
    voiceSupported(active) &&
    (isGrok(active) || (isDot(active) && Boolean(connection?.dotComputer)));
  const voiceStatus: VoiceStatus = voice.agentId === active ? voice.status : "idle";
  const blocked =
    !ready ||
    Boolean(currentPending && (inbox.mode === "sample" || currentPending.state === "sending"));

  /** Replies waiting in a chat you haven't opened since they came in. */
  const unreadCountFor = (id: AgentId): number => {
    if (id === "fo" && foAccount) {
      return foChats.reduce(
        (sum, chat) => sum + (chat.id === view ? 0 : unreadCountFor(chat.id)),
        0,
      );
    }
    if (!usingLive) return sampleUnread.includes(id) ? (sampleUnreadCounts[id] ?? 1) : 0;
    const marker = inbox.readMarkers[id];
    return marker?.unread ? Math.max(1, unreadCount(inbox.messages(id), marker.read)) : 0;
  };

  // The menu bar item and the Dock icon show the same total as the sidebar.
  const unreadTotal = allIds.reduce((sum, id) => sum + unreadCountFor(id), 0) + slack.unreadTotal;
  useEffect(() => showUnreadTotal(unreadTotal), [unreadTotal]);

  // A Mac notification for each new reply, unless Clovy is the app in front:
  // then the sidebar count already says it.
  const alertedMarkers = useRef(inbox.readMarkers);
  // biome-ignore lint/correctness/useExhaustiveDependencies: runs once per marker change, reading the names and messages of that moment.
  useEffect(() => {
    const before = alertedMarkers.current;
    alertedMarkers.current = inbox.readMarkers;
    if (!usingLive || document.hasFocus()) return;
    for (const id of freshReplies(before, inbox.readMarkers) as AgentId[]) {
      const replies = inbox.messages(id).filter((entry) => "text" in entry && isReply(entry));
      const reply = replies.at(-1);
      const text = reply && "text" in reply ? reply.text : "";
      notifyReply(id, aliases[id] || identity(id).name, replyPreview(text));
    }
  }, [inbox.readMarkers]);

  const openFromNotification = useRef(open);
  openFromNotification.current = open;
  useEffect(() => onOpenAgent((id) => openFromNotification.current(id as AgentId)), []);

  // Global keyboard shortcuts (Cmd+K, Cmd+F, Cmd+1..9, Alt+Up/Down, Cmd+Shift+U, Cmd+B, Cmd+Shift+B, Cmd+,, Cmd+/).
  useEffect(() => {
    const handle = (event: KeyboardEvent) => {
      if (event.defaultPrevented) return;
      const key = event.key.toLowerCase();
      const inEditable =
        event.target instanceof Element &&
        Boolean(event.target.closest("input, textarea, [contenteditable]"));

      if (
        (key === "k" && isPrimaryShortcut(event)) ||
        (event.key === "/" && !inEditable && !isPrimaryShortcut(event))
      ) {
        event.preventDefault();
        openSearch();
        return;
      }
      if ((event.key === "/" && isPrimaryShortcut(event)) || (event.key === "?" && !inEditable)) {
        event.preventDefault();
        setShortcutsOpen((prev) => !prev);
        return;
      }
      if (
        key === "f" &&
        isPrimaryShortcut(event) &&
        (!pages.includes(view) || view === "instinctSlack")
      ) {
        event.preventDefault();
        setFindOpen(true);
        return;
      }
      if (key === "," && isPrimaryShortcut(event)) {
        event.preventDefault();
        settings();
        return;
      }
      if (key === "b" && isPrimaryShortcut(event) && !event.shiftKey) {
        event.preventDefault();
        toggleSidebar();
        return;
      }
      if (key === "b" && isPrimaryShortcut(event) && event.shiftKey && viewerLabel) {
        event.preventDefault();
        if (viewing) closeViewer();
        else showViewer();
        return;
      }
      if (key === "u" && isPrimaryShortcut(event) && event.shiftKey) {
        event.preventDefault();
        const nextUnread = allIds.find((id) => id !== view && unreadCountFor(id) > 0);
        if (nextUnread) {
          open(nextUnread, true);
        } else if (slack.unreadTotal > 0 && view !== "instinctSlack") {
          openInstinctSlack();
        }
        return;
      }
      if (
        isPrimaryShortcut(event) &&
        !event.shiftKey &&
        !event.altKey &&
        /^[1-9]$/.test(event.key)
      ) {
        const index = Number(event.key) - 1;
        if (index < allIds.length) {
          event.preventDefault();
          open(allIds[index], true);
        }
        return;
      }
      if (
        event.altKey &&
        !isPrimaryShortcut(event) &&
        (event.key === "ArrowUp" || event.key === "ArrowDown")
      ) {
        if (!allIds.length) return;
        event.preventDefault();
        const current = allIds.indexOf(active);
        const delta = event.key === "ArrowDown" ? 1 : -1;
        const nextIndex = current < 0 ? 0 : (current + delta + allIds.length) % allIds.length;
        open(allIds[nextIndex], true);
      }
    };
    window.addEventListener("keydown", handle);
    return () => window.removeEventListener("keydown", handle);
  });

  const slackChildRow = (
    <button
      type="button"
      className="sidebar-nav-item mossline-nav-child"
      data-active={view === "instinctSlack" || undefined}
      aria-current={view === "instinctSlack" ? "page" : undefined}
      aria-label="Instinct · Slack"
      onClick={openInstinctSlack}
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
  );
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
    const foChat = isFoChat(id) ? foChats.find((chat) => chat.id === id) : undefined;
    const here = view === id || (id === "fo" && tabPlace === "fo");
    return (
      <button
        className="sidebar-nav-item"
        data-active={here || undefined}
        data-agent-row={id}
        // Rows in a group glide with their wrapper, which the fold clips.
        data-flip={inFamily ? undefined : `row:${id}`}
        data-drag-source={dragging === id || undefined}
        type="button"
        aria-current={here ? "page" : undefined}
        aria-label={
          account
            ? aliases[id] || identity(id).name
            : foChat?.pinned
              ? `${label}, pinned`
              : undefined
        }
        aria-describedby={hasUnread ? unreadId : undefined}
        onClick={() => open(id)}
        {...rowProps(id)}
        onContextMenu={(event) => {
          event.preventDefault();
          setRowMenu(
            isFoChat(id)
              ? { kind: "fo", id, pinned: Boolean(foChat?.pinned), anchor: event.currentTarget }
              : { kind: "agent", id, anchor: event.currentTarget },
          );
        }}
      >
        {/* Every Fo chat is Fo, so its row keeps the face's column for a pin
            and the titles line up under "New chat". */}
        {isFoChat(id) ? (
          <span className="mossline-avatar-space" aria-hidden="true">
            {foChat?.pinned && <IconPin size={14} className="mossline-fo-pin" />}
          </span>
        ) : (
          <Avatar
            id={id}
            dot={profile}
            dotTyping={isDot(id) ? inbox.dotTyping[id] : undefined}
            dotActivity={
              isDot(id)
                ? dotActivityKind(
                    inbox.messages(id),
                    inbox.dotTyping[id],
                    inbox.dotWorkingStatus[id],
                  )
                : undefined
            }
            grok={grok[id]}
            animate={isDot(id) && showOrb}
          />
        )}
        <span className="sidebar-nav-label">
          {label}
          {account && <span className="mossline-nav-detail"> {account}</span>}
        </span>
        {view !== id && <DraftIndicator drafts={drafts} draftKey={`${inbox.mode}:${id}`} />}
        {hasUnread ? (
          <>
            <UnreadCount count={unread} />
            <span id={unreadId} hidden>
              {unreadLabel(unread)}
            </span>
          </>
        ) : (
          usingLive &&
          // Only the open Fo chat syncs, so the others are not "syncing".
          (!isFoChat(id) || view === id) &&
          conversationPhase(inbox.connections[id], inbox.sync[id]) === "syncing" && (
            <Spinner className="mossline-nav-status" aria-hidden />
          )
        )}
      </button>
    );
  };

  const onboardingInput: ConnectInput = {
    connections: inbox.connections,
    fo: inbox.fo,
    grokAccounts: inbox.grokAccounts,
    slackReady: Boolean(slack.status?.ready),
  };
  const onboarding = useOnboardingGate({
    mode: inbox.mode,
    forced: onboardingForced(window.location.search),
    stored: localValue("onboarding", 0),
    statusState: inbox.statusState,
    anyConnected: onboardingAgents.some((id) => agentConnected(id, onboardingInput)),
    inProgress: localValue<string | null>("onboardingStep", null) === "agents",
    settling: statusSettling(inbox.connections, slack.status !== undefined || Boolean(slack.error)),
  });
  // While the gate waits, the inbox shows its own loading state underneath.
  if (onboarding.phase === "show") {
    return (
      <div
        className="app-shell mossline-shell mossline-onboarding-shell"
        data-native-titlebar={nativeTitlebar || undefined}
      >
        {nativeTitlebar && (
          <div
            className="titlebar-drag"
            aria-hidden
            data-tauri-drag-region
            onPointerDown={handleTitlebarPointerDown}
          />
        )}
        <Onboarding
          input={onboardingInput}
          face={(id) => <Avatar id={id} dot={inbox.connections[id]?.dotProfile} grok={grok[id]} />}
          recheck={inbox.recheck}
          onFinish={(target) => {
            onboarding.finish();
            if (target === "instinctSlack") {
              openInstinctSlack();
            } else if (target === "foHistory") {
              foHistory();
            } else open(target ?? lastAgent);
          }}
        />
      </div>
    );
  }

  return (
    <div
      className="app-shell mossline-shell"
      data-webkitgtk={(isTauri() && isLinuxPlatform()) || undefined}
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
        onClick={toggleSidebar}
      >
        <SidebarToggleGlyph />
      </button>
      <aside className="sidebar mossline-sidebar" id="mossline-sidebar" aria-label="Sidebar">
        <header className="sidebar-header">
          <div className="sidebar-brand">
            <ClovyWordmark className="sidebar-brand-mark" label="Clovy" variant="mono" />
          </div>
        </header>
        <SidebarSearch query="" onQueryChange={() => {}} onOpen={openSearch} inputRef={search} />
        {/* Starting a group sits with search, above the list, and stays put
            while the list scrolls. While you drag an agent it is the drop slot. */}
        {dragging ? (
          <div
            className="mossline-new-group"
            data-drop="new"
            data-drop-into={dropTarget?.kind === "new" || undefined}
          >
            <IconPlusSmall size={16} aria-hidden />
            <span>New group</span>
          </div>
        ) : (
          <button
            type="button"
            className="sidebar-nav-item mossline-new-chat mossline-add-group"
            onClick={() => rearrange(() => newGroup())}
          >
            <IconPlusSmall size={16} aria-hidden />
            <span className="sidebar-nav-label">New group</span>
          </button>
        )}
        <nav
          ref={agentList}
          className="sidebar-nav mossline-agents scroll-fade-mask"
          aria-label="Inbox"
          data-dragging={dragging ? "" : undefined}
          onScroll={() => {
            clearTimeout(peekTimer.current);
            setPeek(null);
          }}
          {...agentFade.props}
        >
          {sidebarLayout(allIds, [], groups).map((item) => {
            if (item.kind === "agent")
              return (
                <Fragment key={item.id}>
                  {agentRow(item.id)}
                  {item.id === "instinct" && slackChildRow}
                </Fragment>
              );
            const { ids } = item;
            const custom = item.kind === "group" ? item.group : undefined;
            const family = item.kind === "family" ? item.family : undefined;
            const key = custom ? groupFoldKey(custom.id) : (family as SidebarFamily);
            const label = custom ? custom.name : familyLabels[family as SidebarFamily];
            const isFolded = folds[key] ?? ids.length >= foldFrom;
            const shows = (id: AgentId) =>
              !isFolded || id === view || (id === "instinct" && view === "instinctSlack");
            // Whoever is busy or needs you goes to the front of the folded stack.
            const faceIds =
              family === "fo"
                ? ids
                : [...ids].sort(
                    (a, b) => activityRank[activityOf(a)] - activityRank[activityOf(b)],
                  );
            // A folded family adds up what its hidden members are holding.
            const unread = isFolded
              ? ids.reduce((sum, id) => sum + (id === view ? 0 : unreadCountFor(id)), 0)
              : 0;
            const aimed = custom && dropTarget?.kind === "group" && dropTarget.group === custom.id;
            // Dragged out of your group, an agent heads home to its service's family.
            const homeward =
              family && dragging && dropTarget?.kind === "out" && agentFamily(dragging) === family;
            const closePeek = () => {
              clearTimeout(peekTimer.current);
              setPeek(null);
            };
            const faces = (
              <span className="mossline-family-faces" aria-hidden="true">
                {faceIds.slice(0, family === "fo" ? 1 : FACES).map((id) => (
                  <span key={id} data-face={id}>
                    <Avatar
                      id={id}
                      dot={usingLive ? inbox.connections[id]?.dotProfile : undefined}
                      dotTyping={isDot(id) ? inbox.dotTyping[id] : undefined}
                      grok={grok[id]}
                      animate={showOrb && activityOf(id) !== "idle"}
                    />
                  </span>
                ))}
              </span>
            );
            return (
              <section
                key={key}
                className="mossline-family"
                data-folded={isFolded || undefined}
                data-group={custom?.id}
                data-drop-into={aimed || homeward || undefined}
                data-drop-end={
                  (aimed && !isFolded && ids.length > 0 && !dropTarget.before) || undefined
                }
              >
                {custom && renaming === custom.id ? (
                  <div
                    className="mossline-family-header"
                    data-flip={`head:${key}`}
                    data-renaming=""
                  >
                    <input
                      className="mossline-group-name"
                      aria-label="Group name"
                      defaultValue={custom.name}
                      maxLength={40}
                      spellCheck={false}
                      // biome-ignore lint/a11y/noAutofocus: naming a group you just made is the next step.
                      autoFocus
                      onFocus={(event) => event.currentTarget.select()}
                      onKeyDown={(event) => {
                        if (event.key === "Enter") event.currentTarget.blur();
                        if (event.key === "Escape") {
                          renameCancelled.current = true;
                          event.currentTarget.blur();
                        }
                      }}
                      onBlur={(event) => {
                        if (!renameCancelled.current)
                          updateGroups(renameGroup(groups, custom.id, event.currentTarget.value));
                        renameCancelled.current = false;
                        setRenaming(null);
                      }}
                    />
                  </div>
                ) : (
                  <button
                    type="button"
                    className="mossline-family-header"
                    data-flip={`head:${key}`}
                    aria-expanded={!isFolded}
                    aria-controls={`mossline-family-${key}`}
                    onPointerEnter={(event) => {
                      if (!isFolded || dragging) return;
                      const anchor = event.currentTarget;
                      clearTimeout(peekTimer.current);
                      peekTimer.current = setTimeout(() => setPeek({ key, anchor }), 220);
                    }}
                    onPointerLeave={closePeek}
                    onContextMenu={
                      custom
                        ? (event) => {
                            event.preventDefault();
                            closePeek();
                            setRowMenu({
                              kind: "group",
                              id: custom.id,
                              anchor: event.currentTarget,
                            });
                          }
                        : undefined
                    }
                    onClick={(event) => {
                      closePeek();
                      const next = { ...folds, [key]: !isFolded };
                      const commit = () => {
                        setFolds(next);
                        saveValue("sidebarFolds", next);
                      };
                      // Fo's chats have no faces of their own to fly.
                      if (family === "fo") commit();
                      else
                        flyFamily(
                          event.currentTarget.closest("section"),
                          faceIds,
                          !isFolded,
                          commit,
                        );
                    }}
                  >
                    <span className="mossline-family-name">{label}</span>
                    {ids.length > 0 && <span className="mossline-family-count">{ids.length}</span>}
                    <IconChevronDownSmall
                      size={14}
                      className="mossline-family-chevron"
                      aria-hidden
                    />
                    {isFolded && faces}
                    {unread > 0 && (
                      <>
                        <UnreadCount count={unread} />
                        <span className="mossline-sr">
                          {unreadLabel(unread)} in {label}
                        </span>
                      </>
                    )}
                  </button>
                )}
                {peek?.key === key && isFolded && !dragging && (
                  <GroupPeek
                    anchor={peek.anchor}
                    title={label}
                    members={faceIds.map((id) => ({
                      id,
                      name: aliases[id] || identity(id).name,
                      activity: activityOf(id),
                      face: (
                        <Avatar
                          id={id}
                          dot={usingLive ? inbox.connections[id]?.dotProfile : undefined}
                          dotTyping={isDot(id) ? inbox.dotTyping[id] : undefined}
                          grok={grok[id]}
                          animate={showOrb}
                        />
                      ),
                    }))}
                  />
                )}
                <div id={`mossline-family-${key}`} className="mossline-family-members">
                  {custom && ids.length === 0 && (
                    <div
                      className="mossline-group-empty"
                      data-flip={`empty:${custom.id}`}
                      data-drop-into={aimed || undefined}
                    >
                      Drag agents here
                    </div>
                  )}
                  {ids.map((id) => (
                    // Folded rows stay rendered so they close up smoothly;
                    // inert keeps them out of the tab order meanwhile.
                    <div
                      key={id}
                      className="mossline-family-row"
                      data-row={id}
                      data-flip={`row:${id}`}
                      data-drop-before={
                        (aimed && dropTarget.before === id && !isFolded) || undefined
                      }
                      data-hidden={shows(id) ? undefined : ""}
                      {...({ inert: shows(id) ? undefined : "" } as Record<
                        string,
                        string | undefined
                      >)}
                    >
                      <div>
                        {agentRow(id, true)}
                        {id === "instinct" && slackChildRow}
                      </div>
                    </div>
                  ))}
                </div>
              </section>
            );
          })}
        </nav>
        {rowMenu?.kind === "agent" &&
          (() => {
            const id = rowMenu.id;
            const current = groupOf(groups, id);
            const others = groups.filter((group) => group.id !== current?.id);
            return (
              <SidebarContextMenu anchor={rowMenu.anchor} onClose={closeRowMenu}>
                {others.map((group) => (
                  <button
                    key={group.id}
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      closeRowMenu();
                      rearrange(() => updateGroups(moveToGroup(groups, id, group.id)));
                    }}
                  >
                    <IconArrowCornerDownRight size={14} />
                    Move to {group.name}
                  </button>
                ))}
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    closeRowMenu();
                    rearrange(() => startGroup(id));
                  }}
                >
                  <IconPlusSmall size={14} />
                  New group
                </button>
                {current && (
                  <>
                    <hr className="context-menu-separator" />
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => {
                        closeRowMenu();
                        rearrange(() => updateGroups(ungroup(groups, id)));
                      }}
                    >
                      <IconArrowUndoUp size={14} />
                      Remove from {current.name}
                    </button>
                  </>
                )}
              </SidebarContextMenu>
            );
          })()}
        {rowMenu?.kind === "fo" && (
          <SidebarContextMenu anchor={rowMenu.anchor} onClose={closeRowMenu}>
            <button
              type="button"
              role="menuitem"
              onClick={() => {
                closeRowMenu();
                void pinFoChat(rowMenu.id, !rowMenu.pinned);
              }}
            >
              <IconPin size={14} />
              {rowMenu.pinned ? "Unpin" : "Pin"}
            </button>
          </SidebarContextMenu>
        )}
        {rowMenu?.kind === "group" && (
          <SidebarContextMenu anchor={rowMenu.anchor} onClose={closeRowMenu}>
            <button
              type="button"
              role="menuitem"
              onClick={() => {
                closeRowMenu();
                unfold(groupFoldKey(rowMenu.id));
                setRenaming(rowMenu.id);
              }}
            >
              <IconPencil size={14} />
              Rename
            </button>
            <hr className="context-menu-separator" />
            <button
              type="button"
              role="menuitem"
              className="destructive"
              onClick={() => {
                closeRowMenu();
                rearrange(() => updateGroups(deleteGroup(groups, rowMenu.id)));
              }}
            >
              <IconTrashCan size={14} />
              Delete group
            </button>
          </SidebarContextMenu>
        )}
        <div className="mossline-sidebar-bottom">
          <UpdateRow />
          <button
            className="mossline-nav"
            type="button"
            aria-haspopup="dialog"
            data-active={settingsOpen || undefined}
            onClick={settings}
          >
            <IconSettingsGear4 size={16} />
            Settings
          </button>
          <button className="mossline-nav" type="button" onClick={() => setReporting(true)}>
            <IconBug size={16} />
            Report a bug
          </button>
          {inbox.mode === "sample" && <p>Sample inbox</p>}
        </div>
      </aside>
      <Dialog
        open={settingsOpen}
        onClose={() => setSettingsOpen(false)}
        title="Settings"
        className="mossline-settings-dialog"
      >
        <ErrorBoundary compact fallbackTitle="Settings hit an error">
          <Settings
            groups={groups}
            setGroups={updateGroups}
            reportBug={() => {
              setSettingsOpen(false);
              setReporting(true);
            }}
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
              clearEditorProfileCache();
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
            fo={inbox.fo}
            grokAccounts={inbox.grokAccounts}
            avatar={(id) => <Avatar id={id} grok={grok[id]} />}
            replayOnboarding={inbox.mode === "live" ? onboarding.replay : undefined}
          />
        </ErrorBoundary>
      </Dialog>
      <ReportBug open={reporting} onClose={() => setReporting(false)} agents={reportAgents} />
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
      {tabPlace && !narrowLayout && (
        <ThreadTabStrip
          tabs={tabPlace === "slack" ? slackTabs.state : foTabs.state}
          listTitle={tabPlace === "slack" ? "Threads" : "Chats"}
          iconFor={(tab) =>
            tab.target ? <IconBubble3 size={14} /> : <IconDotGrid1x3Horizontal size={14} />
          }
          unreadFor={(target) =>
            tabPlace === "slack"
              ? slack.unread[target]?.unread
                ? Math.max(1, slack.unread[target]?.count ?? 1)
                : 0
              : unreadCountFor(target as AgentId)
          }
          onActivate={(id) =>
            changeTabs(tabPlace, (tabs) => (tabs.active === id ? tabs : { ...tabs, active: id }))
          }
          onClose={(id) => changeTabs(tabPlace, (tabs) => closeTab(tabs, id))}
          onCloseOthers={(id) => changeTabs(tabPlace, (tabs) => closeOtherTabs(tabs, id))}
          onNew={() => changeTabs(tabPlace, newTab)}
          onReorder={(ids) => changeTabs(tabPlace, (tabs) => reorderTabs(tabs, ids))}
          layoutFrozen={sidebarResizing}
          onDragRegionPointerDown={handleTitlebarPointerDown}
        />
      )}
      <main className="mossline-panel">
        {usingLive && inbox.serviceNotice && (
          <div className="mossline-health-banner" role="status">
            <span>{inbox.serviceNotice}</span>
            <button
              type="button"
              className="mossline-inline-action"
              onClick={() => {
                inbox.recheck();
                slack.retryStatus();
              }}
            >
              Retry now
            </button>
          </div>
        )}
        {view === "instinctSlack" ? (
          <ErrorBoundary compact fallbackTitle="Slack view hit an error">
            <SlackInbox
              slack={slack}
              back={() => setNarrowChat(false)}
              title={slackTabs.current.title}
              openThread={(thread) =>
                changeTabs("slack", (tabs) => openTarget(tabs, thread.id, slackThreadTitle(thread)))
              }
              showList={() => changeTabs("slack", newTab)}
              conversation={
                <>
                  <Thread
                    key={`slack-thread:${slack.selected ?? ""}`}
                    id="instinct"
                    name="Instinct · Slack"
                    entries={slack.messages}
                    animate={false}
                    connect={() => {}}
                    phase={slack.loading && !slack.messages.length ? "syncing" : "ready"}
                    retry={() => {}}
                    scrollPositions={scrollPositions}
                    scrollKey={`slack:${slack.selected ?? ""}`}
                    markPauses
                    olderDot={{
                      loading: slack.loadingMoreReplies,
                      exhausted: !slack.moreReplies && !slack.loadingMoreReplies,
                      load: slack.moreReplies,
                    }}
                    findOpen={findOpen}
                    onCloseFind={() => setFindOpen(false)}
                  />
                  <Composer
                    key={`slack-composer:${slack.selected ?? ""}`}
                    agentId="instinct"
                    name="Instinct on Slack"
                    drafts={slack.drafts}
                    draftKey={slack.selected ?? ""}
                    submit={(event) => {
                      event.preventDefault();
                      void slack.send();
                    }}
                    blocked={slack.sample || slack.sending || slack.loading}
                    placeholder="Reply in thread…"
                    mode="live"
                    notice={slack.sending ? "Sending to Slack…" : slack.error}
                    cancelSending={slack.sending ? slack.cancelSending : undefined}
                    setAttachment={() => {}}
                  />
                </>
              }
            />
          </ErrorBoundary>
        ) : view === "foHistory" ? (
          <>
            <button
              type="button"
              className="icon-button mossline-back mossline-settings-back"
              aria-label="Back to inbox"
              onClick={() => setNarrowChat(false)}
            >
              <IconChevronLeftSmall size={16} />
            </button>
            <ErrorBoundary compact fallbackTitle="Fo chat history hit an error">
              <FoHistory
                open={(chat) => {
                  inbox.openFoChat(chat);
                  if (foAccount) foTabs.set((tabs) => openTarget(tabs, chat.id, chat.name));
                  open(chat.id, true);
                }}
                newChat={foAccount ? () => void newFoChat() : undefined}
                notice={foNotice}
                changed={inbox.recheck}
                aliases={aliases}
              />
            </ErrorBoundary>
          </>
        ) : (
          <div
            className="agent-workspace mossline-agent-layout"
            data-home="true"
            data-family={agentFamily(active) || active}
            data-viewing={viewing || undefined}
            data-viewer-moving={viewerMoving || undefined}
          >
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
                    onClick={() => {
                      if (viewing) closeViewer();
                      else {
                        setInspectorOpen(false);
                        showViewer();
                      }
                    }}
                  >
                    {viewing ? <IconCrossSmall size={16} /> : <IconStudioDisplay size={18} />}
                  </button>
                </HoverTip>
              )}
              <HoverTip tip={inspectorOpen ? "Hide details" : "Details & Library"} compact>
                <button
                  type="button"
                  className="icon-button mossline-inspector-toggle"
                  data-active={inspectorOpen || undefined}
                  aria-label={inspectorOpen ? `Hide ${name} details` : `Show ${name} details`}
                  aria-expanded={inspectorOpen}
                  onClick={() => {
                    if (!inspectorOpen && viewing) closeViewer();
                    setInspectorOpen((openNow) => !openNow);
                  }}
                >
                  <IconDotGrid1x3Horizontal size={18} />
                </button>
              </HoverTip>
            </div>
            {canVoice &&
              (voiceStatus === "connecting" ||
                voiceStatus === "listening" ||
                voiceStatus === "speaking") && (
                <CallPanel
                  agentId={active}
                  name={name}
                  avatar={<Avatar id={active} dot={dot} grok={grok[active]} />}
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
                    dotActivity={
                      isDot(active)
                        ? dotActivityKind(
                            inbox.messages(active),
                            responding,
                            inbox.dotWorkingStatus[active],
                          )
                        : undefined
                    }
                    grok={grok[active]}
                    animate={showOrb}
                    live3d={isDot(active)}
                    interactive={isGrok(active) && showOrb}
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
                  {activeWorking && (
                    <span className="mossline-agent-status text-shimmer shimmer" aria-hidden="true">
                      {activeWorking}
                    </span>
                  )}
                </button>
                <span className="mossline-sr" aria-live="polite">
                  {responding
                    ? activeWorking || "Responding…"
                    : activity && activity !== "idle"
                      ? grokActivityLabels[activity]
                      : ""}
                </span>
                {editorPresence.mounted && (
                  <AgentEditor
                    key={editorAgent}
                    closing={editorPresence.closing}
                    target={editorTarget}
                    name={editorName}
                    providerName={
                      // Dot's own name, without the "· Account 2" tag Clovy adds.
                      editorTarget.kind === "dot" ? editorDot?.name || "Dot" : editorInfo.name
                    }
                    channel={editorInfo.channel}
                    alias={aliases[editorAgent] || ""}
                    grokHint={isGrok(editorAgent) ? grok[editorAgent]?.profile : undefined}
                    dotHint={isDot(editorAgent) ? editorDot : undefined}
                    renderAvatar={(preview) => (
                      <Avatar
                        id={editorAgent}
                        dot={editorDot}
                        dotPreview={preview?.kind === "dot" ? preview : undefined}
                        grok={
                          preview?.kind === "grok"
                            ? { profile: preview.profile }
                            : grok[editorAgent]
                        }
                        animate={
                          isGrok(editorAgent) &&
                          !(preview?.kind === "grok" && preview.static) &&
                          showOrb
                        }
                        interactive={
                          isGrok(editorAgent) &&
                          !(preview?.kind === "grok" && preview.static) &&
                          showOrb
                        }
                        live3d={isDot(editorAgent)}
                        presentation={isDot(editorAgent) ? "editor" : "avatar"}
                      />
                    )}
                    onRename={rename}
                    onSaved={profileSaved}
                    onClose={closeEditor}
                  />
                )}
              </header>
              <ErrorBoundary compact fallbackTitle={`${name} conversation hit an error`}>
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
                  scrollPositions={scrollPositions}
                  scrollKey={`${inbox.mode}:${view}`}
                  initialJumpId={jumpTarget?.agent === view ? jumpTarget.entryId : null}
                  onJumped={() => setJumpTarget(null)}
                  unreadStartId={unreadDivider?.agent === view ? unreadDivider.entryId : undefined}
                  failed={inbox.failedOutbox[view]}
                  onRetryFailed={(failedId) => void inbox.retryFailed(view, failedId)}
                  onDismissFailed={(failedId) => inbox.dismissFailed(view, failedId)}
                  findOpen={findOpen}
                  onCloseFind={() => setFindOpen(false)}
                  working={
                    isDot(view) && inbox.dotTyping[view] ? { status: workingText(view) } : undefined
                  }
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
              </ErrorBoundary>
              <Composer
                key={draftKey}
                agentId={active}
                name={name}
                drafts={drafts}
                draftKey={draftKey}
                submit={submit}
                blocked={blocked}
                placeholder={placeholder}
                notice={
                  (voiceStatus === "error" ? voice.error : undefined) ||
                  inbox.alerts[active] ||
                  (usingLive && sync?.messages?.length ? syncError : undefined)
                }
                micDenied={voiceStatus === "error" && voice.micDenied}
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
                    <span className="mossline-viewer-dot" aria-hidden="true" />
                    <IconGlobe size={16} />
                    <strong>{viewerLabel}</strong>
                    <button
                      type="button"
                      className="mossline-viewer-close"
                      aria-label="Hide computer panel"
                      onClick={closeViewer}
                    >
                      <IconCrossSmall size={15} />
                    </button>
                  </div>
                  <ErrorBoundary
                    compact
                    fallbackTitle={`${viewerLabel ?? "Computer view"} hit an error`}
                  >
                    {canWatchDot && isDot(active) ? (
                      <DotComputer key={active} route={active} />
                    ) : canWatchGrok ? (
                      <GrokComputer />
                    ) : null}
                  </ErrorBoundary>
                </aside>
              </>
            )}
            {inspectorOpen && !viewerPresence.mounted && (
              <ErrorBoundary compact fallbackTitle="Agent details panel hit an error">
                <AgentInspector
                  agentId={active}
                  name={name}
                  avatar={
                    <Avatar
                      id={active}
                      dot={isDot(active) ? dot : undefined}
                      grok={grok[active]}
                      animate={showOrb}
                    />
                  }
                  connection={usingLive ? connection : undefined}
                  entries={inbox.messages(view)}
                  mode={inbox.mode}
                  fo={inbox.fo}
                  dotActivityText={
                    isDot(active)
                      ? inbox.dotWorkingStatus[active]?.text ||
                        inbox.dotWorkingStatus[active]?.shortText
                      : undefined
                  }
                  grokActivity={isGrok(active) ? activity : null}
                  canComputer={Boolean(viewerLabel)}
                  canEdit
                  canCall={canVoice}
                  onCall={() => void toggleGrokVoice(active)}
                  onOpenComputer={() => {
                    setInspectorOpen(false);
                    showViewer();
                  }}
                  onEdit={() => {
                    setInspectorOpen(false);
                    setAgentPanel("editor");
                  }}
                  onClose={() => setInspectorOpen(false)}
                  onOpenSettings={() => {
                    setInspectorOpen(false);
                    settings();
                    if (isDot(active)) setProvider("dot");
                    else if (isGrok(active)) setProvider("grok");
                    else if (active === "fo" || isFoChat(active)) setProvider("fo");
                  }}
                  onNewFoChat={
                    active === "fo" || isFoChat(active) ? () => void newFoChat() : undefined
                  }
                  onOpenFoHistory={
                    active === "fo" || isFoChat(active)
                      ? () => {
                          setInspectorOpen(false);
                          open("fo-history");
                        }
                      : undefined
                  }
                  onOpenSlack={
                    active === "instinct"
                      ? () => {
                          setInspectorOpen(false);
                          openInstinctSlack();
                        }
                      : undefined
                  }
                  onOpenBotFile={
                    usingLive && isGrok(view)
                      ? (entryId) => inbox.openBotFile(view, entryId)
                      : undefined
                  }
                />
              </ErrorBoundary>
            )}
          </div>
        )}
      </main>
      {searchOpen && (
        <SearchPrompt
          agents={searchAgents}
          slackThreads={slack.threads}
          slackUnreadTotal={slack.unreadTotal}
          foAccount={foAccount}
          sidebarCollapsed={sidebarCollapsed}
          viewerLabel={viewerLabel}
          viewing={viewing}
          inputRef={searchInput}
          onClose={closeSearch}
          onOpenAgent={(id) => open(id, true)}
          onOpenMessage={(id, entryId) => {
            setJumpTarget({ agent: id, entryId });
            open(id);
          }}
          onOpenSlack={openInstinctSlack}
          onOpenSlackThread={(thread) => {
            openInstinctSlack();
            changeTabs("slack", (tabs) => openTarget(tabs, thread.id, slackThreadTitle(thread)));
          }}
          onNewFoChat={() => void newFoChat()}
          onFoHistory={foHistory}
          onConnect={connect}
          onNewGroup={() => rearrange(() => newGroup())}
          onSettings={settings}
          onToggleTheme={toggleTheme}
          onToggleSidebar={toggleSidebar}
          onShowViewer={showViewer}
          onCloseViewer={closeViewer}
          onOpenShortcuts={() => setShortcutsOpen(true)}
        />
      )}
      {shortcutsOpen && (
        // biome-ignore lint/a11y/noStaticElementInteractions: backdrop dismisses dialog on pointer click; Escape closes via keyboard listener.
        <div
          className="mossline-shortcuts-backdrop"
          role="presentation"
          onMouseDown={(event) => {
            if (event.target === event.currentTarget) setShortcutsOpen(false);
          }}
        >
          <div
            className="mossline-shortcuts-dialog"
            role="dialog"
            aria-modal="true"
            aria-label="Keyboard shortcuts"
          >
            <header className="mossline-shortcuts-header">
              <h2>Keyboard shortcuts</h2>
              <button
                type="button"
                className="icon-button"
                aria-label="Close shortcuts"
                onClick={() => setShortcutsOpen(false)}
              >
                <IconCrossSmall size={16} />
              </button>
            </header>
            <dl className="mossline-shortcuts-list">
              <div>
                <dt>Command palette &amp; message search</dt>
                <dd>{primaryShortcutLabel("K")} or /</dd>
              </div>
              <div>
                <dt>Find in current conversation</dt>
                <dd>{primaryShortcutLabel("F")}</dd>
              </div>
              <div>
                <dt>Switch to agent 1–9</dt>
                <dd>{primaryShortcutLabel("1")}–9</dd>
              </div>
              <div>
                <dt>Previous / next agent</dt>
                <dd>⌥↑ / ⌥↓</dd>
              </div>
              <div>
                <dt>Next unread conversation</dt>
                <dd>{primaryShortcutLabel("⇧U")}</dd>
              </div>
              <div>
                <dt>Toggle sidebar</dt>
                <dd>{primaryShortcutLabel("B")}</dd>
              </div>
              <div>
                <dt>Toggle computer view</dt>
                <dd>{primaryShortcutLabel("⇧B")}</dd>
              </div>
              <div>
                <dt>Open settings</dt>
                <dd>{primaryShortcutLabel(",")}</dd>
              </div>
              <div>
                <dt>Show keyboard shortcuts</dt>
                <dd>{primaryShortcutLabel("/")} or ?</dd>
              </div>
            </dl>
          </div>
        </div>
      )}
    </div>
  );
}
