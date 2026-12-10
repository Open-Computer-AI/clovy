import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";

const timeoutMs = 20000;
const options = { confirmed: true, timeoutMs };

export function voiceSessionPayload(session) {
  if (!session || typeof session !== "object" || Array.isArray(session)
      || typeof session.instructions !== "string" || !Array.isArray(session.tools)) {
    throw new TypeError("The Grok voice session was incomplete.");
  }
  const tools = session.tools.filter((tool) => tool && typeof tool.name === "string");
  // Grok's own client has the bot open the call if the caller stays quiet
  // for userFirstGraceMs, steered by greeting.direction.
  const greeting = session.greeting?.direction;
  const rawGrace = session.userFirstGraceMs;
  const grace = (typeof rawGrace === "number" || (typeof rawGrace === "string" && rawGrace.trim() !== ""))
    ? Number(rawGrace)
    : Number.NaN;
  return {
    instructions: session.instructions,
    tools,
    ...(typeof session.voice === "string" ? { voice: session.voice } : {}),
    ...(typeof greeting === "string" && greeting ? { greeting } : {}),
    ...(Number.isFinite(grace) ? { userFirstGraceMs: grace } : {}),
  };
}

export function voiceCredentialPayload(credential) {
  if (!credential || typeof credential.clientSecret !== "string" || !credential.clientSecret
      || typeof credential.websocketUrl !== "string" || typeof credential.model !== "string") {
    throw new TypeError("The Grok voice credential was incomplete.");
  }
  const url = new URL(credential.websocketUrl);
  if (url.protocol !== "wss:" || url.hostname !== "api.x.ai" || url.port && url.port !== "443"
      || url.username || url.password || url.hash) {
    throw new TypeError("Grok returned an unsupported voice endpoint.");
  }
  const rawExpires = credential.expiresAtUnixSeconds;
  const expiresAtUnixSeconds = (typeof rawExpires === "number" || (typeof rawExpires === "string" && rawExpires.trim() !== ""))
    ? Number(rawExpires)
    : Number.NaN;
  if (!Number.isFinite(expiresAtUnixSeconds)) {
    throw new TypeError("The Grok voice credential had no expiry.");
  }
  return {
    clientSecret: credential.clientSecret,
    expiresAtUnixSeconds,
    model: credential.model,
    websocketUrl: url.toString(),
  };
}

export async function startVoiceSession(server, { agentId, agentName, spokenLanguage = "en" }) {
  if (typeof agentId !== "string" || !agentId || typeof agentName !== "string" || !agentName) {
    throw new TypeError("A selected Grok Bot is required.");
  }
  const [credential, session] = await Promise.all([
    server.call("MintSandVoiceCallSecret", {}, options),
    server.call("VoiceCallHarnessSession", { agentId, agentName, spokenLanguage }, options),
  ]);
  return {
    credential: voiceCredentialPayload(credential),
    session: voiceSessionPayload(session),
  };
}

export async function invokeVoiceTool(server, { agentId, callId, name, input, line }) {
  if (typeof agentId !== "string" || typeof callId !== "string" || typeof name !== "string"
      || !input || typeof input !== "object" || Array.isArray(input) || !line || typeof line !== "object") {
    throw new TypeError("The Grok voice tool request was invalid.");
  }
  return server.call("VoiceCallHarnessTool", { agentId, callId, name, input, line }, options);
}

async function main(cli) {
  const fromNuncio = createRequire(pathToFileURL(cli));
  const core = pathToFileURL(fromNuncio.resolve("grokbot-core"));
  const { createServerTransport, createTokenSource } = await import(core);
  const server = createServerTransport(createTokenSource());
  const request = JSON.parse(readFileSync(0, "utf8"));
  if (request.action === "start") {
    return startVoiceSession(server, request);
  }
  if (request.action === "tool") {
    return invokeVoiceTool(server, request);
  }
  throw new TypeError("The Grok voice action was invalid.");
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv[2]).then(
    (result) => process.stdout.write(JSON.stringify(result)),
    () => {
      process.stdout.write(JSON.stringify({ error: "Grok voice could not reach the selected bot." }));
      process.exitCode = 1;
    },
  );
}
