import { createHash, randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { isIP } from "node:net";
import { createRequire } from "node:module";
import { fileURLToPath, pathToFileURL } from "node:url";

class AttachmentError extends Error {}

async function uploadBytes({ url, headers }, data) {
  const target = new URL(url);
  if (
    target.protocol !== "https:" || target.username || target.password ||
    isIP(target.hostname.replace(/^\[|\]$/g, "")) ||
    !target.hostname.includes(".") || /\.(localhost|local|internal)\.?$/i.test(target.hostname)
  ) {
    throw new AttachmentError("Grok returned an unsupported attachment upload URL.");
  }
  const response = await fetch(target, {
    method: "PUT",
    headers,
    body: data,
    redirect: "error",
    signal: AbortSignal.timeout(45000),
  });
  await response.body?.cancel();
  if (!response.ok) throw new AttachmentError("Grok's file store rejected the upload.");
}

async function uploadChunks(server, upload, data, options) {
  const uploadId = randomUUID();
  const chunkSize = 1024 * 1024;
  for (let offset = 0; offset < data.length; offset += chunkSize) {
    const chunk = data.subarray(offset, offset + chunkSize);
    const response = await server.call("UploadGrokBotAgentAttachmentChunk", {
      agentId: upload.agentId, sessionId: upload.sessionId, uploadId, fileName: upload.fileName,
      totalSize: upload.sizeBytes, offset: String(offset), data: chunk.toString("base64"),
      sha256Hex: upload.sha256Hex,
    }, options);
    const end = offset + chunk.length;
    if (end === data.length && typeof response?.path === "string" && response.path) {
      return response.path;
    }
    if (Number(response?.receivedBytes) !== end || end === data.length) break;
  }
  throw new AttachmentError("Grok did not commit the complete attachment.");
}

async function uploadAttachment(server, checkAvailable, upload, data, options, put) {
  const start = await server.call("BeginGrokBotAttachmentUpload", {
    ...upload, supportsStoreAttachmentRefs: true, supportsMultipart: false,
  }, options);
  const uploadToken = start?.uploadToken;
  const mode = typeof start?.mode === "string" ? start.mode.replace(/^GROK_BOT_ATTACHMENT_UPLOAD_MODE_/, "") : start?.mode;
  if (["USE_BOX", 1].includes(mode)) {
    if (["too_many_uploads", "room_pending", "team_unavailable"].includes(start.useBoxReason)) {
      throw new AttachmentError("Grok's attachment storage is unavailable for this chat.");
    }
    const path = await uploadChunks(server, upload, data, options);
    await checkAvailable(upload.agentId);
    return path;
  }
  let alias;
  try {
    if (["REFUSED", 4].includes(mode)) {
      throw new AttachmentError("Grok declined this attachment. Check the file type, size, and storage quota.");
    }
    if (!["SINGLE_PUT", 2].includes(mode) || !uploadToken || !start.put?.url) {
      throw new AttachmentError("Open this bot in Grok to send files that require a different upload mode.");
    }
    await put(start.put, data);
    await checkAvailable(upload.agentId);
    const completed = await server.call("CompleteGrokBotAttachmentUpload", { uploadToken }, options);
    if (typeof completed?.alias !== "string" || !completed.alias) {
      throw new AttachmentError("Grok did not confirm the attachment upload.");
    }
    alias = completed.alias;
  } finally {
    if (!alias && uploadToken) {
      await server.call("AbortGrokBotAttachmentUpload", { uploadToken }, options).catch(() => {});
    }
  }
  return alias;
}

export async function sendGrokAttachment(server, checkAvailable, message, data, put = uploadBytes) {
  const { agentId, messageId, name, text } = message;
  const options = { timeoutMs: 10000 };
  const sessionId = "";
  await checkAvailable(agentId);
  const alias = await uploadAttachment(server, checkAvailable, {
    agentId, sessionId, fileName: name, sizeBytes: String(data.length),
    sha256Hex: createHash("sha256").update(data).digest("hex"),
  }, data, options, put);
  let response;
  try {
    response = await server.call("SendGrokBotUserMessage", {
      agentId, sessionId, messageId, text: text || name,
      attachmentPaths: [alias], attachmentNames: [name], sentAtMs: String(Date.now()),
    }, options);
  } catch {
    throw new AttachmentError("Grok did not confirm the send. Check the chat before retrying.");
  }
  if (response?.delivery?.endsWith?.("REFUSED")) {
    throw new AttachmentError("Grok refused the attachment message.");
  }
  if (response?.dispatched !== true) {
    throw new AttachmentError("Grok did not confirm the send. Check the chat before retrying.");
  }
}

async function main(cli) {
  const fromNuncio = createRequire(pathToFileURL(cli));
  const core = pathToFileURL(fromNuncio.resolve("grokbot-core"));
  const { createServerTransport, createTokenSource, isActive } = await import(core);
  const { parseAgentStatusesResponse } = await import(new URL("./agent-status.js", core));
  const server = createServerTransport(createTokenSource());
  const input = readFileSync(0);
  const separator = input.indexOf(10);
  const message = JSON.parse(input.subarray(0, separator).toString("utf8"));
  await sendGrokAttachment(server, async (agentId) => {
    const raw = await server.call("ListGrokBotAgentStatuses", { agentIds: [agentId] }, { timeoutMs: 5000 });
    const state = parseAgentStatusesResponse(raw).get(agentId);
    if (!state || isActive(state) || state.awaiting || state.boxHandoff) {
      throw new AttachmentError("Wait for Grok to finish its current turn before sending a file.");
    }
  }, message, input.subarray(separator + 1));
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  main(process.argv[2]).then(
    () => process.stdout.write(JSON.stringify({ queued: false })),
    (error) => {
      process.stdout.write(JSON.stringify({
        error: error instanceof AttachmentError ? error.message : "Grok could not upload this file.",
      }));
      process.exitCode = 1;
    },
  );
}
