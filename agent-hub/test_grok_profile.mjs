import assert from "node:assert/strict";
import { test } from "node:test";
import { profileChange } from "./grok_profile.mjs";

const current = { name: "Scout", description: "Brief", title: "Researcher", avatarShape: "blob", avatarColor: "black" };

test("keeps the rest of the gateway profile and normalizes the name", () => {
  assert.deepEqual(profileChange(current, { name: "  Field   Scout ", avatarColor: "violet" }), {
    ...current, name: "Field Scout", avatarColor: "violet",
  });
});

test("sends nothing when the edit matches the bot", () => {
  assert.equal(profileChange(current, { name: "Scout", avatarShape: "blob", avatarColor: "black" }), null);
});

test("rejects names and avatars Grok's sidebar cannot show", () => {
  for (const edit of [{ name: "" }, { name: "a\u0000b" }, { name: "x".repeat(41) }, { name: 3 },
    { avatarShape: "star" }, { avatarColor: "#fff" }]) {
    assert.throws(() => profileChange(current, edit));
  }
});
