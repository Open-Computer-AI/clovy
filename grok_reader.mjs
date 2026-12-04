import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath, pathToFileURL } from "node:url";

// Reads for Clovy that the live feed does not cover: an older page of a bot's
// conversation, and a file the bot posted. Both are read-only Grok calls.

export const HISTORY_PAGE = 50;
export const FILE_LIMIT = 50 * 1024 * 1024;
const CHUNK = 1024 * 1024;
const options = { timeoutMs: 20000 };

class ReaderError extends Error {}

/** A bot's own posted or received file: Grok refuses any other path. */
export function isBotFile(agentId, path) {
  const prefix = `/home/box/agent-data/agents/${agentId}/`;
  return typeof path === "string" && path.startsWith(prefix)
    && /^(assets|attachments)\/(?!\.\.?$)[^/]+$/.test(path.slice(prefix.length));
}

export async function readOlder(server, parse, { agentId, beforeSeq }) {
  if (typeof agentId !== "string" || !/^[0-9]+$/.test(String(beforeSeq))) {
    throw new ReaderError("Choose a point in the conversation to load before.");
  }
  const page = await server.call("ListGrokBotTranscriptEntries", {
    agentId, sessionId: "", limit: HISTORY_PAGE, beforeSeq: String(beforeSeq),
  }, options);
  const entries = parse(page?.entries ?? []);
  return { entries, more: (page?.entries ?? []).length >= HISTORY_PAGE };
}

export async function readFile(server, { agentId, path }) {
  if (!isBotFile(agentId, path)) throw new ReaderError("That file is not one of the bot's files.");
  const head = await server.call("ReadGrokBotAgentAttachmentChunk", { agentId, path }, options);
  const size = Number(head?.totalSize);
  if (!Number.isSafeInteger(size) || size < 0) throw new ReaderError("Grok did not say how big the file is.");
  if (size > FILE_LIMIT) throw new ReaderError("This file is larger than 50 MiB. Open it in Grok's app.");
  const parts = [];
  for (let offset = 0; offset < size; offset += CHUNK) {
    const length = Math.min(CHUNK, size - offset);
    const chunk = await server.call("ReadGrokBotAgentAttachmentChunk", { agentId, path, offset, length }, options);
    const data = Buffer.from(typeof chunk?.data === "string" ? chunk.data : "", "base64");
    if (data.length !== length) throw new ReaderError("Grok sent an incomplete file. Try again.");
    parts.push(data);
  }
  return Buffer.concat(parts, size);
}

async function main(cli) {
  const fromNuncio = createRequire(pathToFileURL(cli));
  const core = pathToFileURL(fromNuncio.resolve("grokbot-core"));
  const { createServerTransport, createTokenSource, parseTranscriptEntries } = await import(core);
  const server = createServerTransport(createTokenSource());
  const request = JSON.parse(readFileSync(0, "utf8"));
  if (request.action === "history") {
    process.stdout.write(JSON.stringify(await readOlder(server, parseTranscriptEntries, request)));
    return;
  }
  if (request.action === "file") {
    process.stdout.write(await readFile(server, request));
    return;
  }
  throw new ReaderError("The Grok read was invalid.");
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  main(process.argv[2]).catch((error) => {
    process.stderr.write(error instanceof ReaderError ? error.message : "Grok could not be reached.");
    process.exitCode = 1;
  });
}
