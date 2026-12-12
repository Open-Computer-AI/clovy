/**
 * Unified persistent Node.js bridge worker for Clovy Agent Hub.
 *
 * Replaces 7 separate cold-start Node subprocesses (grok_feed, grok_reader,
 * grok_attachment, grok_profile, grok_avatar, grok_voice, slack_socket) with ONE
 * warm multiplexed JSON-RPC + streaming worker over stdin/stdout NDJSON.
 *
 * Benefits:
 * - Loads grokbot-core and HTTP/TLS transports ONCE per process (10x faster RPCs).
 * - Runs Grok live transcript stream and Slack Socket Mode inside one process.
 * - Clean request/response isolation with structured error codes.
 */

import { execFile, spawn } from "node:child_process";
import { chmodSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { homedir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { securityAddLine } from "./keychain_line.mjs";
import { setTimeout as pause } from "node:timers/promises";
import { pathToFileURL } from "node:url";

import { sendGrokAttachment } from "./grok_attachment.mjs";
import { grokAvatar } from "./grok_avatar.mjs";
import { profileChange } from "./grok_profile.mjs";
import { readFile, readOlder } from "./grok_reader.mjs";
import { invokeVoiceTool, startVoiceSession } from "./grok_voice.mjs";

const startedAt = Date.now();
const grokRuntimeCache = new Map();
const grokFeedAborts = new Map();
const grokLoginAborts = new Map();
const SLACK_AUTH_ERRORS = new Set(["invalid_auth", "token_revoked", "not_authed", "account_inactive"]);
const SLACK_MAX_SILENT_MS = 10 * 60 * 1000;
const EXTRA_GROK_SERVICE = "clovy-grok-account";

let slackAbort = null;

function emit(payload) {
  process.stdout.write(`${JSON.stringify(payload)}\n`);
}

function emitStream(stream, event) {
  emit({ stream, event });
}

function runSecurityCmd(args, stdinText) {
  return new Promise((resolve) => {
    const child = spawn("/usr/bin/security", args, { stdio: ["pipe", "pipe", "pipe"] });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (chunk) => { stdout += chunk.toString("utf8"); });
    child.stderr.on("data", (chunk) => { stderr += chunk.toString("utf8"); });
    child.on("error", () => resolve({ code: 127, stdout: "", stderr: "" }));
    child.on("close", (code) => resolve({ code: code ?? 1, stdout, stderr }));
    if (stdinText !== undefined) child.stdin.write(stdinText);
    child.stdin.end();
  });
}

function openExternalUrl(url) {
  return new Promise((resolve) => {
    const cmd = process.platform === "darwin" ? "/usr/bin/open" : "xdg-open";
    execFile(cmd, [url], { timeout: 10000 }, () => resolve());
  });
}

function accountCredentialStore(accountId) {
  const safeId = String(accountId || "").replace(/[^a-zA-Z0-9_-]/g, "");
  if (!safeId || safeId === "default") {
    throw Object.assign(new Error("Invalid Grok account slot."), { code: "invalid_params" });
  }
  const fallbackDir = join(homedir(), ".config", "mossline", "grok-accounts");
  const fallbackPath = join(fallbackDir, `${safeId}.json`);
  const onMac = process.platform === "darwin";

  const store = {
    async load() {
      if (!onMac) {
        try {
          const parsed = JSON.parse(readFileSync(fallbackPath, "utf8"));
          return parsed?.accessToken && parsed?.refreshToken ? parsed : undefined;
        } catch {
          return undefined;
        }
      }
      const res = await runSecurityCmd(["find-generic-password", "-a", safeId, "-s", EXTRA_GROK_SERVICE, "-w"]);
      if (res.code !== 0) return undefined;
      try {
        const parsed = JSON.parse(Buffer.from(res.stdout.trim(), "base64").toString("utf8"));
        return parsed?.accessToken && parsed?.refreshToken ? parsed : undefined;
      } catch {
        return undefined;
      }
    },
    async save(pair) {
      if (!onMac) {
        mkdirSync(fallbackDir, { recursive: true, mode: 0o700 });
        writeFileSync(fallbackPath, JSON.stringify(pair), { encoding: "utf8", mode: 0o600 });
        try { chmodSync(fallbackPath, 0o600); } catch {}
        return;
      }
      const encoded = Buffer.from(JSON.stringify(pair), "utf8").toString("base64");
      const res = await runSecurityCmd(["-i"], securityAddLine(safeId, EXTRA_GROK_SERVICE, encoded));
      if (res.code !== 0) {
        throw Object.assign(new Error("Could not save Grok account credentials in Keychain."), { code: "keychain_error" });
      }
      const saved = await store.load();
      if (saved?.accessToken !== pair.accessToken || saved?.refreshToken !== pair.refreshToken) {
        throw Object.assign(new Error("Could not verify the saved Grok credentials in Keychain."), {
          code: "keychain_error",
        });
      }
    },
    async clear() {
      if (!onMac) {
        try { rmSync(fallbackPath, { force: true }); } catch {}
        return true;
      }
      const res = await runSecurityCmd(["delete-generic-password", "-a", safeId, "-s", EXTRA_GROK_SERVICE]);
      return res.code === 0;
    },
    async itemAccess() {
      return "silent";
    },
  };
  return store;
}

async function getGrokRuntime(cli, accountId = "default") {
  if (!cli || typeof cli !== "string") {
    throw Object.assign(new Error("Missing Nuncio CLI path."), { code: "invalid_params" });
  }
  const acct = typeof accountId === "string" && accountId ? accountId : "default";
  const cacheKey = `${cli}::${acct}`;
  const cached = grokRuntimeCache.get(cacheKey);
  if (cached) return cached;

  const fromNuncio = createRequire(pathToFileURL(cli));
  const coreUrl = pathToFileURL(fromNuncio.resolve("grokbot-core"));
  const core = await import(coreUrl);
  const { parseAgentStatusesResponse } = await import(new URL("./agent-status.js", coreUrl));
  const { gatewayProfile } = await import(new URL("./workforce-profile.js", coreUrl));
  const { loginWithBrowser } = await import(new URL("./auth-login.js", coreUrl));
  const tokenSource =
    acct === "default"
      ? core.createTokenSource()
      : core.createTokenSource({
          store: accountCredentialStore(acct),
          readAppToken: () => Promise.reject(new Error("Secondary Grok account is not signed in.")),
        });
  const server = core.createServerTransport(tokenSource);
  const gateway = core.createGatewayTransport({ server });

  const runtime = {
    core,
    server,
    gateway,
    parseAgentStatusesResponse,
    gatewayProfile,
    loginWithBrowser,
  };
  grokRuntimeCache.set(cacheKey, runtime);
  return runtime;
}

async function handleGrokProfile(params) {
  const { cli, accountId, agentId, ...edit } = params;
  const { gateway, gatewayProfile } = await getGrokRuntime(cli, accountId);
  const options = { timeoutMs: 20000 };
  const current = gatewayProfile(await gateway.call("listAgents", {}, options), agentId);
  const next = Object.keys(edit).length ? profileChange(current, edit) : null;
  const describe = (profile) => ({
    name: profile.name,
    avatarShape: profile.avatarShape ?? null,
    avatarColor: profile.avatarColor ?? null,
    profile: grokAvatar({ agentId, ...profile }),
  });
  if (!next) return describe(current);
  await gateway.call("updateAgent", { id: agentId, profile: next }, options);
  const saved = gatewayProfile(await gateway.call("listAgents", {}, options), agentId);
  if (
    saved.name !== next.name ||
    saved.avatarShape !== next.avatarShape ||
    saved.avatarColor !== next.avatarColor
  ) {
    throw Object.assign(
      new Error("Grok accepted the change but does not show it yet. Try again in a moment."),
      { code: "profile_stale" },
    );
  }
  return describe(saved);
}

async function handleGrokAttachment(params) {
  const { cli, accountId, message, dataBase64 } = params;
  const { core, server, parseAgentStatusesResponse } = await getGrokRuntime(cli, accountId);
  const data = Buffer.from(typeof dataBase64 === "string" ? dataBase64 : "", "base64");
  await sendGrokAttachment(
    server,
    async (agentId) => {
      const raw = await server.call("ListGrokBotAgentStatuses", { agentIds: [agentId] }, { timeoutMs: 5000 });
      const state = parseAgentStatusesResponse(raw).get(agentId);
      if (!state || core.isActive(state) || state.awaiting || state.boxHandoff) {
        throw Object.assign(
          new Error("Wait for Grok to finish its current turn before sending a file."),
          { code: "busy" },
        );
      }
    },
    message,
    data,
  );
  return { queued: false };
}

async function startGrokFeed({ cli, accountId = "default", agentIds, saved }) {
  const acct = typeof accountId === "string" && accountId ? accountId : "default";
  const prev = grokFeedAborts.get(acct);
  if (prev) {
    prev.abort();
    grokFeedAborts.delete(acct);
  }
  const controller = new AbortController();
  grokFeedAborts.set(acct, controller);
  const { core, server, parseAgentStatusesResponse } = await getGrokRuntime(cli, acct);
  const ids = new Set(agentIds || []);
  const limit = 50;
  const timeoutMs = 15000;

  const publishActivity = (agentId, status) => {
    const activity = status.awaiting || status.boxHandoff
      ? "waiting"
      : core.isActive(status) ? "working" : "idle";
    emitStream("grok", { agentId, activity });
  };

  const loadConversation = async (agentId) => {
    const snapshot = await server.call(
      "ListGrokBotTranscriptEntries",
      { agentId, sessionId: "", limit },
      { timeoutMs },
    );
    const entries = core.parseTranscriptEntries(snapshot.entries);
    const cursor = core.transcriptCursor(agentId, { generation: String(snapshot.generation ?? 0), entries });
    emitStream("grok", { agentId, transcript: { cursor, entries } });
    return cursor;
  };

  (async () => {
    try {
      const savedCursor = (id) => {
        const c = saved?.[id];
        if (c && typeof c === "object" && typeof c.generation === "string" && typeof c.afterUpdatedSeq === "string") {
          return { ...c, agentId: id };
        }
        return null;
      };
      const [conversations] = await Promise.all([
        Promise.allSettled((agentIds || []).map((id) => savedCursor(id) ?? loadConversation(id))),
        server
          .call("ListGrokBotAgents", {}, { timeoutMs })
          .then((roster) => {
            for (const profile of roster.agents ?? []) {
              if (ids.has(profile.agentId)) {
                emitStream("grok", { agentId: profile.agentId, profile: grokAvatar(profile) });
              }
            }
          })
          .catch(() => {}),
        server
          .call("ListGrokBotAgentStatuses", { agentIds: agentIds || [] }, { timeoutMs })
          .then((raw) => {
            for (const [agentId, status] of parseAgentStatusesResponse(raw)) {
              if (ids.has(agentId)) publishActivity(agentId, status);
            }
          })
          .catch(() => {}),
      ]);

      if (controller.signal.aborted) return;
      const open = new Map(
        conversations.flatMap((result) =>
          result.status === "fulfilled" && result.value?.agentId ? [[result.value.agentId, result.value]] : [],
        ),
      );
      if (!open.size) {
        emitStream("grok", { accountId: acct, closed: true });
        return;
      }

      for await (const event of core.watchTranscripts(server, [...open.values()], {
        timeoutMs: 20 * 60 * 1000,
        signal: controller.signal,
      })) {
        if (controller.signal.aborted) break;
        if (event.type === "connected") {
          for (const agentId of open.keys()) emitStream("grok", { agentId, streaming: true });
        }
        const { agentId } = event;
        const cursor = open.get(agentId);
        if (!cursor) continue;
        if (event.type === "cleared") {
          const cleared = core.transcriptCursor(agentId, { generation: event.generation, entries: [] });
          open.set(agentId, cleared);
          emitStream("grok", { agentId, transcript: { cursor: cleared, entries: [], replace: true } });
          break;
        }
        if (event.type === "cursor-too-old") {
          const page = await core.readTranscriptSince(
            server,
            { agentId, afterSeq: cursor.afterUpdatedSeq, limit },
            { timeoutMs },
          );
          if (page.generation !== cursor.generation || !page.entries?.length) {
            const reloaded = await loadConversation(agentId);
            open.set(agentId, reloaded);
          } else {
            const next = core.transcriptCursor(agentId, page, cursor.afterUpdatedSeq);
            open.set(agentId, next);
            emitStream("grok", { agentId, transcript: { cursor: next, entries: page.entries } });
          }
          break;
        }
        if (event.type === "agent-state") publishActivity(agentId, event.status);
        if (event.type === "rows") {
          const entries = event.entries.filter((entry) => core.compareSeq(entry.updatedSeq, cursor.afterUpdatedSeq) > 0);
          if (!entries.length) continue;
          const next = core.transcriptCursor(
            agentId,
            { generation: cursor.generation, entries },
            cursor.afterUpdatedSeq,
          );
          open.set(agentId, next);
          emitStream("grok", { agentId, transcript: { cursor: next, entries } });
        }
      }
    } catch {
      // Caller handles reconnects cleanly on stream close.
    } finally {
      if (grokFeedAborts.get(acct) === controller) {
        grokFeedAborts.delete(acct);
        emitStream("grok", { accountId: acct, closed: true });
      }
    }
  })();

  return { started: true };
}

function startSlackWatch(config) {
  if (slackAbort) {
    slackAbort.abort();
    slackAbort = null;
  }
  const controller = new AbortController();
  slackAbort = controller;

  (async () => {
    let backoff = 2000;
    while (!controller.signal.aborted) {
      let connected = false;
      try {
        const response = await fetch("https://slack.com/api/apps.connections.open", {
          method: "POST",
          headers: { Authorization: `Bearer ${config.app}` },
          signal: AbortSignal.any([AbortSignal.timeout(12000), controller.signal]),
          redirect: "error",
        });
        const info = await response.json();
        if (!info.ok) {
          const err = new Error("Slack Socket Mode is unavailable");
          err.authError = SLACK_AUTH_ERRORS.has(info.error);
          throw err;
        }
        const url = new URL(info.url);
        if (
          url.protocol !== "wss:" ||
          !url.hostname.endsWith(".slack.com") ||
          url.port ||
          url.username ||
          url.password
        ) {
          throw new Error("Unexpected Slack Socket Mode address");
        }
        await new Promise((resolve) => {
          const socket = new WebSocket(url);
          const startTimeout = setTimeout(() => socket.close(), 12000);
          let idleTimeout = null;
          const onAbort = () => {
            try {
              socket.close();
            } catch {}
          };
          controller.signal.addEventListener("abort", onAbort, { once: true });
          const armIdle = () => {
            if (idleTimeout) clearTimeout(idleTimeout);
            idleTimeout = setTimeout(() => socket.close(), SLACK_MAX_SILENT_MS);
          };
          const cleanup = () => {
            clearTimeout(startTimeout);
            if (idleTimeout) clearTimeout(idleTimeout);
            controller.signal.removeEventListener("abort", onAbort);
          };
          socket.addEventListener(
            "close",
            () => {
              cleanup();
              resolve();
            },
            { once: true },
          );
          socket.addEventListener("error", () => {
            try {
              socket.close();
            } catch {}
          });
          socket.addEventListener("message", ({ data }) => {
            armIdle();
            let envelope;
            try {
              envelope = JSON.parse(data);
            } catch {
              return;
            }
            if (envelope.envelope_id && socket.readyState === WebSocket.OPEN) {
              socket.send(JSON.stringify({ envelope_id: envelope.envelope_id }));
            }
            if (envelope.type === "hello") {
              clearTimeout(startTimeout);
              connected = true;
              emitStream("slack", { live: true, reset: true });
            }
            if (envelope.type === "disconnect") {
              socket.close();
              return;
            }
            if (envelope.type !== "events_api" || envelope.payload?.team_id !== config.team) return;
            const event = envelope.payload.event;
            if (event?.type !== "message" || event.channel !== config.channel) return;
            const message = event.message ?? event.previous_message ?? event;
            if (typeof message.ts !== "string" || !/^[0-9]{1,12}\.[0-9]{6}$/.test(message.ts)) return;
            const thread = message.thread_ts || message.ts;
            if (!/^[0-9]{1,12}\.[0-9]{6}$/.test(thread)) return;
            const incoming =
              message.user !== config.actor && (!event.subtype || event.subtype === "bot_message");
            emitStream("slack", { thread, ts: message.ts, incoming });
          });
        });
        if (connected) backoff = 2000;
      } catch (err) {
        if (controller.signal.aborted) break;
        if (err?.authError) {
          emitStream("slack", { live: false, authError: true });
          break;
        }
      }
      if (controller.signal.aborted) break;
      emitStream("slack", { live: false });
      try {
        await pause(backoff, undefined, { signal: controller.signal });
      } catch {
        break;
      }
      backoff = Math.min(backoff * 2, 60000);
    }
  })();

  return { started: true };
}

async function startGrokAccountLogin({ cli, accountId }) {
  const prev = grokLoginAborts.get(accountId);
  if (prev) {
    prev.abort();
    grokLoginAborts.delete(accountId);
  }
  const controller = new AbortController();
  grokLoginAborts.set(accountId, controller);
  const { loginWithBrowser } = await getGrokRuntime(cli, accountId);
  const store = accountCredentialStore(accountId);
  let loginUrl = null;
  let resolveUrl;
  const urlReady = new Promise((r) => { resolveUrl = r; });

  (async () => {
    try {
      await loginWithBrowser({
        store,
        openBrowser: true,
        signal: controller.signal,
        showUrl: (url) => {
          loginUrl = url;
          emitStream("grok-login", { accountId, state: "pending", url });
          resolveUrl(url);
        },
        openUrl: openExternalUrl,
      });
      grokRuntimeCache.delete(`${cli}::${accountId}`);
      emitStream("grok-login", { accountId, state: "linked" });
    } catch (err) {
      resolveUrl(null);
      if (!controller.signal.aborted) {
        emitStream("grok-login", {
          accountId,
          state: "failed",
          detail: err instanceof Error && err.message ? err.message : "Grok sign-in did not finish. Try again.",
        });
      }
    } finally {
      if (grokLoginAborts.get(accountId) === controller) {
        grokLoginAborts.delete(accountId);
      }
    }
  })();

  await Promise.race([urlReady, pause(4000)]);
  return { state: "pending", accountId, url: loginUrl, canReopen: Boolean(loginUrl) };
}

async function transcribeWithGrok(server, { agentId, agentName, pcmBase64, language = "en" }) {
  if (typeof WebSocket !== "function") {
    throw new Error("Node WebSocket is unavailable for Grok transcription.");
  }
  const pcm = Buffer.from(String(pcmBase64 || ""), "base64");
  if (!pcm.length) {
    throw new Error("No audio was recorded.");
  }
  const setup = await startVoiceSession(server, {
    agentId,
    agentName: agentName || "Grok Bot",
    spokenLanguage: language || "en",
  });
  const cred = setup?.credential;
  if (!cred?.websocketUrl || !cred?.clientSecret) {
    throw new Error("Grok did not provide a voice transcription session.");
  }
  const url = new URL(cred.websocketUrl);
  if (url.protocol !== "wss:" || url.hostname !== "api.x.ai") {
    throw new Error("Grok returned an unsupported voice endpoint.");
  }
  if (cred.model) url.searchParams.set("model", cred.model);

  return new Promise((resolve, reject) => {
    let settled = false;
    let partial = "";
    const socket = new WebSocket(url.toString(), [`xai-client-secret.${cred.clientSecret}`]);
    const finish = (fn, value) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      try {
        socket.close();
      } catch {}
      fn(value);
    };
    const timer = setTimeout(
      () => finish(reject, new Error("Grok transcription timed out.")),
      18000,
    );
    socket.addEventListener("open", () => {
      socket.send(
        JSON.stringify({
          type: "session.update",
          session: {
            turn_detection: null,
            audio: {
              input: {
                format: { type: "audio/pcm", rate: 24000 },
                transcription: {
                  model: "grok-transcribe",
                  language_hint: String(language || "en").slice(0, 12),
                },
              },
            },
          },
        }),
      );
    });
    socket.addEventListener("message", ({ data }) => {
      let event;
      try {
        event = JSON.parse(String(data));
      } catch {
        return;
      }
      if (event.type === "session.updated") {
        // Stream 24 kHz PCM16 in 48 KB (~1 second) chunks, then commit for transcription.
        const chunkBytes = 48000;
        for (let offset = 0; offset < pcm.length; offset += chunkBytes) {
          socket.send(
            JSON.stringify({
              type: "input_audio_buffer.append",
              audio: pcm.subarray(offset, offset + chunkBytes).toString("base64"),
            }),
          );
        }
        socket.send(JSON.stringify({ type: "input_audio_buffer.commit" }));
      } else if (event.type === "conversation.item.input_audio_transcription.delta") {
        if (typeof event.delta === "string") partial += event.delta;
      } else if (event.type === "conversation.item.input_audio_transcription.completed") {
        const text =
          typeof event.transcript === "string" && event.transcript.trim()
            ? event.transcript.trim()
            : partial.trim();
        finish(resolve, { text, provider: "grok" });
      } else if (
        event.type === "conversation.item.input_audio_transcription.failed" ||
        event.type === "error"
      ) {
        const msg = event?.error?.message || "Grok could not transcribe that audio.";
        finish(reject, new Error(String(msg)));
      }
    });
    socket.addEventListener("error", () => {
      finish(reject, new Error("Grok transcription connection failed."));
    });
    socket.addEventListener("close", () => {
      if (!settled) {
        if (partial.trim()) finish(resolve, { text: partial.trim(), provider: "grok" });
        else finish(reject, new Error("Grok transcription closed before finishing."));
      }
    });
  });
}

async function dispatch(method, params) {
  switch (method) {
    case "ping":
      return {
        ok: true,
        pid: process.pid,
        uptimeMs: Date.now() - startedAt,
        cachedCores: grokRuntimeCache.size,
      };
    case "grok.listAgents": {
      const { server } = await getGrokRuntime(params.cli, params.accountId);
      return server.call("ListGrokBotAgents", {}, { timeoutMs: 15000 });
    }
    case "grok.send": {
      const { server } = await getGrokRuntime(params.cli, params.accountId);
      const response = await server.call(
        "SendGrokBotUserMessage",
        {
          agentId: params.agentId,
          sessionId: "",
          messageId: params.messageId,
          text: params.text,
          sentAtMs: String(Date.now()),
        },
        { timeoutMs: 15000 },
      );
      return { queued: response?.delivery === "QUEUED", dispatched: response?.dispatched === true };
    }
    case "grok.accountLoginStart":
      return startGrokAccountLogin(params);
    case "grok.accountLoginCancel": {
      const ctrl = grokLoginAborts.get(params.accountId);
      if (ctrl) {
        ctrl.abort();
        grokLoginAborts.delete(params.accountId);
      }
      return { state: "idle" };
    }
    case "grok.accountSignOut": {
      const ctrl = grokLoginAborts.get(params.accountId);
      if (ctrl) {
        ctrl.abort();
        grokLoginAborts.delete(params.accountId);
      }
      const feedCtrl = grokFeedAborts.get(params.accountId);
      if (feedCtrl) {
        feedCtrl.abort();
        grokFeedAborts.delete(params.accountId);
      }
      for (const key of [...grokRuntimeCache.keys()]) {
        if (key.endsWith(`::${params.accountId}`)) grokRuntimeCache.delete(key);
      }
      const store = accountCredentialStore(params.accountId);
      const removed = await store.clear();
      return { removed };
    }
    case "grok.readOlder": {
      const { core, server } = await getGrokRuntime(params.cli, params.accountId);
      return readOlder(server, core.parseTranscriptEntries, params);
    }
    case "grok.readFile": {
      const { server } = await getGrokRuntime(params.cli, params.accountId);
      const data = await readFile(server, params);
      return { dataBase64: data.toString("base64") };
    }
    case "grok.sendAttachment":
      return handleGrokAttachment(params);
    case "grok.profile":
      return handleGrokProfile(params);
    case "grok.voiceStart": {
      const { server } = await getGrokRuntime(params.cli, params.accountId);
      return startVoiceSession(server, params);
    }
    case "grok.voiceTool": {
      const { server } = await getGrokRuntime(params.cli, params.accountId);
      return invokeVoiceTool(server, params);
    }
    case "grok.transcribe": {
      const { server } = await getGrokRuntime(params.cli, params.accountId);
      return transcribeWithGrok(server, params);
    }
    case "grok.inspector": {
      const { core, server } = await getGrokRuntime(params.cli, params.accountId);
      const agentId = params.agentId;
      const safe = async (fn, fallback) => {
        try {
          return await fn();
        } catch {
          return fallback;
        }
      };
      const [
        routinesRaw,
        teamFilesRaw,
        userFilesRaw,
        libraryDocsRaw,
        computersRaw,
        settingsRaw,
        analyticsRaw,
        tasksRaw,
        todosRaw,
        skillsRaw,
        pluginsRaw,
        memoriesRaw,
        meetingsRaw,
        subagentsRaw,
        emailsRaw,
      ] = await Promise.all([
        safe(() => server.call("ListGrokBotAgentAutomations", { agentId }, { timeoutMs: 12000 }), null),
        safe(
          () =>
            typeof core.listTeamFiles === "function"
              ? core.listTeamFiles(server, agentId)
              : server.call("ListGrokBotAgentFiles", { agentId }, { timeoutMs: 12000 }),
          null,
        ),
        safe(
          () =>
            typeof core.listOnlyYouFiles === "function"
              ? core.listOnlyYouFiles(server, agentId)
              : server.call("ListGrokBotUserStoreFiles", { agentId }, { timeoutMs: 12000 }),
          null,
        ),
        safe(() => server.call("ListGrokBotLibraryDocs", { agentId }, { timeoutMs: 10000 }), null),
        safe(() => server.call("ListGrokBotUserComputers", {}, { timeoutMs: 10000 }), null),
        safe(() => server.call("GetGrokBotUserRuntimeSettings", {}, { timeoutMs: 10000 }), null),
        safe(() => server.call("GetGrokBotAgentAnalytics", { agentId }, { timeoutMs: 10000 }), null),
        safe(() => server.call("ListGrokBotAgentTasks", { agentId }, { timeoutMs: 10000 }), null),
        safe(() => server.call("ListGrokBotAgentTodos", { agentId }, { timeoutMs: 10000 }), null),
        safe(() => server.call("ListGrokBotAgentSkills", { agentId }, { timeoutMs: 10000 }), null),
        safe(() => server.call("GetGrokBotAgentPlugins", { agentId }, { timeoutMs: 10000 }), null),
        safe(() => server.call("ListGrokBotUserBotMemories", { agentId }, { timeoutMs: 10000 }), null),
        safe(() => server.call("ListGrokBotAgentMeetings", { agentId }, { timeoutMs: 10000 }), null),
        safe(() => server.call("ListGrokBotSubagents", { agentId }, { timeoutMs: 10000 }), null),
        safe(() => server.call("ListGrokBotEmailInboxes", { agentId }, { timeoutMs: 10000 }), null),
      ]);
      let routines = [];
      if (routinesRaw && typeof core.parseRoutines === "function") {
        try {
          routines = core.parseRoutines(routinesRaw, "ListGrokBotAgentAutomations");
        } catch {
          routines = [];
        }
      } else if (Array.isArray(routinesRaw?.automations)) {
        routines = routinesRaw.automations.map((row) => {
          let rec = {};
          try {
            rec = JSON.parse(row.recordJson || "{}");
          } catch {}
          return {
            automationId: row.automationId || "",
            id: rec.id || "",
            name: rec.name || "Untitled routine",
            prompt: rec.prompt || "",
            trigger: rec.trigger?.type || "",
            schedule: rec.schedule || rec.trigger?.schedule || rec.triggerDescription || "",
            enabled: rec.isEnabled === true,
            nextRunAt: rec.nextRunAt || null,
          };
        });
      }
      const files = [];
      const teamList = Array.isArray(teamFilesRaw?.files) ? teamFilesRaw.files : [];
      for (const f of teamList) {
        files.push({
          section: "team",
          name: f.name || f.path || "File",
          path: f.path || f.name || "",
          sizeBytes: Number(f.sizeBytes || f.size || 0),
          mimeType: f.mimeType || f.contentType || "",
          updatedAt: f.updatedAt || f.createdAt || null,
        });
      }
      const userList = Array.isArray(userFilesRaw)
        ? userFilesRaw
        : Array.isArray(userFilesRaw?.files)
          ? userFilesRaw.files
          : [];
      for (const f of userList) {
        files.push({
          section: "only-you",
          name: f.name || f.path || "File",
          path: f.path || f.name || "",
          sizeBytes: Number(f.sizeBytes || f.size || 0),
          mimeType: f.mimeType || f.contentType || "",
          updatedAt: f.updatedAt || f.createdAt || null,
        });
      }
      const docsList = Array.isArray(libraryDocsRaw?.docs)
        ? libraryDocsRaw.docs
        : Array.isArray(libraryDocsRaw?.documents)
          ? libraryDocsRaw.documents
          : [];
      for (const d of docsList) {
        files.push({
          section: "team",
          name: d.title || d.name || "Document",
          path: d.path || d.id || "",
          sizeBytes: Number(d.sizeBytes || 0),
          mimeType: d.mimeType || "text/markdown",
          updatedAt: d.updatedAt || d.createdAt || null,
        });
      }
      const pickArr = (obj, ...keys) => {
        if (Array.isArray(obj)) return obj;
        for (const k of keys) {
          if (Array.isArray(obj?.[k])) return obj[k];
        }
        return [];
      };
      return {
        routines,
        files,
        computers: pickArr(computersRaw, "computers", "sandboxes"),
        tasks: pickArr(tasksRaw, "tasks", "items").slice(0, 25),
        todos: pickArr(todosRaw, "todos", "items").slice(0, 25),
        skills: pickArr(skillsRaw, "skills", "workflows", "items").slice(0, 30),
        plugins: pickArr(pluginsRaw, "plugins", "items").slice(0, 30),
        memories: pickArr(memoriesRaw, "memories", "items").slice(0, 25),
        meetings: pickArr(meetingsRaw, "meetings", "items").slice(0, 15),
        subagents: pickArr(subagentsRaw, "subagents", "agents", "items").slice(0, 15),
        emails: pickArr(emailsRaw, "inboxes", "emailInboxes", "items").slice(0, 10),
        settings: settingsRaw && typeof settingsRaw === "object" ? settingsRaw : {},
        analytics: analyticsRaw && typeof analyticsRaw === "object" ? analyticsRaw : {},
      };
    }
    case "grok.setVoice": {
      const { server } = await getGrokRuntime(params.cli, params.accountId);
      await server.call(
        "SetGrokBotAgentVoice",
        { agentId: params.agentId, voice: String(params.voice || "Liora") },
        { timeoutMs: 10000 },
      );
      return { ok: true, voice: String(params.voice || "Liora") };
    }
    case "grok.routineToggle": {
      const { core, server } = await getGrokRuntime(params.cli, params.accountId);
      const reply = await server.call(
        "SetGrokBotAgentAutomationEnabled",
        {
          agentId: params.agentId,
          automationId: params.automationId,
          isEnabled: Boolean(params.enabled),
        },
        { timeoutMs: 12000 },
      );
      let routines = [];
      if (reply && typeof core.parseRoutines === "function" && Array.isArray(reply.automations)) {
        routines = core.parseRoutines(reply, "SetGrokBotAgentAutomationEnabled");
      }
      return { ok: true, enabled: Boolean(params.enabled), routines };
    }
    case "grok.routineDelete": {
      const { server } = await getGrokRuntime(params.cli, params.accountId);
      await server.call(
        "DeleteGrokBotAgentAutomation",
        { agentId: params.agentId, automationId: params.automationId },
        { timeoutMs: 12000, confirmed: true },
      );
      return { deleted: true };
    }
    case "grok.fileDelete": {
      const { server } = await getGrokRuntime(params.cli, params.accountId);
      if (params.section === "team") {
        await server.call(
          "DeleteGrokBotAgentFile",
          { agentId: params.agentId, name: params.name },
          { timeoutMs: 12000, confirmed: true },
        );
      } else {
        await server.call(
          "DeleteGrokBotUserStoreFile",
          { agentId: params.agentId, path: params.path || params.name },
          { timeoutMs: 12000, confirmed: true },
        );
      }
      return { deleted: true };
    }
    case "grok.interrupt": {
      const { server } = await getGrokRuntime(params.cli, params.accountId);
      await server.call(
        "InterruptGrokBotAgentRun",
        { agentId: params.agentId, reason: "user_interrupt" },
        { timeoutMs: 10000 },
      );
      return { interrupted: true };
    }
    case "grok.computerUrl": {
      const { core, server } = await getGrokRuntime(params.cli, params.accountId);
      const raw = await server.call(
        "EnsureSandBoxWindow",
        { windowIndex: Number(params.windowIndex) || 1 },
        { timeoutMs: 25000 },
      );
      let url = "";
      if (typeof core.vncViewerUrl === "function") {
        url = core.vncViewerUrl(raw);
      } else {
        const vncUrl = String(raw?.vncUrl || "");
        const token = String(raw?.networkToken || "");
        if (!vncUrl || !token) throw new Error("Grok did not return a computer viewer URL.");
        const parsed = new URL(vncUrl);
        if (!parsed.searchParams.has("network_token")) parsed.searchParams.set("network_token", token);
        const path = parsed.searchParams.get("path") ?? "websockify";
        if (!path.includes("network_token=")) {
          parsed.searchParams.set("path", `${path}${path.includes("?") ? "&" : "?"}network_token=${token}`);
        }
        url = parsed.toString();
      }
      return { url };
    }
    case "grok.feedStart":
      return startGrokFeed(params);
    case "grok.feedStop": {
      if (params.accountId) {
        const ctrl = grokFeedAborts.get(params.accountId);
        if (ctrl) {
          ctrl.abort();
          grokFeedAborts.delete(params.accountId);
        }
      } else {
        for (const ctrl of grokFeedAborts.values()) ctrl.abort();
        grokFeedAborts.clear();
      }
      return { stopped: true };
    }
    case "slack.watchStart":
      return startSlackWatch(params);
    case "slack.watchStop":
      if (slackAbort) {
        slackAbort.abort();
        slackAbort = null;
      }
      return { stopped: true };
    default:
      throw Object.assign(new Error(`Unknown bridge method: ${method}`), { code: "method_not_found" });
  }
}

const rl = createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  let req;
  try {
    req = JSON.parse(trimmed);
  } catch {
    return;
  }
  const { id, method, params } = req;
  if (typeof id !== "number" || typeof method !== "string") return;
  dispatch(method, params || {}).then(
    (result) => emit({ id, result }),
    (error) =>
      emit({
        id,
        error: {
          code: error?.code || "bridge_error",
          message: error instanceof Error && error.message ? error.message : "Bridge request failed.",
        },
      }),
  );
});

rl.on("close", () => {
  for (const ctrl of grokFeedAborts.values()) ctrl.abort();
  grokFeedAborts.clear();
  for (const ctrl of grokLoginAborts.values()) ctrl.abort();
  grokLoginAborts.clear();
  if (slackAbort) slackAbort.abort();
  process.exit(0);
});
