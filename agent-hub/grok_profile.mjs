import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath, pathToFileURL } from "node:url";
import { colors, grokAvatar, shapes } from "./grok_avatar.mjs";

class ProfileError extends Error {}

const nameLimit = 40;
export const avatarColors = [...colors.keys(), "black"];

/** Folds Clovy's edit into the bot's gateway profile; returns null when nothing changes. */
export function profileChange(current, { name, avatarShape, avatarColor }) {
  const change = {};
  if (name !== undefined) {
    const clean = typeof name === "string" ? name.trim().replace(/\s+/gu, " ") : "";
    if (!clean || [...clean].length > nameLimit || /\p{Cc}/u.test(clean)) {
      throw new ProfileError(`Use a name of 1 to ${nameLimit} characters.`);
    }
    if (clean !== current.name) change.name = clean;
  }
  if (avatarShape !== undefined && avatarShape !== current.avatarShape) {
    if (!shapes.includes(avatarShape)) throw new ProfileError("Unknown Grok avatar shape.");
    change.avatarShape = avatarShape;
  }
  if (avatarColor !== undefined && avatarColor !== current.avatarColor) {
    if (!avatarColors.includes(avatarColor)) throw new ProfileError("Unknown Grok avatar color.");
    change.avatarColor = avatarColor;
  }
  return Object.keys(change).length ? { ...current, ...change } : null;
}

function describe(agentId, profile) {
  return {
    name: profile.name,
    avatarShape: profile.avatarShape ?? null,
    avatarColor: profile.avatarColor ?? null,
    profile: grokAvatar({ agentId, ...profile }),
  };
}

async function main(cli) {
  const fromNuncio = createRequire(pathToFileURL(cli));
  const core = pathToFileURL(fromNuncio.resolve("grokbot-core"));
  const { createGatewayTransport, createServerTransport, createTokenSource } = await import(core);
  const { gatewayProfile } = await import(new URL("./workforce-profile.js", core));
  const gateway = createGatewayTransport({ server: createServerTransport(createTokenSource()) });
  const { agentId, ...edit } = JSON.parse(readFileSync(0, "utf8"));
  const options = { timeoutMs: 20000 };
  const current = gatewayProfile(await gateway.call("listAgents", {}, options), agentId);
  const next = Object.keys(edit).length ? profileChange(current, edit) : null;
  if (!next) return describe(agentId, current);
  await gateway.call("updateAgent", { id: agentId, profile: next }, options);
  const saved = gatewayProfile(await gateway.call("listAgents", {}, options), agentId);
  if (saved.name !== next.name || saved.avatarShape !== next.avatarShape || saved.avatarColor !== next.avatarColor) {
    throw new ProfileError("Grok accepted the change but does not show it yet. Try again in a moment.");
  }
  return describe(agentId, saved);
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  main(process.argv[2]).then(
    (result) => process.stdout.write(JSON.stringify(result)),
    (error) => {
      process.stdout.write(JSON.stringify({
        error: error instanceof ProfileError ? error.message : "Grok could not update this bot.",
      }));
      process.exitCode = 1;
    },
  );
}
