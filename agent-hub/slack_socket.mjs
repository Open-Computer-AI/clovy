import { readFileSync } from "node:fs";
import { setTimeout as pause } from "node:timers/promises";

const config = JSON.parse(readFileSync(0, "utf8"));
const publish = (event) => process.stdout.write(JSON.stringify(event) + "\n");

async function openSocket() {
  const response = await fetch("https://slack.com/api/apps.connections.open", {
    method: "POST",
    headers: { Authorization: "Bearer " + config.app },
    signal: AbortSignal.timeout(12000),
    redirect: "error",
  });
  const info = await response.json();
  if (!info.ok) throw new Error("Slack Socket Mode is unavailable");
  const url = new URL(info.url);
  if (url.protocol !== "wss:" || !url.hostname.endsWith(".slack.com") || url.port ||
      url.username || url.password) throw new Error("Unexpected Slack Socket Mode address");
  await new Promise((resolve) => {
    const socket = new WebSocket(url);
    const startTimeout = setTimeout(() => socket.close(), 12000);
    socket.addEventListener("close", () => {
      clearTimeout(startTimeout);
      resolve();
    }, { once: true });
    socket.addEventListener("message", ({ data }) => {
      let envelope;
      try {
        envelope = JSON.parse(data);
      } catch {
        return;
      }
      if (envelope.type === "hello") {
        clearTimeout(startTimeout);
        publish({ live: true, reset: true });
      }
      if (envelope.type === "disconnect") socket.close();
      if (envelope.envelope_id) socket.send(JSON.stringify({ envelope_id: envelope.envelope_id }));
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
}

for (;;) {
  try {
    await openSocket();
  } catch {
    // Reconnect without writing Slack credentials or URLs to logs.
  }
  publish({ live: false });
  await pause(5000);
}
