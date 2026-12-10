import { readFileSync } from "node:fs";
import { setTimeout as pause } from "node:timers/promises";

const config = JSON.parse(readFileSync(0, "utf8"));
const publish = (event) => process.stdout.write(JSON.stringify(event) + "\n");

const AUTH_ERRORS = new Set(["invalid_auth", "token_revoked", "not_authed", "account_inactive"]);
const MAX_SILENT_MS = 10 * 60 * 1000;

async function openSocket() {
  const response = await fetch("https://slack.com/api/apps.connections.open", {
    method: "POST",
    headers: { Authorization: "Bearer " + config.app },
    signal: AbortSignal.timeout(12000),
    redirect: "error",
  });
  const info = await response.json();
  if (!info.ok) {
    const err = new Error("Slack Socket Mode is unavailable");
    err.authError = AUTH_ERRORS.has(info.error);
    throw err;
  }
  const url = new URL(info.url);
  if (url.protocol !== "wss:" || !url.hostname.endsWith(".slack.com") || url.port ||
      url.username || url.password) throw new Error("Unexpected Slack Socket Mode address");
  let connected = false;
  await new Promise((resolve) => {
    const socket = new WebSocket(url);
    const startTimeout = setTimeout(() => socket.close(), 12000);
    let idleTimeout = null;
    const armIdle = () => {
      if (idleTimeout) clearTimeout(idleTimeout);
      // Periodically refresh long-silent sockets to recover from half-open NAT/sleep drops.
      idleTimeout = setTimeout(() => socket.close(), MAX_SILENT_MS);
    };
    const cleanup = () => {
      clearTimeout(startTimeout);
      if (idleTimeout) clearTimeout(idleTimeout);
    };
    socket.addEventListener("close", () => {
      cleanup();
      resolve();
    }, { once: true });
    socket.addEventListener("error", () => {
      try { socket.close(); } catch {}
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
        publish({ live: true, reset: true });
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
      const incoming = message.user !== config.actor && (!event.subtype || event.subtype === "bot_message");
      publish({ thread, ts: message.ts, incoming });
    });
  });
  return connected;
}

let backoff = 2000;
for (;;) {
  try {
    const connected = await openSocket();
    if (connected) backoff = 2000;
  } catch (err) {
    if (err?.authError) {
      publish({ live: false, authError: true });
      process.exit(0);
    }
    // Reconnect without writing Slack credentials or URLs to logs.
  }
  publish({ live: false });
  await pause(backoff);
  backoff = Math.min(backoff * 2, 60000);
}
