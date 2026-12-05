import { invoke } from "@tauri-apps/api/core";

/**
 * Linking a Dot with the ChatGPT account already on this Mac, or with ChatGPT
 * sign-in on OpenAI's page. Agent Hub does the work and never hands a token to
 * the web view: these replies carry emails, codes and states only.
 */

export type DeviceStatus = {
  state: "idle" | "pending" | "linked" | "expired" | "failed";
  code?: string;
  detail?: string;
  added?: boolean;
};

/** What Agent Hub says while an account still works but could not be renewed. */
const RENEW_FAILED = "Sign in again soon.";

function reason(error: unknown, fallback: string): Error {
  if (typeof error === "string" && error.trim()) return new Error(error);
  if (error instanceof Error) return error;
  return new Error(fallback);
}

async function ask<T>(command: string, fallback: string): Promise<T> {
  try {
    return JSON.parse(await invoke<string>(command)) as T;
  } catch (error) {
    throw reason(error, fallback);
  }
}

/** The account on this Mac Clovy may use, if any. Missing or unreachable reads as none. */
export async function localAccount(): Promise<{ email?: string; linked?: boolean }> {
  try {
    return await ask("dot_local_account", "");
  } catch {
    return {};
  }
}

export async function importLocal(): Promise<{ added: boolean }> {
  const result = await ask<{ added?: boolean }>("dot_import", "Could not link the Dot. Try again.");
  return { added: Boolean(result.added) };
}

export function startDevice(): Promise<{ code: string; url: string }> {
  return ask("dot_device_start", "ChatGPT sign-in did not start. Try again.");
}

export function deviceStatus(): Promise<DeviceStatus> {
  return ask("dot_device_status", "ChatGPT sign-in did not finish. Try again.");
}

/** Open OpenAI's code page again in the default browser. */
export async function openDevicePage(): Promise<void> {
  await ask("dot_device_open", "Could not open the OpenAI page.");
}

export async function cancelDevice(): Promise<void> {
  await ask("dot_device_cancel", "");
}

/** The line under a device sign-in row. Empty when there is nothing to say. */
export function deviceLine(status: DeviceStatus): string {
  switch (status.state) {
    case "pending":
      return "Enter this code on the OpenAI page. Waiting for you to approve.";
    case "expired":
      return "The code expired. Start again.";
    case "failed":
      return status.detail || "ChatGPT sign-in did not finish. Try again.";
    case "linked":
      return status.added
        ? "That was a different ChatGPT account, so Clovy added it as a new account."
        : "";
    default:
      return "";
  }
}

/** Whether a connected account's detail says Clovy could not renew its sign-in. */
export function needsSignInSoon(detail: string | undefined): boolean {
  return Boolean(detail?.startsWith(RENEW_FAILED));
}
