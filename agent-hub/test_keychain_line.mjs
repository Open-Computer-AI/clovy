import assert from "node:assert/strict";
import { test } from "node:test";
import { securityAddLine, SECURITY_LINE_LIMIT } from "./keychain_line.mjs";

test("builds one add-generic-password line for security -i", () => {
  assert.equal(
    securityAddLine("acct-1", "Clovy Grok", "c2VjcmV0"),
    "add-generic-password -U -a acct-1 -s Clovy Grok -w c2VjcmV0\n",
  );
});

test("refuses a line security -i would split, instead of saving it cut off", () => {
  const secret = "A".repeat(SECURITY_LINE_LIMIT);
  assert.throws(() => securityAddLine("acct-1", "svc", secret), { code: "keychain_too_large" });
  assert.equal(SECURITY_LINE_LIMIT, 4096);
});
