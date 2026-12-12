// One `security -i` command line for saving a secret through stdin, which
// keeps it out of process arguments. security -i splits lines of 4096 bytes
// or more, which would store the secret cut off, so those are refused.
export const SECURITY_LINE_LIMIT = 4096;

export function securityAddLine(account, service, secret) {
  const line = `add-generic-password -U -a ${account} -s ${service} -w ${secret}\n`;
  if (Buffer.byteLength(line, "utf8") >= SECURITY_LINE_LIMIT) {
    throw Object.assign(new Error("These Grok credentials are too large to save in Keychain."), {
      code: "keychain_too_large",
    });
  }
  return line;
}
