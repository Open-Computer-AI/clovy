import assert from "node:assert/strict";
import { test } from "node:test";
import { sendGrokAttachment } from "./grok_attachment.mjs";

const input = { agentId: "selected-bot", messageId: "message", name: "example.txt", text: "Caption" };
const file = Buffer.from("synthetic file");

test("uses the completed store alias as a file on the selected bot's message", async () => {
  const calls = [];
  const target = { url: "https://store.example/upload", headers: { "content-type": "text/plain" } };
  const server = {
    async call(method, payload) {
      calls.push([method, payload]);
      if (method === "BeginGrokBotAttachmentUpload") return { mode: "SINGLE_PUT", uploadToken: "upload", put: target };
      if (method === "CompleteGrokBotAttachmentUpload") return { alias: "store-alias" };
      return { dispatched: true };
    },
  };
  await sendGrokAttachment(server, async (agentId) => {
    assert.equal(agentId, input.agentId);
  }, input, file, async (put, data) => {
    assert.deepEqual(put, target);
    assert.deepEqual(data, file);
  });
  assert.deepEqual(calls.map(([method]) => method), [
    "BeginGrokBotAttachmentUpload", "CompleteGrokBotAttachmentUpload", "SendGrokBotUserMessage",
  ]);
  assert.equal(calls[0][1].agentId, input.agentId);
  assert.equal(calls[0][1].sizeBytes, String(file.length));
  assert.deepEqual(calls[1][1], { uploadToken: "upload" });
  const { sentAtMs, ...send } = calls[2][1];
  assert.match(sentAtMs, /^\d+$/);
  assert.deepEqual(send, {
    agentId: input.agentId, messageId: input.messageId, text: "Caption", sessionId: "",
    attachmentPaths: ["store-alias"], attachmentNames: ["example.txt"],
  });
});

test("aborts an unfinished upload if Grok becomes busy and does not send", async () => {
  const calls = [];
  const server = {
    async call(method) {
      calls.push(method);
      return { mode: 2, uploadToken: "upload", put: { url: "https://store.example/upload" } };
    },
  };
  let available = true;
  await assert.rejects(sendGrokAttachment(server, async () => {
    if (!available) throw new Error("Busy");
  }, input, file, async () => {
    available = false;
  }), /Busy/);
  assert.deepEqual(calls, ["BeginGrokBotAttachmentUpload", "AbortGrokBotAttachmentUpload"]);
});

test("sends a Box-directed file only after all chunks reach the same bot", async () => {
  const data = Buffer.alloc(1024 * 1024 + 7, 42);
  const chunks = [];
  let sent;
  const server = {
    async call(method, payload) {
      if (method === "BeginGrokBotAttachmentUpload") {
        return { mode: "GROK_BOT_ATTACHMENT_UPLOAD_MODE_USE_BOX", useBoxReason: "client_unsupported" };
      }
      if (method === "UploadGrokBotAgentAttachmentChunk") {
        chunks.push(payload);
        return chunks.length === 1 ? { receivedBytes: String(1024 * 1024) } : { path: "/box/test.txt" };
      }
      assert.equal(method, "SendGrokBotUserMessage");
      sent = payload;
      return { dispatched: true };
    },
  };
  await sendGrokAttachment(server, async () => {}, input, data, async () => assert.fail("Presigned PUT"));
  assert.equal(chunks.length, 2);
  assert.equal(chunks[0].uploadId, chunks[1].uploadId);
  assert.deepEqual(chunks.map(({ offset, agentId }) => [offset, agentId]), [
    ["0", input.agentId], [String(1024 * 1024), input.agentId],
  ]);
  assert.deepEqual(Buffer.concat(chunks.map(({ data }) => Buffer.from(data, "base64"))), data);
  assert.deepEqual(sent.attachmentPaths, ["/box/test.txt"]);
  assert.equal(sent.agentId, input.agentId);
});
