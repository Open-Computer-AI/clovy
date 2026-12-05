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
  type FoState,
  foReplying,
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
type Outgoing = { message: Message; known: Set<string>; sentMessageId?: string };
type Outbox = Partial<Record<AgentId, Outgoing[]>>;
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

function removeConfirmed(outbox: Outbox, id: AgentId, messages: Message[]): Outbox {
  const outgoing = outbox[id];
  if (!outgoing?.length) return outbox;
  const matched = new Set<string>();
  const remaining = outgoing.filter(({ message, known, sentMessageId }) => {
    const confirmed = messages.find(
      (item) =>
        item.self &&
        !known.has(item.id) &&
        !matched.has(item.id) &&
        (sentMessageId
          ? item.clientNonce === sentMessageId
          : item.text === message.text && item.attachmentName === message.attachmentName),
    );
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
  const received = useRef<Partial<Record<AgentId, Message[]>>>({});
  const [dotArchive, setDotArchive] = useState(emptyDotArchive);
  const [dotTyping, setDotTyping] = useState<Partial<Record<DotAgentId, boolean>>>({});
  const [dotWorkingStatus, setDotWorkingStatus] = useState<
    Partial<Record<DotAgentId, DotWorkingStatus>>
  >({});
  const watchingDots = useRef(false);
  const archiveRequest = useRef<AbortController | null>(null);
  const [connections, setConnections] = useState<Connections>({});
  const [grok, setGrok] = useState<Partial<Record<AgentId, GrokPresentation>>>({});
  const [grokBots, setGrokBots] = useState<GrokBot[]>([]);
  const [fo, setFo] = useState<FoState>();
  const [beeper, setBeeper] = useState("");
  const [pending, setPending] = useState<Partial<Record<AgentId, Pending>>>({});
  const [alerts, setAlerts] = useState<Partial<Record<AgentId, string>>>({});
  const [serviceNotice, setServiceNotice] = useState("");
  // The first status check only: onboarding waits on it, then never looks again.
  const [statusState, setStatusState] = useState<"pending" | "ready" | "failed">("pending");
  const [checking, setChecking] = useState(false);
  const activeSends = useRef(new Set<AgentId>());
  const modeRef = useRef(mode);
  const activeRef = useRef(active);
  const visibleChatRef = useRef(visibleChat);
  const refreshThread = useRef<(id: AgentId, changedDuringSync?: boolean) => void>(() => {});
  const refreshConnections = useRef<(force?: boolean) => void>(() => {});
  const timers = useRef(new Set<ReturnType<typeof setTimeout>>());
  const pendingRef = useRef<Partial<Record<AgentId, Pending>>>({});

  function updatePending(id: AgentId, value: Pending | undefined) {
    pendingRef.current = { ...pendingRef.current, [id]: value };
    setPending(pendingRef.current);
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
    setAlerts({});
    setMode(next);
    saveValue("mode", next);
  }

  useLayoutEffect(() => {
    visibleChatRef.current = visibleChat;
    if (mode !== "live" || !visibleChat) return;
    function markRead() {
      if (document.hidden || !visibleChat) return;
      setReadMarkers((current) => {
        const marker = current[visibleChat];
        return marker?.unread
          ? { ...current, [visibleChat]: { ...marker, unread: false, read: marker.latest } }
          : current;
      });
    }
    markRead();
    document.addEventListener("visibilitychange", markRead);
    return () => document.removeEventListener("visibilitychange", markRead);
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
    let initialized = false;
    let forceStatus = false;
    let linkingCheck: ReturnType<typeof setTimeout> | undefined;
    let grokObserver: AbortController | undefined;
    const grokStreaming = new Set<AgentId>();

    function receiveMessages(id: AgentId, messages: Message[]) {
      received.current[id] = messages;
      const incoming = messages.filter(isReply).at(-1);
      const visible = visibleChatRef.current === id && !document.hidden;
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
        return previous?.messages &&
          !previous.error &&
          JSON.stringify(previous.messages) === JSON.stringify(messages)
          ? current
          : { ...current, [id]: { messages } };
      });
      setOutbox((current) => removeConfirmed(current, id, messages));
      const awaiting = pendingRef.current[id];
      if (
        awaiting &&
        awaiting.state !== "sending" &&
        responses(messages).some((key) => !awaiting.known?.has(key))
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

    async function refresh(force = false) {
      forceStatus ||= force;
      if (
        (document.hidden && initialized && !forceStatus) ||
        checkingStatus ||
        controller.signal.aborted
      )
        return;
      checkingStatus = true;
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
          fo?: FoState;
        }>(forceThisCheck ? "/api/status?refresh=1" : "/api/status", undefined, controller.signal);
        if (controller.signal.aborted) return;
        setConnections(state.statuses);
        setStatusState("ready");
        clearTimeout(linkingCheck);
        if (linkingDot(state.statuses) || foReplying(state.statuses))
          linkingCheck = setTimeout(() => void refresh(), linkingCheckMs);
        setGrokBots(state.grokBots ?? []);
        setFo(state.fo);
        setBeeper(state.beeper);
        setServiceNotice("");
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
          setGrok({});
        }
        const now = Date.now();
        for (const id of connected.keys()) if (!state.statuses[id]?.ready) connected.delete(id);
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
            void syncThread(id, id === activeRef.current);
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
          setStatusState((current) => (current === "pending" ? "failed" : current));
        }
      } finally {
        checkingStatus = false;
        if (forceStatus && !controller.signal.aborted) void refresh();
      }
    }
    refreshConnections.current = refresh;
    refreshThread.current = (id, changedDuringSync = false) => {
      if (document.hidden && !connected.has(id)) void refresh(true);
      else {
        const target = connected.get(id);
        if (target?.inFlight && changedDuringSync) target.again = true;
        else void syncThread(id, true);
      }
    };
    const tick = () => void refresh();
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
    setDotTyping({});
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
      if (!controller.signal.aborted) {
        timer = setTimeout(() => void poll(), 2000);
      }
    }
    void poll();
    return () => {
      controller.abort();
      clearTimeout(timer);
    };
  }, [typingDots]);
  const linkedArchive = dotArchive.key === dotArchiveKey ? dotArchive : emptyDotArchive;
  useEffect(() => {
    setDotArchive(emptyDotArchive);
    if (!olderDotAvailable || !dotArchiveKey) return;
    const controller = new AbortController();
    archiveRequest.current = controller;
    setDotArchive({ ...emptyDotArchive, key: dotArchiveKey, loading: true });
    void inboxRequest<{ messages: Message[]; before: string | null }>(
      `/api/${archiveDot}/archive`,
      undefined,
      controller.signal,
    )
      .then((cached) => {
        if (!controller.signal.aborted)
          setDotArchive({
            key: dotArchiveKey,
            messages: cached.messages,
            before: cached.before ?? undefined,
            loading: false,
          });
      })
      .catch(() => {
        if (!controller.signal.aborted) setDotArchive({ ...emptyDotArchive, key: dotArchiveKey });
      })
      .finally(() => {
        if (archiveRequest.current === controller) archiveRequest.current = null;
      });
    return () => {
      archiveRequest.current?.abort();
      archiveRequest.current = null;
    };
  }, [archiveDot, olderDotAvailable, dotArchiveKey]);

  async function loadOlderDot() {
    if (
      !activeDot ||
      !olderDotAvailable ||
      dotArchive.key !== dotArchiveKey ||
      archiveRequest.current ||
      dotArchive.before === ""
    )
      return;
    const controller = new AbortController();
    archiveRequest.current = controller;
    setDotArchive((current) => ({ ...current, loading: true, error: undefined }));
    let before = dotArchive.before;
    const seen = new Set<string | undefined>();
    try {
      while (!controller.signal.aborted) {
        seen.add(before);
        const query = before ? `?before=${encodeURIComponent(before)}` : "";
        const page = await inboxRequest<{ messages: Message[]; before: string }>(
          `/api/${activeDot}/older${query}`,
          undefined,
          controller.signal,
        );
        if (controller.signal.aborted) return;
        const next = seen.has(page.before) ? "" : page.before;
        setDotArchive((current) => ({
          key: dotArchiveKey,
          before: next,
          messages: [
            ...new Map(
              [...page.messages, ...current.messages].map((message) => [message.id, message]),
            ).values(),
          ],
          loading: Boolean(next),
        }));
        if (!next) break;
        before = next;
      }
    } catch (error) {
      if (!controller.signal.aborted)
        setDotArchive((current) => ({
          ...current,
          loading: false,
          error: error instanceof Error ? error.message : "Could not load older Dot messages.",
        }));
    } finally {
      if (archiveRequest.current === controller) archiveRequest.current = null;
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
    const knownOutgoing = new Set(
      (live[id]?.messages || []).filter((item) => item.self).map((item) => item.id),
    );
    setOutbox((current) => ({
      ...current,
      [id]: [...(current[id] ?? []), { message: outgoing, known: knownOutgoing }],
    }));
    const known = new Set(responses(live[id]?.messages || []));
    updatePending(id, { id: identifier, state: "sending", since: Date.now(), known });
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
      setOutbox((current) => ({
        ...current,
        [id]: current[id]?.filter(({ message }) => message.id !== identifier),
      }));
      if (pendingRef.current[id]?.id === identifier) updatePending(id, undefined);
      if (modeRef.current === "live")
        setAlerts((current) => ({
          ...current,
          [id]: error instanceof Error ? error.message : "Could not confirm delivery.",
        }));
      return false;
    } finally {
      activeSends.current.delete(id);
    }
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
    alerts,
    serviceNotice,
    statusState,
    grok,
    grokBots,
    fo: mode === "live" ? fo : undefined,
    dotTyping,
    dotWorkingStatus,
    olderDot: olderDotAvailable
      ? {
          loading: dotArchive.key !== dotArchiveKey || linkedArchive.loading,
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
