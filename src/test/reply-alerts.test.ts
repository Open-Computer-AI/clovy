import { describe, expect, it } from "vitest";
import { freshReplies, replyPreview } from "../mossline/replyAlerts";

const reply = (id: string) => ({ id, timestamp: "2026-12-14T10:00:00Z" });

describe("freshReplies", () => {
  it("names a chat whose newest reply changed while you weren't looking", () => {
    const before = { grok: { latest: reply("a"), unread: false } };
    const after = { grok: { latest: reply("b"), read: reply("a"), unread: true } };
    expect(freshReplies(before, after)).toEqual(["grok"]);
  });

  it("stays quiet for a reply you saw arrive", () => {
    const before = { grok: { latest: reply("a"), unread: false } };
    const after = { grok: { latest: reply("b"), read: reply("b"), unread: false } };
    expect(freshReplies(before, after)).toEqual([]);
  });

  it("does not repeat a reply that was already unread", () => {
    const before = { grok: { latest: reply("b"), unread: true } };
    const after = { grok: { latest: reply("b"), unread: true } };
    expect(freshReplies(before, after)).toEqual([]);
  });

  it("alerts again when a second reply lands on an unread chat", () => {
    const before = { grok: { latest: reply("b"), unread: true } };
    const after = { grok: { latest: reply("c"), unread: true } };
    expect(freshReplies(before, after)).toEqual(["grok"]);
  });

  it("ignores a chat seen for the first time, so opening Clovy is silent", () => {
    expect(freshReplies({}, { grok: { latest: reply("a"), unread: true } })).toEqual([]);
  });
});

describe("replyPreview", () => {
  it("keeps short text as it is, on one line", () => {
    expect(replyPreview("Sure,\n\nsee you at  3")).toBe("Sure, see you at 3");
  });

  it("cuts long text at a word with an ellipsis", () => {
    const text = `${"word ".repeat(40)}end`;
    const preview = replyPreview(text);
    expect(preview.length).toBeLessThanOrEqual(121);
    expect(preview.endsWith("…")).toBe(true);
    expect(preview).not.toMatch(/\s…$/);
  });

  it("describes a reply with no text", () => {
    expect(replyPreview("")).toBe("Sent an attachment");
  });
});
