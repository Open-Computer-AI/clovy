import { isTauri } from "@tauri-apps/api/core";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { DotWorkingStatus } from "./orbitState";
import {
  type AgentId,
  type CardAction,
  agentIds,
  agents,
  type Connections,
  type DotAgentId,
  dotIds,
  type Entry,
  type FoChat,
  type FoState,
  foReplying,
  type GrokAccountInfo,
  type GrokBot,
  type GrokPresentation,
  type GrokUpdate,
  type InboxSync,
  isBuiltinAgent,
  isDot,
  isFoChat,
  isGrok,
  isReply,
  linkingDot,
  localValue,
  type Message,
  type Mode,
  type Pending,
  providers,
  responses,
  sampleReplies,
  sampleThreads,
  saveValue,
  usingFoAccount,
} from "./model";

const emptyThread: Message[] = [];
const backgroundSyncMs = 30_000;
// While a new Dot is being linked, look again this soon instead of waiting for
// the regular 5-second check.
const linkingCheckMs = 1_000;
const pendingTtlMs = 5 * 60 * 1000;
const maxDotPagesPerClick = 5;
type Outgoing = { message: Message; known: Set<string>; sentMessageId?: string; sentAt: number };
type Outbox = Partial<Record<AgentId, Outgoing[]>>;
export type FailedSend = {
  id: string;
  text: string;
  file?: File;
  attachmentName?: string;
  error: string;
  timestamp: string;
};
type FailedOutbox = Partial<Record<AgentId, FailedSend[]>>;
type ReadMarkers = Partial<
  Record<
    AgentId,
    {
      latest?: Pick<Message, "id" | "timestamp">;
      /** The last reply you saw, so the sidebar can count what came after it. */
      read?: Pick<Message, "id" | "timestamp">;
      unread: boolean;
    }
  >
>;
type DotArchive = {
  key?: string;
  messages: Message[];
  before?: string;
  error?: string;
  loading: boolean;
};
const emptyDotArchive: DotArchive = { messages: [], loading: false };

function normalizeForMatch(text: string): string {
  return text.replace(/\r\n/g, "\n").trim();
}

function sameMessages(a: Message[], b: Message[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const left = a[i];
    const right = b[i];
    if (
      left.id !== right.id ||
      left.text !== right.text ||
      left.displayText !== right.displayText ||
      left.self !== right.self ||
      left.timestamp !== right.timestamp ||
      left.attachment !== right.attachment ||
      left.attachmentName !== right.attachmentName ||
      left.clientNonce !== right.clientNonce ||
      left.reactions?.length !== right.reactions?.length ||
      left.attachments?.length !== right.attachments?.length ||
      left.attachmentNames?.length !== right.attachmentNames?.length ||
      left.event?.type !== right.event?.type ||
      left.link?.url !== right.link?.url
    ) {
      return false;
    }
    if (left.reactions && right.reactions) {
      for (let r = 0; r < left.reactions.length; r++) {
        if (
          left.reactions[r].emoji !== right.reactions[r].emoji ||
          left.reactions[r].self !== right.reactions[r].self
        ) {
          return false;
        }
      }
    }
    if (left.event && right.event && JSON.stringify(left.event) !== JSON.stringify(right.event)) {
      return false;
    }
  }
  return true;
}

function removeConfirmed(outbox: Outbox, id: AgentId, messages: Message[]): Outbox {
  const outgoing = outbox[id];
  if (!outgoing?.length) return outbox;
  const matched = new Set<string>();
  const now = Date.now();
  const remaining = outgoing.filter(({ message, known, sentMessageId, sentAt }) => {
    const targetText = normalizeForMatch(message.text);
    const confirmed = messages.find((item) => {
      if (!item.self || known.has(item.id) || matched.has(item.id)) return false;
      if (sentMessageId) return item.clientNonce === sentMessageId;
      if (item.text === message.text && item.attachmentName === message.attachmentName) return true;
      if (
        !message.attachmentName &&
        !item.attachmentName &&
        normalizeForMatch(item.displayText ?? item.text) === targetText
      ) {
        return true;
      }
      if (message.attachmentName) {
        if (item.attachmentName === message.attachmentName) return true;
        if (
          item.attachment &&
          (item.attachmentNames?.includes(message.attachmentName) ||
            item.text === "Attachment in ChatGPT" ||
            item.text === message.attachmentName ||
            normalizeForMatch(item.text) === targetText)
        ) {
          return true;
        }
      }
      // Fallback: if a brand-new self message arrived after this send and >15s elapsed,
      // avoid keeping a permanently duplicated optimistic bubble due to provider text normalization.
      if (now - sentAt > 15_000 && item.timestamp) {
        const itemMs = Date.parse(item.timestamp);
        if (Number.isFinite(itemMs) && itemMs >= sentAt - 5_000) return true;
      }
      return false;
    });
    if (!confirmed) return true;
    matched.add(confirmed.id);
    return false;
  });
  return remaining.length === outgoing.length ? outbox : { ...outbox, [id]: remaining };
}

type OlderGrok = { messages: Message[]; loading: boolean; exhausted: boolean; error?: string };

export async function inboxRequest<T>(
  path: string,
  body?: object,
  signal?: AbortSignal,
): Promise<T> {
  const multipart = body instanceof FormData;
  const response = await fetch(path, {
    signal,
    ...(body
      ? {
          method: "POST",
          headers: multipart ? undefined : { "Content-Type": "application/json" },
          body: multipart ? body : JSON.stringify(body),
        }
      : {}),
  });
  if (!response.headers.get("content-type")?.includes("application/json")) {
    throw new Error("The local inbox service is unavailable.");
  }
  const data = await response.json();
  if (!response.ok) throw new Error(data.error || "The connection could not finish that request.");
  return data as T;
}

export function useInbox(active: AgentId, visibleChat: AgentId | null) {
  const [mode, setMode] = useState<Mode>(() =>
    new URLSearchParams(window.location.search).has("preview")
      ? "sample"
      : localValue<Mode>("mode", "live"),
  );
  const [sample, setSample] = useState(sampleThreads);
  const [live, setLive] = useState<InboxSync>({});
  const [readMarkers, setReadMarkers] = useState<ReadMarkers>(() => localValue("readMarkers", {}));
  const [outbox, setOutbox] = useState<Outbox>({});
  const [failedOutbox, setFailedOutbox] = useState<FailedOutbox>({});
  const received = useRef<Partial<Record<AgentId, Message[]>>>({});
  const [dotArchives, setDotArchives] = useState<Partial<Record<DotAgentId, DotArchive>>>({});
  const [dotTyping, setDotTyping] = useState<Partial<Record<DotAgentId, boolean>>>({});
  const [dotWorkingStatus, setDotWorkingStatus] = useState<
    Partial<Record<DotAgentId, DotWorkingStatus>>
  >({});
  const watchingDots = useRef(false);
  const archiveRequests = useRef<Partial<Record<DotAgentId, AbortController>>>({});
  const [connections, setConnections] = useState<Connections>({});
  const [grok, setGrok] = useState<Partial<Record<AgentId, GrokPresentation>>>({});
  const [grokBots, setGrokBots] = useState<GrokBot[]>([]);
  const [grokAccounts, setGrokAccounts] = useState<GrokAccountInfo[]>([]);
  const [fo, setFo] = useState<FoState>();
  const [beeper, setBeeper] = useState("");
  const [pending, setPending] = useState<Partial<Record<AgentId, Pending>>>({});
  const [alerts, setAlerts] = useState<Partial<Record<AgentId, string>>>({});
  const [serviceNotice, setServiceNotice] = useState("");
  const [nextRetryAt, setNextRetryAt] = useState<number | null>(null);
  // The first status check only: onboarding waits on it, then never looks again.
  const [statusState, setStatusState] = useState<"pending" | "ready" | "failed">("pending");
  const [checking, setChecking] = useState(false);
  const activeSends = useRef(new Set<AgentId>());
  const modeRef = useRef(mode);
  const activeRef = useRef(active);
  const visibleChatRef = useRef(visibleChat);
  const windowFocused = useRef(true);
  const refreshThread = useRef<(id: AgentId, changedDuringSync?: boolean) => void>(() => {});
  const refreshConnections = useRef<(force?: boolean, background?: boolean) => void>(() => {});
  const registerLiveTarget = useRef<(id: AgentId) => void>(() => {});
  const timers = useRef(new Set<ReturnType<typeof setTimeout>>());
  const pendingRef = useRef<Partial<Record<AgentId, Pending>>>({});

  function updatePending(id: AgentId, value: Pending | undefined) {
    pendingRef.current = { ...pendingRef.current, [id]: value };
    setPending(pendingRef.current);
  }

  function openFoChat(chat: FoChat) {
    setFo((current) => {
      if (!current) return current;
      if (current.chats.some((item) => item.id === chat.id)) return current;
      return { ...current, chats: [chat, ...current.chats] };
    });
    setConnections((current) => {
      if (current[chat.id]?.ready) return current;
      return {
        ...current,
        [chat.id]: {
          label: "Connected",
          detail: "Using your Fo account.",
          ready: true,
        },
      };
    });
    registerLiveTarget.current(chat.id);
  }

  async function changeMode(next: Mode) {
    setServiceNotice("");
    if (next === "live") {
      setChecking(true);
      try {
        const data = await inboxRequest<{ service: string }>("/api/session");
        if (data.service !== "agent-hub")
          throw new Error("The local inbox service did not identify itself.");
      } catch (error) {
        setServiceNotice(
          error instanceof Error ? error.message : "The local inbox service did not start.",
        );
        return;
      } finally {
        setChecking(false);
      }
    }
    modeRef.current = next;
    pendingRef.current = {};
    setPending({});
    setOutbox({});
    setFailedOutbox({});
    setAlerts({});
    setNextRetryAt(null);
    setMode(next);
    saveValue("mode", next);
  }

  useLayoutEffect(() => {
    visibleChatRef.current = visibleChat;
    if (mode !== "live" || !visibleChat) return;
    function markRead() {
      if (document.hidden || !windowFocused.current || !visibleChat) return;
      setReadMarkers((current) => {
        const marker = current[visibleChat];
        return marker?.unread
          ? { ...current, [visibleChat]: { ...marker, unread: false, read: marker.latest } }
          : current;
      });
    }
    function onBlur() {
      windowFocused.current = false;
    }
    function onFocus() {
      windowFocused.current = true;
      markRead();
    }
    markRead();
    document.addEventListener("visibilitychange", markRead);
    window.addEventListener("blur", onBlur);
    window.addEventListener("focus", onFocus);
    return () => {
      document.removeEventListener("visibilitychange", markRead);
      window.removeEventListener("blur", onBlur);
      window.removeEventListener("focus", onFocus);
    };
  }, [mode, visibleChat]);

  useEffect(() => saveValue("readMarkers", readMarkers), [readMarkers]);

  useEffect(() => {
    if (mode !== "live") return;
    const controller = new AbortController();
    const connected = new Map<
      AgentId,
      { found: number; started?: number; inFlight?: boolean; again?: boolean }
    >();
    let checkingStatus = false;
    // A read asked for while one was in flight: the one in flight may predate the
    // change it was asked for, so it runs again once that one ends. Timed checks are
    // only a fallback and never queue, or a slow read would chain reads forever.
    let checkAgain = false;
    let initialized = false;
    let forceStatus = false;
    let linkingCheck: ReturnType<typeof setTimeout> | undefined;
    let grokObserver: AbortController | undefined;
    const grokStreaming = new Set<AgentId>();

    function receiveMessages(id: AgentId, messages: Message[]) {
      received.current[id] = messages;
      const incoming = messages.filter(isReply).at(-1);
      const visible = visibleChatRef.current === id && !document.hidden && windowFocused.current;
      setReadMarkers((current) => {
        const previous = current[id];
        if (!incoming || previous?.latest?.id === incoming.id) {
          return previous ? current : { ...current, [id]: { unread: false } };
        }
        const latest = { id: incoming.id, timestamp: incoming.timestamp };
        // A sync can replay history or return a window that no longer contains
        // the marker. Only advance an established marker with newer evidence.
        if (previous?.latest && !messages.some((message) => message.id === previous.latest?.id)) {
          const currentTime = Date.parse(previous.latest.timestamp ?? "");
          if (!(Date.parse(latest.timestamp ?? "") > currentTime)) return current;
        }
        const unread = Boolean(previous) && !visible;
        return {
          ...current,
          [id]: { latest, read: unread ? (previous?.read ?? previous?.latest) : latest, unread },
        };
      });
      setLive((current) => {
        const previous = current[id];
        return previous?.messages && !previous.error && sameMessages(previous.messages, messages)
          ? current
          : { ...current, [id]: { messages } };
      });
      setOutbox((current) => removeConfirmed(current, id, messages));
      const awaiting = pendingRef.current[id];
      if (
        awaiting &&
        awaiting.state !== "sending" &&
        (responses(messages).some((key) => !awaiting.known?.has(key)) ||
          Date.now() - awaiting.since > pendingTtlMs)
      ) {
        pendingRef.current = { ...pendingRef.current, [id]: undefined };
        setPending(pendingRef.current);
      }
    }

    function stopGrokObserver() {
      grokObserver?.abort();
      grokObserver = undefined;
      grokStreaming.clear();
    }

    async function observeGrok() {
      if (grokObserver) return;
      const observer = new AbortController();
      grokObserver = observer;
      let revision = -1;
      try {
        while (!observer.signal.aborted) {
          const update = await inboxRequest<GrokUpdate>(
            `/api/grok/updates?after=${revision}`,
            undefined,
            observer.signal,
          );
          if (observer.signal.aborted) return;
          if (update.revision === revision) continue;
          revision = update.revision;
          if (update.reset) grokStreaming.clear();
          const appearances: Partial<Record<AgentId, GrokPresentation>> = {};
          for (const id of Object.keys(update.bots ?? {}) as AgentId[]) {
            const bot = update.bots?.[id];
            if (!bot) continue;
            if (bot.messages) {
              grokStreaming.add(id);
              receiveMessages(id, bot.messages);
            } else if (grokStreaming.delete(id) && activeRef.current === id) {
              void syncThread(id);
            }
            appearances[id] = { profile: bot.profile, activity: bot.activity };
          }
          setGrok((current) => (update.reset ? appearances : { ...current, ...appearances }));
        }
      } catch {
        if (!observer.signal.aborted) {
          setGrok((current) =>
            Object.fromEntries(
              Object.entries(current).map(([id, bot]) => [id, { profile: bot?.profile }]),
            ),
          );
        }
      } finally {
        if (grokObserver === observer) stopGrokObserver();
      }
    }

    async function syncThread(id: AgentId, allowHidden = false) {
      const target = connected.get(id);
      if (
        !target ||
        target.inFlight ||
        (document.hidden && !allowHidden) ||
        controller.signal.aborted ||
        grokStreaming.has(id)
      )
        return;
      target.started = Date.now();
      target.inFlight = true;
      try {
        const messages = await inboxRequest<Message[]>(
          `/api/messages/${id}`,
          undefined,
          controller.signal,
        );
        if (controller.signal.aborted || connected.get(id) !== target || grokStreaming.has(id))
          return;
        receiveMessages(id, messages);
      } catch (error) {
        if (controller.signal.aborted || connected.get(id) !== target || grokStreaming.has(id))
          return;
        const detail = error instanceof Error ? error.message : "Could not sync the conversation.";
        setLive((current) =>
          current[id]?.error === detail
            ? current
            : { ...current, [id]: { ...current[id], error: detail } },
        );
      } finally {
        target.inFlight = false;
        if (target.again && connected.get(id) === target) {
          target.again = false;
          void syncThread(id, allowHidden);
        }
      }
    }

    /** `background` is the core's tick: a hidden window syncs on it, keeping the
     * usual spacing, so replies still arrive while Clovy sits in the menu bar. */
    async function refresh(force = false, background = false) {
      forceStatus ||= force;
      if (checkingStatus) {
        if (!background) checkAgain = true;
        return;
      }
      if (
        (document.hidden && initialized && !forceStatus && !background) ||
        controller.signal.aborted
      )
        return;
      checkingStatus = true;
      checkAgain = false;
      const forceThisCheck = forceStatus;
      forceStatus = false;
      try {
        if (!initialized) {
          await inboxRequest("/api/session", undefined, controller.signal);
          initialized = true;
        }
        const state = await inboxRequest<{
          statuses: Connections;
          beeper: string;
          grokBots?: GrokBot[];
          grokAccounts?: GrokAccountInfo[];
          fo?: FoState;
        }>(forceThisCheck ? "/api/status?refresh=1" : "/api/status", undefined, controller.signal);
        if (controller.signal.aborted) return;
        setConnections(state.statuses);
        setStatusState("ready");
        clearTimeout(linkingCheck);
        if (linkingDot(state.statuses) || foReplying(state.statuses))
          linkingCheck = setTimeout(() => void refresh(), linkingCheckMs);
        setGrokBots(state.grokBots ?? []);
        setGrokAccounts(state.grokAccounts ?? []);
        setFo(state.fo);
        setBeeper(state.beeper);
        setServiceNotice("");
        setNextRetryAt(null);
        const ids: AgentId[] = [
          ...new Set<AgentId>([
            ...agentIds,
            ...dotIds(state.statuses),
            ...(state.grokBots ?? []).map((bot) => bot.id),
            ...(usingFoAccount(state.fo) ? (state.fo?.chats ?? []).map((chat) => chat.id) : []),
          ]),
        ];
        if (
          !document.hidden &&
          ids.some((id) => isGrok(id) && state.statuses[id]?.ready && state.statuses[id]?.feed)
        ) {
          void observeGrok();
        } else if (grokObserver) {
          stopGrokObserver();
          // Preserve Grok avatars while pausing live activity when the window hides.
          setGrok((current) =>
            Object.fromEntries(
              Object.entries(current).map(([id, bot]) => [id, { profile: bot?.profile }]),
            ),
          );
        }
        const now = Date.now();
        for (const id of connected.keys()) {
          if (!state.statuses[id]?.ready && !(isFoChat(id) && id === activeRef.current)) {
            connected.delete(id);
          }
        }
        for (const id of ids) {
          const connection = state.statuses[id];
          if (!connection?.ready) continue;
          const target = connected.get(id) ?? { found: now };
          connected.set(id, target);
          // Each Fo chat is a call to Fo's servers, so only the open one syncs.
          if (isFoChat(id) && id !== activeRef.current) continue;
          const foreground =
            id === activeRef.current || (isBuiltinAgent(id) && agents[id].channel === "iMessage");
          const waitingForFeed =
            !isBuiltinAgent(id) && connection.feed && !foreground && now - target.found < 15_000;
          if (
            waitingForFeed ||
            (!forceThisCheck && isDot(id) && target.started !== undefined && watchingDots.current)
          )
            continue;
          if (
            forceThisCheck ||
            target.started === undefined ||
            foreground ||
            now - target.started >= backgroundSyncMs
          ) {
            void syncThread(id, id === activeRef.current || background);
          }
        }
      } catch (error) {
        initialized = false;
        stopGrokObserver();
        connected.clear();
        if (!controller.signal.aborted) {
          setServiceNotice(
            error instanceof Error ? error.message : "Could not check the local service.",
          );
          setNextRetryAt(Date.now() + 5000);
          setStatusState((current) => (current === "pending" ? "failed" : current));
        }
      } finally {
        checkingStatus = false;
        if ((forceStatus || checkAgain) && !controller.signal.aborted) void refresh();
      }
    }
    refreshConnections.current = refresh;
    registerLiveTarget.current = (id) => {
      if (!connected.has(id)) connected.set(id, { found: Date.now() });
      void syncThread(id, true);
    };
    refreshThread.current = (id, changedDuringSync = false) => {
      if (isFoChat(id) && !connected.has(id)) {
        connected.set(id, { found: Date.now() });
        void syncThread(id, true);
        return;
      }
      if (document.hidden && !connected.has(id)) void refresh(true);
      else {
        const target = connected.get(id);
        if (target?.inFlight && changedDuringSync) target.again = true;
        else void syncThread(id, true);
      }
    };
    const tick = () => {
      if (!checkingStatus) void refresh();
    };
    const resume = () => {
      if (document.hidden) stopGrokObserver();
      else void refresh(true);
    };
    tick();
    const timer = setInterval(tick, 5000);
    window.addEventListener("focus", resume);
    document.addEventListener("visibilitychange", resume);
    return () => {
      controller.abort();
      stopGrokObserver();
      clearInterval(timer);
      clearTimeout(linkingCheck);
      window.removeEventListener("focus", resume);
      document.removeEventListener("visibilitychange", resume);
      refreshConnections.current = () => {};
      refreshThread.current = () => {};
      registerLiveTarget.current = () => {};
    };
  }, [mode]);

  useEffect(() => {
    activeRef.current = active;
    refreshThread.current(active);
  }, [active]);

  useEffect(
    () => () => {
      for (const timer of timers.current) clearTimeout(timer);
    },
    [],
  );

  const activeDot = isDot(active) ? active : undefined;
  const archiveDot = activeDot ?? "dot";
  const selectedDot = connections[archiveDot];
  const olderDotAvailable = mode === "live" && Boolean(selectedDot?.ready && selectedDot.older);
  const dotArchiveKey = olderDotAvailable ? selectedDot?.archiveKey : undefined;
  const liveDotRooms =
    mode === "live"
      ? dotIds(connections)
          .filter((id) => connections[id]?.ready && connections[id]?.dotLive)
          .map((id) => `${id}:${connections[id]?.archiveKey || ""}`)
          .sort()
          .join(",")
      : "";
  useEffect(() => {
    const validIds = new Set(
      liveDotRooms ? liveDotRooms.split(",").map((entry) => entry.split(":")[0]) : [],
    );
    setDotTyping((current) => {
      const next: Partial<Record<DotAgentId, boolean>> = {};
      let changed = false;
      for (const [key, value] of Object.entries(current)) {
        if (validIds.has(key)) next[key as DotAgentId] = value;
        else changed = true;
      }
      return changed ? next : current;
    });
    if (!liveDotRooms) return;
    let observer: AbortController | undefined;
    let retry: ReturnType<typeof setTimeout> | undefined;
    let cursor = "";
    async function observe() {
      if (observer || document.hidden) return;
      const controller = new AbortController();
      observer = controller;
      try {
        while (!controller.signal.aborted) {
          const query = cursor ? `?since=${encodeURIComponent(cursor)}` : "";
          const update = await inboxRequest<{
            cursor: string;
            changed: DotAgentId[];
            typing: Partial<Record<DotAgentId, boolean>>;
          }>(`/api/dot/updates${query}`, undefined, controller.signal);
          if (controller.signal.aborted) return;
          watchingDots.current = true;
          cursor = update.cursor;
          for (const id of update.changed) refreshThread.current(id, true);
          if (Object.keys(update.typing).length) {
            setDotTyping((current) => ({ ...current, ...update.typing }));
          }
        }
      } catch {
        if (!controller.signal.aborted) {
          watchingDots.current = false;
          cursor = "";
          setDotTyping({});
          retry = setTimeout(observe, 2500);
        }
      } finally {
        if (observer === controller) observer = undefined;
      }
    }
    function visibility() {
      clearTimeout(retry);
      if (document.hidden) {
        observer?.abort();
        observer = undefined;
        cursor = "";
        watchingDots.current = false;
        setDotTyping({});
      } else {
        void observe();
      }
    }
    document.addEventListener("visibilitychange", visibility);
    void observe();
    return () => {
      document.removeEventListener("visibilitychange", visibility);
      clearTimeout(retry);
      observer?.abort();
      watchingDots.current = false;
    };
  }, [liveDotRooms]);
  const typingDots =
    mode === "live"
      ? (Object.entries(dotTyping)
          .filter(([id, activeFlag]) => activeFlag && connections[id as DotAgentId]?.dotComputer)
          .map(([id]) => id)
          .sort()
          .join(",") as string)
      : "";
  useEffect(() => {
    if (!typingDots) {
      setDotWorkingStatus({});
      return;
    }
    const ids = typingDots.split(",") as DotAgentId[];
    const activeSet = new Set<string>(ids);
    setDotWorkingStatus((current) => {
      const next: Partial<Record<DotAgentId, DotWorkingStatus>> = {};
      let changed = false;
      for (const [key, value] of Object.entries(current)) {
        if (activeSet.has(key)) next[key as DotAgentId] = value;
        else changed = true;
      }
      return changed ? next : current;
    });
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    async function poll() {
      if (controller.signal.aborted || document.hidden) return;
      await Promise.all(
        ids.map(async (id) => {
          try {
            const status = await inboxRequest<DotWorkingStatus>(
              `/api/${id}/working-status`,
              undefined,
              controller.signal,
            );
            if (!controller.signal.aborted) {
              setDotWorkingStatus((current) => ({ ...current, [id]: status }));
            }
          } catch {
            // Without a status from ChatGPT the typing dots stay.
          }
        }),
      );
      if (!controller.signal.aborted && !document.hidden) {
        timer = setTimeout(() => void poll(), 2000);
      }
    }
    function onVisibility() {
      clearTimeout(timer);
      if (!document.hidden && !controller.signal.aborted) void poll();
    }
    document.addEventListener("visibilitychange", onVisibility);
    void poll();
    return () => {
      document.removeEventListener("visibilitychange", onVisibility);
      controller.abort();
      clearTimeout(timer);
    };
  }, [typingDots]);
  const currentDotArchive = dotArchives[archiveDot] ?? emptyDotArchive;
  const linkedArchive =
    currentDotArchive.key === dotArchiveKey ? currentDotArchive : emptyDotArchive;
  useEffect(() => {
    if (!olderDotAvailable || !dotArchiveKey) return;
    if (dotArchives[archiveDot]?.key === dotArchiveKey) return;
    if (archiveRequests.current[archiveDot]) return;
    const controller = new AbortController();
    archiveRequests.current[archiveDot] = controller;
    setDotArchives((all) => ({
      ...all,
      [archiveDot]: { ...emptyDotArchive, key: dotArchiveKey, loading: true },
    }));
    void inboxRequest<{ messages: Message[]; before: string | null }>(
      `/api/${archiveDot}/archive`,
      undefined,
      controller.signal,
    )
      .then((cached) => {
        if (!controller.signal.aborted) {
          setDotArchives((all) => ({
            ...all,
            [archiveDot]: {
              key: dotArchiveKey,
              messages: cached.messages,
              before: cached.before ?? undefined,
              loading: false,
            },
          }));
        }
      })
      .catch(() => {
        if (!controller.signal.aborted) {
          setDotArchives((all) => ({
            ...all,
            [archiveDot]: { ...emptyDotArchive, key: dotArchiveKey },
          }));
        }
      })
      .finally(() => {
        if (archiveRequests.current[archiveDot] === controller) {
          delete archiveRequests.current[archiveDot];
        }
      });
  }, [archiveDot, olderDotAvailable, dotArchiveKey, dotArchives]);

  useEffect(
    () => () => {
      for (const req of Object.values(archiveRequests.current)) req?.abort();
      archiveRequests.current = {};
    },
    [],
  );

  // Subscribe to the unified Agent Hub EventBus (/api/events) over SSE so status
  // and cross-bridge updates arrive immediately instead of waiting on poll timers.
  useEffect(() => {
    if (mode !== "live" || typeof EventSource === "undefined") return;
    let closed = false;
    let source: EventSource | null = null;
    try {
      source = new EventSource("/api/events");
      // A status that changed before the stream opened sent its event to no one.
      source.addEventListener("connected", () => {
        if (!closed) refreshConnections.current(false);
      });
      source.addEventListener("update", (raw) => {
        if (closed || !(raw instanceof MessageEvent)) return;
        try {
          const parsed = JSON.parse(raw.data) as {
            events?: { topic?: string; data?: { agent?: AgentId } }[];
          };
          const events = parsed.events ?? [];
          let needStatus = false;
          const agentsToRefresh = new Set<AgentId>();
          for (const event of events) {
            if (event.topic === "status" || event.topic === "fo" || event.topic === "resync") {
              needStatus = true;
            }
            if (event.topic === "messages" && event.data?.agent) {
              agentsToRefresh.add(event.data.agent);
            }
          }
          if (needStatus) refreshConnections.current(false);
          for (const target of agentsToRefresh) {
            refreshThread.current(target, true);
          }
        } catch {
          // Ignore malformed SSE frames.
        }
      });
    } catch {
      return;
    }
    return () => {
      closed = true;
      source?.close();
    };
  }, [mode]);

  // Clovy's core pushes events over the network, which reach a hidden window at
  // once while its timers slow to about a minute. `imessage` comes the moment
  // Messages writes to its database; `tick` comes every 10 s, and a hidden
  // window runs its usual sync on it, so every agent stays current when hidden.
  // `status` comes when the core's Dot accounts change.
  useEffect(() => {
    if (mode !== "live" || !isTauri() || typeof EventSource === "undefined") return;
    const source = new EventSource("/api/core/events");
    source.addEventListener("update", (raw) => {
      if (!(raw instanceof MessageEvent)) return;
      try {
        const parsed = JSON.parse(raw.data) as { events?: { topic?: string }[] };
        const topics = new Set(parsed.events?.map((event) => event.topic));
        if (topics.has("tick") && document.hidden) refreshConnections.current(false, true);
        // A Dot account served by the core signed in, out or changed its label.
        if (topics.has("status")) refreshConnections.current(false);
        if (topics.has("imessage")) {
          for (const id of providers.imessage.agents) refreshThread.current(id, true);
        }
      } catch {
        // Ignore malformed frames.
      }
    });
    return () => source.close();
  }, [mode]);

  async function loadOlderDot() {
    if (
      !activeDot ||
      !olderDotAvailable ||
      currentDotArchive.key !== dotArchiveKey ||
      archiveRequests.current[activeDot] ||
      currentDotArchive.before === ""
    )
      return;
    const targetDot = activeDot;
    const controller = new AbortController();
    archiveRequests.current[targetDot] = controller;
    setDotArchives((all) => ({
      ...all,
      [targetDot]: { ...(all[targetDot] ?? emptyDotArchive), loading: true, error: undefined },
    }));
    let before = currentDotArchive.before;
    const seen = new Set<string | undefined>();
    let fetchedPages = 0;
    try {
      while (!controller.signal.aborted && fetchedPages < maxDotPagesPerClick) {
        seen.add(before);
        const query = before ? `?before=${encodeURIComponent(before)}` : "";
        const page = await inboxRequest<{ messages: Message[]; before: string }>(
          `/api/${targetDot}/older${query}`,
          undefined,
          controller.signal,
        );
        if (controller.signal.aborted) return;
        fetchedPages++;
        const next = seen.has(page.before) ? "" : page.before;
        const willContinue = Boolean(next) && fetchedPages < maxDotPagesPerClick;
        setDotArchives((all) => {
          const prev = all[targetDot] ?? emptyDotArchive;
          return {
            ...all,
            [targetDot]: {
              key: dotArchiveKey,
              before: next,
              messages: [
                ...new Map(
                  [...page.messages, ...prev.messages].map((message) => [message.id, message]),
                ).values(),
              ],
              loading: willContinue,
            },
          };
        });
        if (!next) break;
        before = next;
      }
    } catch (error) {
      if (!controller.signal.aborted) {
        setDotArchives((all) => ({
          ...all,
          [targetDot]: {
            ...(all[targetDot] ?? emptyDotArchive),
            loading: false,
            error: error instanceof Error ? error.message : "Could not load older Dot messages.",
          },
        }));
      }
    } finally {
      if (archiveRequests.current[targetDot] === controller) {
        delete archiveRequests.current[targetDot];
      }
    }
  }

  const optimistic = useMemo(() => {
    const result: Partial<Record<AgentId, Message[]>> = {};
    for (const id of Object.keys(outbox) as AgentId[]) {
      const entries = outbox[id];
      if (entries?.length) {
        result[id] = [
          ...(live[id]?.messages ?? emptyThread),
          ...entries.map(({ message }) => message),
        ];
      }
    }
    return result;
  }, [live, outbox]);
  const activeDotMessages = activeDot
    ? (optimistic[activeDot] ?? live[activeDot]?.messages)
    : undefined;
  const dotMessages = useMemo(
    () => [...linkedArchive.messages, ...(activeDotMessages ?? emptyThread)],
    [linkedArchive.messages, activeDotMessages],
  );

  function messages(id: AgentId): Entry[] {
    if (mode === "live" && id === activeDot) return dotMessages;
    if (mode === "sample" && isBuiltinAgent(id)) return sample[id];
    return withOlderGrok(id, optimistic[id] ?? live[id]?.messages ?? emptyThread);
  }

  // Older Grok pages sit in front of the live window. The merged list is kept
  // per bot so the thread sees a new array only when something changed.
  const [grokOlder, setGrokOlder] = useState<Partial<Record<AgentId, OlderGrok>>>({});
  const grokOlderRef = useRef(grokOlder);
  grokOlderRef.current = grokOlder;
  const merged = useRef(new Map<AgentId, { older: Message[]; base: Entry[]; entries: Entry[] }>());
  function withOlderGrok(id: AgentId, base: Entry[]): Entry[] {
    const older = mode === "live" && isGrok(id) ? grokOlder[id]?.messages : undefined;
    if (!older?.length) return base;
    const hit = merged.current.get(id);
    if (hit?.older === older && hit.base === base) return hit.entries;
    const shown = new Set(base.map((entry) => entry.id));
    const entries = [...older.filter((message) => !shown.has(message.id)), ...base];
    merged.current.set(id, { older, base, entries });
    return entries;
  }

  async function loadOlderGrok(id: AgentId) {
    const current = grokOlderRef.current[id];
    if (current?.loading || current?.exhausted) return;
    const oldest = [...(current?.messages ?? []), ...(live[id]?.messages ?? [])].find(
      (message) => message.seq,
    )?.seq;
    const update = (next: Partial<OlderGrok>) =>
      setGrokOlder((all) => ({
        ...all,
        [id]: { messages: [], loading: false, exhausted: false, ...all[id], ...next },
      }));
    if (!oldest) {
      update({ exhausted: true });
      return;
    }
    update({ loading: true, error: undefined });
    try {
      const page = await inboxRequest<{ messages: Message[]; more: boolean }>(
        `/api/${id}/history?before=${encodeURIComponent(oldest)}`,
      );
      setGrokOlder((all) => ({
        ...all,
        [id]: {
          messages: [...page.messages, ...(all[id]?.messages ?? [])],
          loading: false,
          exhausted: !page.more || !page.messages.length,
        },
      }));
    } catch (error) {
      update({
        loading: false,
        error: error instanceof Error ? error.message : "Older messages did not load.",
      });
    }
  }

  async function answerCard(id: AgentId, entryId: string, action: CardAction, value?: string) {
    await inboxRequest(`/api/${id}/card`, { entryId, action, ...(value ? { value } : {}) });
    refreshThread.current(id);
  }

  async function openBotFile(id: AgentId, entryId: string) {
    return inboxRequest<{ name: string; opened: boolean }>(`/api/${id}/file`, { entryId });
  }

  async function send(id: AgentId, text: string, file?: File) {
    if (
      activeSends.current.has(id) ||
      (file && (mode !== "live" || !connections[id]?.attachmentLimit)) ||
      (mode === "live" && (!connections[id]?.ready || !live[id]?.messages || serviceNotice))
    )
      return false;
    if (mode === "sample" && (!isBuiltinAgent(id) || pendingRef.current[id])) return false;
    const identifier = globalThis.crypto?.randomUUID?.() || String(Date.now());
    const outgoing = {
      id: identifier,
      text: text || file?.name || "",
      self: true,
      timestamp: new Date().toISOString(),
      ...(file && { attachment: true, attachmentName: file.name }),
    };
    setAlerts((current) => ({ ...current, [id]: undefined }));
    if (mode === "sample" && isBuiltinAgent(id)) {
      updatePending(id, { id: identifier, state: "accepted", since: Date.now() });
      setSample((current) => ({ ...current, [id]: [...current[id], outgoing] }));
      const timer = setTimeout(() => {
        timers.current.delete(timer);
        setSample((current) => ({
          ...current,
          [id]: [
            ...current[id],
            {
              id: `${identifier}-reply`,
              text: sampleReplies[id],
              self: false,
              timestamp: new Date().toISOString(),
            },
          ],
        }));
        if (pendingRef.current[id]?.id === identifier) updatePending(id, undefined);
      }, agents[id].delay);
      timers.current.add(timer);
      return true;
    }
    activeSends.current.add(id);
    const currentHistory = received.current[id] ?? live[id]?.messages ?? emptyThread;
    const knownOutgoing = new Set(
      currentHistory.filter((item) => item.self).map((item) => item.id),
    );
    const sentAt = Date.now();
    setOutbox((current) => ({
      ...current,
      [id]: [...(current[id] ?? []), { message: outgoing, known: knownOutgoing, sentAt }],
    }));
    const known = new Set(responses(currentHistory));
    updatePending(id, { id: identifier, state: "sending", since: sentAt, known });
    try {
      let payload: { text: string } | FormData = { text };
      if (file) {
        payload = new FormData();
        payload.append("text", text);
        payload.append("file", file);
      }
      const receipt = await inboxRequest<{ queued: boolean; sentMessageId?: string }>(
        `/api/messages/${id}`,
        payload,
      );
      if (modeRef.current === "live") {
        const latest = received.current[id] ?? emptyThread;
        const sentMessageId = receipt.sentMessageId;
        if (sentMessageId) {
          setOutbox((current) =>
            removeConfirmed(
              {
                ...current,
                [id]: current[id]?.map((entry) =>
                  entry.message.id === identifier ? { ...entry, sentMessageId } : entry,
                ),
              },
              id,
              latest,
            ),
          );
        }
        if (responses(latest).some((key) => !known.has(key))) {
          updatePending(id, undefined);
        } else {
          updatePending(id, {
            id: identifier,
            state: receipt.queued ? "queued" : "accepted",
            since: Date.now(),
            known,
          });
        }
        refreshThread.current(id);
      }
      return true;
    } catch (error) {
      const reason = error instanceof Error ? error.message : "Could not confirm delivery.";
      setOutbox((current) => ({
        ...current,
        [id]: current[id]?.filter(({ message }) => message.id !== identifier),
      }));
      if (pendingRef.current[id]?.id === identifier) updatePending(id, undefined);
      if (modeRef.current === "live") {
        setAlerts((current) => ({
          ...current,
          [id]: reason,
        }));
        setFailedOutbox((current) => ({
          ...current,
          [id]: [
            ...(current[id] ?? []).slice(-4),
            {
              id: identifier,
              text,
              file,
              attachmentName: file?.name,
              error: reason,
              timestamp: outgoing.timestamp,
            },
          ],
        }));
      }
      return false;
    } finally {
      activeSends.current.delete(id);
    }
  }

  function dismissFailed(id: AgentId, failedId: string) {
    setFailedOutbox((current) => ({
      ...current,
      [id]: (current[id] ?? []).filter((item) => item.id !== failedId),
    }));
  }

  async function retryFailed(id: AgentId, failedId: string) {
    const item = (failedOutbox[id] ?? []).find((entry) => entry.id === failedId);
    if (!item) return false;
    dismissFailed(id, failedId);
    return send(id, item.text, item.file);
  }

  function dismissPending(id: AgentId) {
    updatePending(id, undefined);
  }

  return {
    mode,
    changeMode,
    connections,
    sync: live,
    readMarkers,
    beeper,
    messages,
    pending,
    dismissPending,
    failedOutbox,
    retryFailed,
    dismissFailed,
    alerts,
    serviceNotice,
    nextRetryAt,
    statusState,
    grok,
    grokBots,
    grokAccounts: mode === "live" ? grokAccounts : [],
    fo: mode === "live" ? fo : undefined,
    openFoChat,
    dotTyping,
    dotWorkingStatus,
    olderDot: olderDotAvailable
      ? {
          loading: currentDotArchive.key !== dotArchiveKey || linkedArchive.loading,
          error: linkedArchive.error,
          exhausted: linkedArchive.before === "",
          count: linkedArchive.messages.length,
          load: loadOlderDot,
        }
      : undefined,
    olderGrok: (id: AgentId) => {
      if (mode !== "live" || !isGrok(id) || !connections[id]?.ready || !live[id]?.messages) return;
      const state = grokOlder[id];
      return {
        loading: Boolean(state?.loading),
        error: state?.error,
        exhausted: Boolean(state?.exhausted),
        count: state?.messages.length ?? 0,
        load: () => loadOlderGrok(id),
      };
    },
    answerCard,
    openBotFile,
    checking,
    send,
    recheck: () => refreshConnections.current(true),
  };
}
