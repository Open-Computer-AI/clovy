import assert from "node:assert/strict";
import test from "node:test";
import { FILE_LIMIT, isBotFile, readFile, readOlder } from "./grok_reader.mjs";

const agent = "11111111-1111-1111-1111-111111111111";
const own = `/home/box/agent-data/agents/${agent}/assets/brief.md`;

test("only a bot's own assets and attachments are readable", () => {
  assert.equal(isBotFile(agent, own), true);
  assert.equal(isBotFile(agent, own.replace("assets", "attachments")), true);
  assert.equal(isBotFile(agent, own.replace(agent, "someone-else")), false);
  assert.equal(isBotFile(agent, `/home/box/agent-data/agents/${agent}/assets/../secrets`), false);
  assert.equal(isBotFile(agent, `/home/box/agent-data/agents/${agent}/memory/notes.md`), false);
});

test("a file is read in chunks and checked for size", async () => {
  const data = Buffer.alloc(1024 * 1024 + 5, 7);
  const calls = [];
  const server = {
    async call(method, body) {
      calls.push(body);
      if (body.offset === undefined) return { totalSize: String(data.length) };
      return { data: data.subarray(body.offset, body.offset + body.length).toString("base64") };
    },
  };
  assert.deepEqual(await readFile(server, { agentId: agent, path: own }), data);
  assert.equal(calls.length, 3);
  const huge = { call: async () => ({ totalSize: String(FILE_LIMIT + 1) }) };
  await assert.rejects(readFile(huge, { agentId: agent, path: own }), /larger than 50 MiB/);
  const short = { call: async (method, body) => (body.offset === undefined ? { totalSize: "10" } : { data: "" }) };
  await assert.rejects(readFile(short, { agentId: agent, path: own }), /incomplete/);
  await assert.rejects(readFile(server, { agentId: agent, path: "/etc/passwd" }), /not one of the bot's files/);
});

test("older history pages before a seq", async () => {
  let request;
  const server = { call: async (method, body) => { request = body; return { entries: [{ seq: "1" }] }; } };
  const page = await readOlder(server, (rows) => rows, { agentId: agent, beforeSeq: "40" });
  assert.deepEqual(request, { agentId: agent, sessionId: "", limit: 50, beforeSeq: "40" });
  assert.deepEqual(page, { entries: [{ seq: "1" }], more: false });
  await assert.rejects(readOlder(server, (rows) => rows, { agentId: agent, beforeSeq: "4 0" }));
});
