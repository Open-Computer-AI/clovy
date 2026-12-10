import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import { grokAvatar } from "./grok_avatar.mjs";

const [cli, ...agentIds] = process.argv.slice(2);
const fromNuncio = createRequire(pathToFileURL(cli));
const core = pathToFileURL(fromNuncio.resolve("grokbot-core"));
const {
  compareSeq,
  createServerTransport,
  createTokenSource,
  isActive,
  parseTranscriptEntries,
  readTranscriptSince,
  transcriptCursor,
  watchTranscripts,
} = await import(core);

const server = createServerTransport(createTokenSource());
const limit = 50;
const timeoutMs = 15000;
const write = (event) => process.stdout.write(`${JSON.stringify(event)}\n`);
const saved = JSON.parse(readFileSync(0, "utf8"));

function publishActivity(agentId, status) {
  const activity = status.awaiting || status.boxHandoff
    ? "waiting"
    : isActive(status) ? "working" : "idle";
  write({ agentId, activity });
}

async function publishProfiles(ids) {
  const roster = await server.call("ListGrokBotAgents", {}, { timeoutMs });
  for (const profile of roster.agents ?? []) {
    if (ids.has(profile.agentId)) {
      write({ agentId: profile.agentId, profile: grokAvatar(profile) });
    }
  }
}

async function publishStatuses(ids) {
  const { parseAgentStatusesResponse } = await import(new URL("./agent-status.js", core));
  const raw = await server.call("ListGrokBotAgentStatuses", { agentIds }, { timeoutMs });
  for (const [agentId, status] of parseAgentStatusesResponse(raw)) {
    if (ids.has(agentId)) publishActivity(agentId, status);
  }
}

async function loadConversation(agentId) {
  const snapshot = await server.call("ListGrokBotTranscriptEntries", { agentId, sessionId: "", limit }, { timeoutMs });
  const entries = parseTranscriptEntries(snapshot.entries);
  const cursor = transcriptCursor(agentId, { generation: String(snapshot.generation ?? 0), entries });
  write({ agentId, transcript: { cursor, entries } });
  return cursor;
}

async function watch() {
  const ids = new Set(agentIds);
  const savedCursor = (id) => {
    const c = saved?.[id];
    if (c && typeof c === "object" && typeof c.generation === "string" && typeof c.afterUpdatedSeq === "string") {
      return { ...c, agentId: id };
    }
    return null;
  };
  const [conversations] = await Promise.all([
    Promise.allSettled(agentIds.map((id) => savedCursor(id) ?? loadConversation(id))),
    publishProfiles(ids).catch(() => {}),
    publishStatuses(ids).catch(() => {}),
  ]);
  const open = new Map(conversations.flatMap((result) => result.status === "fulfilled" && result.value?.agentId
    ? [[result.value.agentId, result.value]] : []));
  if (!open.size) return;
  const cursors = [...open.values()];
  for await (const event of watchTranscripts(server, cursors, { timeoutMs: 20 * 60 * 1000 })) {
    if (event.type === "connected") {
      for (const agentId of open.keys()) write({ agentId, streaming: true });
    }
    const { agentId } = event;
    const cursor = open.get(agentId);
    if (!cursor) continue;
    if (event.type === "cleared") {
      const cleared = transcriptCursor(agentId, { generation: event.generation, entries: [] });
      open.set(agentId, cleared);
      write({ agentId, transcript: { cursor: cleared, entries: [], replace: true } });
      return;
    }
    if (event.type === "cursor-too-old") {
      const page = await readTranscriptSince(server, {
        agentId,
        afterSeq: cursor.afterUpdatedSeq,
        limit,
      }, { timeoutMs });
      if (page.generation !== cursor.generation || !page.entries?.length) {
        const reloaded = await loadConversation(agentId);
        open.set(agentId, reloaded);
      } else {
        const next = transcriptCursor(agentId, page, cursor.afterUpdatedSeq);
        open.set(agentId, next);
        write({ agentId, transcript: { cursor: next, entries: page.entries } });
      }
      return;
    }
    if (event.type === "agent-state") publishActivity(agentId, event.status);
    if (event.type === "rows") {
      const entries = event.entries.filter((entry) => compareSeq(entry.updatedSeq, cursor.afterUpdatedSeq) > 0);
      if (!entries.length) continue;
      const next = transcriptCursor(agentId, { generation: cursor.generation, entries }, cursor.afterUpdatedSeq);
      open.set(agentId, next);
      write({ agentId, transcript: { cursor: next, entries } });
    }
  }
}

try {
  await watch();
} catch {
  process.exitCode = 1;
}
