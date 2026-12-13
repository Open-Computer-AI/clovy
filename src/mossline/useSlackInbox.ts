import { invoke, isTauri } from "@tauri-apps/api/core";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { localValue, type Message, type Mode, saveValue } from "./model";
import { slackMarkdown, slackPlain } from "./slackFormat";
import { inboxRequest } from "./useInbox";

export type SlackThread = Message & {
  replies: number;
  lastReply: string;
  /** Slack's own name for an assistant thread, when it has one. */
  title?: string;
  /** The thread's latest reply, and whether you sent it. */
  preview?: string;
  previewSelf?: boolean;
};
type Status = { ready: boolean; live: boolean; workspace?: string; manifest?: object };
type List = { threads: SlackThread[]; next?: string };
type SlackMessage = Message & { appSent?: boolean };
type History = { messages: SlackMessage[]; next?: string };
type SlackComposer = { url: string; team: string; channel: string; root: string };
type PendingSend = {
  id: string;
  text: string;
  draft: string;
  after: string;
  started: number;
  timer?: ReturnType<typeof setTimeout>;
};
type Update = {
  revision: number;
  live: boolean;
  missed: boolean;
  events: { reset?: boolean; thread?: string; incoming?: boolean; ts?: string }[];
};
/** `count` is how many replies came in since you last read the thread. */
type Mark = { seen?: string; unread?: boolean; count?: number };

function merge<T extends { id: string }>(previous: T[], incoming: T[]) {
  return Array.from(new Map([...previous, ...incoming].map((item) => [item.id, item])).values());
}

function slackText(text: string) {
  return text.replace(/&(?:amp|lt|gt);/g, (entity) => {
    if (entity === "&amp;") return "&";
    return entity === "&lt;" ? "<" : ">";
  });
}

async function openComposer(root: string, text?: string) {
  if (!isTauri()) throw new Error("Open the Clovy desktop app to send through Slack.");
  const target = await inboxRequest<SlackComposer>(`/api/slack/threads/${root}/composer`);
  await invoke("open_slack_composer", { ...target, text });
}

const sampleThreads: SlackThread[] = [
  {
    id: "1",
    text: "Who should we reach out to after the voice AI meetup?",
    self: true,
    timestamp: "2026-11-30T10:00:00Z",
    replies: 3,
    lastReply: "1796040000.000004",
    preview:
      "Mention the question they asked at the meetup and offer a short demo on a call flow they already use.",
  },
  {
    id: "2",
    text: "Can you pull together the competitor notes before tomorrow?",
    self: true,
    timestamp: "2026-11-29T10:00:00Z",
    replies: 1,
    lastReply: "1795950000.000005",
    preview:
      "I grouped the notes by setup time, pricing, and how each team measures successful calls.",
  },
  {
    id: "3",
    text: "What changed in the pilot checklist?",
    self: true,
    timestamp: "2026-11-28T10:00:00Z",
    replies: 2,
    lastReply: "1795860000.000006",
    preview: "Good call. I'll own the handoff review.",
    previewSelf: true,
  },
];
const sampleReplies: Record<string, Message[]> = {
  "1": [
    {
      id: "1a",
      text: "Two people asked about testing an agent on their existing phone line. I'd start there and offer to walk through one call together.",
      self: false,
    },
    { id: "1b", text: "Good call. What would you put in the first note?", self: true },
    {
      id: "1c",
      text: "Mention the question they asked at the meetup and offer a short demo on a call flow they already use.",
      self: false,
    },
  ],
  "2": [
    {
      id: "2a",
      text: "I grouped the notes by setup time, pricing, and how each team measures successful calls.",
      self: false,
    },
  ],
  "3": [
    {
      id: "3a",
      text: "We added a five-call dry run and set an owner for reviewing handoffs.",
      self: false,
    },
    { id: "3b", text: "Good call. I'll own the handoff review.", self: true },
  ],
};

export function useSlackInbox(mode: Mode, visible: boolean) {
  const sample = mode === "sample";
  const [status, setStatus] = useState<Status>();
  const [list, setList] = useState<List>({ threads: [] });
  const [selected, select] = useState<string>();
  const [history, setHistory] = useState<Record<string, History>>({});
  const [marks, setMarks] = useState<Record<string, Mark>>(() =>
    localValue("slackThreadMarks", {}),
  );
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(false);
  const [loadingMoreThreads, setLoadingMoreThreads] = useState(false);
  const [loadingMoreReplies, setLoadingMoreReplies] = useState(false);
  const [sendingThread, setSendingThread] = useState<string | null>(null);
  const [statusRetry, setStatusRetry] = useState(0);
  const pendingSend = useRef<PendingSend>();
  const moreCtrl = useRef<AbortController>();
  const location = useRef({ selected, visible });
  location.current = { selected, visible };
  const cursors = useRef<Record<string, string>>({});
  const latestMessages = useRef<Record<string, string>>({});
  const pagedList = useRef(false);

  const fail = useCallback((error: unknown) => {
    setError(
      error instanceof Error
        ? error.message
        : typeof error === "string"
          ? error
          : "Slack could not complete the request.",
    );
  }, []);
  const fetchList = useCallback(
    async (cursor = "", signal?: AbortSignal) => {
      try {
        const result = await inboxRequest<List>(
          `/api/slack/threads?cursor=${encodeURIComponent(cursor)}`,
          undefined,
          signal,
        );
        if (signal?.aborted) return;
        if (cursor) pagedList.current = true;
        setList((previous) => ({
          threads: merge(previous.threads, result.threads).sort((a, b) =>
            b.lastReply.localeCompare(a.lastReply),
          ),
          next: cursor || !pagedList.current ? result.next : previous.next,
        }));
        setMarks((previous) => {
          const next = { ...previous };
          for (const thread of result.threads) {
            const marker = previous[thread.id];
            if (!marker) next[thread.id] = { seen: thread.lastReply };
            else if (
              marker.seen &&
              thread.lastReply > marker.seen &&
              !(location.current.visible && location.current.selected === thread.id)
            ) {
              // The list only says something new arrived, not how much: at least one.
              next[thread.id] = {
                seen: thread.lastReply,
                unread: true,
                count: marker.unread ? (marker.count ?? 1) : 1,
              };
            }
          }
          return next;
        });
      } catch (error) {
        if (!signal?.aborted) fail(error);
      }
    },
    [fail],
  );
  const fetchThread = useCallback(
    async (id: string, cursor = "", after = "", signal?: AbortSignal) => {
      try {
        const page = await inboxRequest<History>(
          `/api/slack/threads/${id}?cursor=${encodeURIComponent(cursor)}&afterTs=${encodeURIComponent(after)}`,
          undefined,
          signal,
        );
        if (signal?.aborted) return;
        const pending = pendingSend.current;
        if (
          pending?.id === id &&
          page.messages.some((message) => {
            if (
              !message.self ||
              message.appSent ||
              !(message.id > pending.after) ||
              !(Number(message.id) >= pending.started)
            ) {
              return false;
            }
            const decoded = slackText(message.text).trim();
            if (decoded === pending.text) return true;
            // Slack rewrites URLs (`https://...` -> `<https://...|...>`) and entities.
            return slackPlain(message.text) === slackPlain(pending.text);
          })
        ) {
          clearTimeout(pending.timer);
          pendingSend.current = undefined;
          setDrafts((previous) =>
            previous[id] === pending.draft ? { ...previous, [id]: "" } : previous,
          );
          setSendingThread(null);
          void invoke("close_slack_composer").catch(() => {});
        }
        for (const message of page.messages) {
          if (!latestMessages.current[id] || message.id > latestMessages.current[id]) {
            latestMessages.current[id] = message.id;
          }
        }
        if (!after) cursors.current[id] = page.next || "";
        setHistory((previous) => {
          const old = previous[id];
          const messages = merge(old?.messages ?? [], page.messages).sort((a, b) =>
            a.id.localeCompare(b.id),
          );
          return { ...previous, [id]: { messages, next: after ? old?.next : page.next } };
        });
      } catch (error) {
        if (!signal?.aborted) fail(error);
      }
    },
    [fail],
  );

  useEffect(() => {
    void statusRetry;
    if (sample) return;
    const ctrl = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    let delay = 2000;
    const load = () => {
      void inboxRequest("/api/session", undefined, ctrl.signal)
        .then(() => inboxRequest<Status>("/api/slack/status", undefined, ctrl.signal))
        .then((next) => {
          if (!ctrl.signal.aborted) {
            setError("");
            setStatus(next);
          }
        })
        .catch((error) => {
          if (ctrl.signal.aborted) return;
          fail(error);
          timer = setTimeout(load, delay);
          delay = Math.min(delay * 2, 15_000);
        });
    };
    load();
    return () => {
      ctrl.abort();
      clearTimeout(timer);
    };
  }, [sample, fail, statusRetry]);

  useEffect(() => {
    if (sample) return;
    saveValue("slackThreadMarks", marks);
  }, [marks, sample]);

  useEffect(() => {
    if (sample || !status?.ready) return;
    const ctrl = new AbortController();
    let revision = 0;
    let listTimer: ReturnType<typeof setTimeout> | undefined;
    let threadTimer: ReturnType<typeof setTimeout> | undefined;
    let retry: ReturnType<typeof setTimeout> | undefined;
    void fetchList("", ctrl.signal);
    async function watch() {
      try {
        while (!ctrl.signal.aborted) {
          const update = await inboxRequest<Update>(
            `/api/slack/updates?after=${revision}`,
            undefined,
            ctrl.signal,
          );
          if (ctrl.signal.aborted) return;
          revision = update.revision;
          setStatus((current) =>
            current && current.live !== update.live ? { ...current, live: update.live } : current,
          );
          const current = location.current;
          let latestInOpenThread = "";
          let reloadList = update.missed;
          setMarks((previous) => {
            const next = { ...previous };
            for (const event of update.events) {
              if (!event.thread || !event.ts) continue;
              const marker = next[event.thread];
              const reading = current.visible && current.selected === event.thread;
              const fresh = Boolean(event.incoming && (!marker?.seen || event.ts > marker.seen));
              const unread = !reading && Boolean(marker?.unread || fresh);
              next[event.thread] = {
                seen: marker?.seen && marker.seen > event.ts ? marker.seen : event.ts,
                unread,
                count: unread ? (marker?.unread ? (marker.count ?? 1) : 0) + (fresh ? 1 : 0) : 0,
              };
            }
            return update.events.some((event) => event.thread) ? next : previous;
          });
          for (const event of update.events) {
            if (event.reset || event.thread) reloadList = true;
            if (current.visible && event.thread === current.selected && event.ts) {
              latestInOpenThread = event.ts;
            }
          }
          if (reloadList) {
            clearTimeout(listTimer);
            listTimer = setTimeout(() => void fetchList("", ctrl.signal), 850);
          }
          if (current.visible && current.selected && (latestInOpenThread || update.missed)) {
            clearTimeout(threadTimer);
            const id = current.selected;
            const latest = latestMessages.current[id];
            const after = latest && latestInOpenThread > latest ? latest : "";
            threadTimer = setTimeout(() => void fetchThread(id, "", after, ctrl.signal), 350);
          }
        }
      } catch {
        if (ctrl.signal.aborted) return;
        setStatus((current) => current && { ...current, live: false });
        retry = setTimeout(watch, 3000);
      }
    }
    void watch();
    return () => {
      ctrl.abort();
      clearTimeout(retry);
      clearTimeout(listTimer);
      clearTimeout(threadTimer);
    };
  }, [sample, status?.ready, fetchList, fetchThread]);

  useEffect(() => {
    if (sample || !visible || !selected || !status?.ready) return;
    setError("");
    setMarks((current) => {
      const marker = current[selected];
      return marker?.unread
        ? { ...current, [selected]: { ...marker, unread: false, count: 0 } }
        : current;
    });
    const ctrl = new AbortController();
    setLoading(true);
    void fetchThread(selected, "", "", ctrl.signal).finally(() => {
      if (!ctrl.signal.aborted) setLoading(false);
    });
    return () => ctrl.abort();
  }, [sample, visible, selected, status?.ready, fetchThread]);

  useEffect(
    () => () => {
      clearTimeout(pendingSend.current?.timer);
      pendingSend.current = undefined;
      moreCtrl.current?.abort();
    },
    [],
  );

  const threads = sample ? sampleThreads : list.threads;
  const thread = threads.find((thread) => thread.id === selected);
  const raw = selected
    ? sample
      ? thread
        ? [thread, ...(sampleReplies[selected] ?? [])]
        : []
      : history[selected]?.messages
    : undefined;
  // Slack's markup turned into the chat's markdown, once per loaded page.
  const messages = useMemo(
    () => (raw ?? []).map((message) => ({ ...message, text: slackMarkdown(message.text) })),
    [raw],
  );
  const value = selected ? (drafts[selected] ?? "") : "";

  const sending = Boolean(selected && sendingThread === selected);

  return {
    status,
    sample,
    threads,
    selected,
    select,
    thread,
    messages,
    value,
    error,
    loading,
    loadingMoreThreads,
    loadingMoreReplies,
    sending,
    retryStatus: () => {
      setError("");
      setStatusRetry((n) => n + 1);
    },
    cancelSending: sending
      ? () => {
          clearTimeout(pendingSend.current?.timer);
          pendingSend.current = undefined;
          setSendingThread(null);
          void invoke("close_slack_composer").catch(() => {});
        }
      : undefined,
    openInSlack:
      !sample && selected && isTauri()
        ? () => {
            setError("");
            void openComposer(selected).catch(fail);
          }
        : undefined,
    unread: sample ? { "2": { unread: visible && selected !== "2", count: 2 } } : marks,
    hasUnread: !sample && Object.values(marks).some((mark) => mark.unread),
    /** Replies waiting across every thread, for the sidebar's Slack row. */
    unreadTotal: sample
      ? 0
      : Object.values(marks).reduce(
          (sum, mark) => sum + (mark.unread ? Math.max(1, mark.count ?? 1) : 0),
          0,
        ),
    moreThreads:
      !sample && list.next && !loadingMoreThreads
        ? () => {
            const nextCursor = list.next;
            if (!nextCursor) return;
            moreCtrl.current?.abort();
            const ctrl = new AbortController();
            moreCtrl.current = ctrl;
            setLoadingMoreThreads(true);
            void fetchList(nextCursor, ctrl.signal).finally(() => {
              if (!ctrl.signal.aborted) setLoadingMoreThreads(false);
            });
          }
        : undefined,
    moreReplies:
      !sample && selected && history[selected]?.next && !loadingMoreReplies
        ? () => {
            const id = selected;
            const cursor = cursors.current[id];
            if (!cursor) return;
            moreCtrl.current?.abort();
            const ctrl = new AbortController();
            moreCtrl.current = ctrl;
            setLoadingMoreReplies(true);
            void fetchThread(id, cursor, "", ctrl.signal).finally(() => {
              if (!ctrl.signal.aborted) setLoadingMoreReplies(false);
            });
          }
        : undefined,
    setDraft(text: string) {
      if (selected) setDrafts((previous) => ({ ...previous, [selected]: text }));
    },
    async connect(credentials: { userToken: string; appToken: string; conversation: string }) {
      setError("");
      try {
        const result = await inboxRequest<Status>("/api/slack/connect", credentials);
        setList({ threads: [] });
        setHistory({});
        setMarks({});
        pagedList.current = false;
        cursors.current = {};
        latestMessages.current = {};
        select(undefined);
        setStatus(result);
        return true;
      } catch (error) {
        fail(error);
        return false;
      }
    },
    async send() {
      const text = value.trim();
      if (sample || !selected || !text || pendingSend.current) return;
      const id = selected;
      const attempt: PendingSend = {
        id,
        text,
        draft: value,
        after: latestMessages.current[id] ?? id,
        started: Date.now() / 1000 - 3,
      };
      pendingSend.current = attempt;
      setSendingThread(id);
      setError("");
      try {
        await openComposer(id, text);
        if (pendingSend.current !== attempt) return;
        attempt.timer = setTimeout(() => {
          void fetchThread(id, "", attempt.after).finally(() => {
            if (pendingSend.current !== attempt) return;
            pendingSend.current = undefined;
            setSendingThread(null);
            setError(
              "Slack hasn’t confirmed the send. Check the Slack window before trying again.",
            );
          });
        }, 42_000);
      } catch (error) {
        if (pendingSend.current !== attempt) return;
        pendingSend.current = undefined;
        setSendingThread(null);
        fail(error);
      }
    },
  };
}
