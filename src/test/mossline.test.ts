import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createElement } from "react";
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from "vitest";
import { pretendPlatform } from "./pretend-platform";
import { isLinuxPlatform } from "../lib/platform";
import { Mossline } from "../mossline/App";
import { ErrorBoundary } from "../mossline/ErrorBoundary";
import { GrokAvatar } from "../mossline/GrokAvatar";
import { downsampleToPcm16, encodeWavFromPcm16 } from "../mossline/useDictation";
import {
  linkify,
  slackMarkdown,
  slackPlain,
  slackDayLabel,
  slackTimeBreak,
} from "../mossline/slackFormat";
import {
  indexThread,
  matchesAgent,
  responses,
  threadMatchesNeedle,
  sampleThreads,
  sidebarLayout,
  unreadCount,
  waitMotion,
  quotedReplies,
  olderInserted,
  dotIds,
  linkingDot,
  agentInfo,
  foReplying,
  usingFoAccount,
} from "../mossline/model";

/** jsdom lays nothing out, so the tab strip reads 0px wide and folds tabs away; give it room. */
function roomForTabs() {
  const original = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientWidth");
  Object.defineProperty(HTMLElement.prototype, "clientWidth", {
    configurable: true,
    get() {
      return this.classList?.contains("tab-strip") ? 900 : 0;
    },
  });
  onTestFinished(() => {
    if (original) Object.defineProperty(HTMLElement.prototype, "clientWidth", original);
    else delete (HTMLElement.prototype as unknown as { clientWidth?: number }).clientWidth;
  });
}

beforeEach(() => {
  localStorage.clear();
  localStorage.setItem("mossline:mode", '"sample"');
  // These tests use the inbox as someone already past onboarding.
  localStorage.setItem("mossline:onboarding", "1");
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.stubGlobal("matchMedia", () => ({
    matches: false,
    addEventListener() {},
    removeEventListener() {},
  }));
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("Mossline onboarding", () => {
  function liveWithNothingConnected() {
    localStorage.removeItem("mossline:mode");
    localStorage.removeItem("mossline:onboarding");
    vi.stubGlobal(
      "fetch",
      vi.fn(async (path: string) => {
        if (path === "/api/status") {
          return Response.json({
            statuses: { fo: { label: "Needs setup", ready: false } },
          });
        }
        return Response.json({});
      }),
    );
  }

  it("shows onboarding on a fresh live install with nothing connected", async () => {
    liveWithNothingConnected();
    render(createElement(Mossline));
    expect(await screen.findByText("Welcome to Clovy")).toBeVisible();
    expect(screen.queryByRole("navigation", { name: "Inbox" })).toBeNull();
  });

  it("keeps the inbox on screen while the first status is still on its way", () => {
    liveWithNothingConnected();
    vi.stubGlobal(
      "fetch",
      vi.fn(() => new Promise<Response>(() => {})),
    );
    render(createElement(Mossline));
    expect(screen.getByRole("navigation", { name: "Inbox" })).toBeVisible();
    expect(screen.queryByText("Welcome to Clovy")).toBeNull();
  });

  it("opens the inbox and remembers it once onboarding is finished", async () => {
    liveWithNothingConnected();
    render(createElement(Mossline));
    fireEvent.click(await screen.findByRole("button", { name: "Get started" }));
    fireEvent.click(await screen.findByRole("button", { name: "Skip for now" }));
    fireEvent.click(await screen.findByRole("button", { name: "Open inbox" }));
    expect(await screen.findByRole("navigation", { name: "Inbox" })).toBeVisible();
    expect(localStorage.getItem("mossline:onboarding")).toBe("1");
  });
});

describe("Mossline", () => {
  it("opens Instinct with Boardy and the existing agents in the sidebar", () => {
    render(createElement(Mossline));
    expect(screen.getByRole("region", { name: "Instinct conversation" })).toBeVisible();
    expect(screen.queryByRole("button", { name: "Home" })).toBeNull();
    expect(screen.queryByText("Conversations")).toBeNull();
    expect(screen.getByRole("img", { name: "Clovy" })).toBeVisible();
    const inbox = screen.getByRole("navigation", { name: "Inbox" });
    for (const name of ["Instinct", "Fo", "Boardy", "Dot", "Grok Bot"]) {
      expect(inbox.textContent).toContain(name);
    }
    expect(Array.from(inbox.querySelectorAll("img"), (icon) => icon.getAttribute("src"))).toEqual(
      ["instinct", "fo", "boardy", "dot", "grok"].map((id) => `/agent-icons/${id}.png`),
    );
    expect(screen.getByRole("textbox", { name: "Message Instinct" })).toBeVisible();
  });

  it("opens a Slack thread with the existing chat renderer and a thread-specific composer", () => {
    render(createElement(Mossline));
    fireEvent.click(screen.getByRole("button", { name: "Instinct · Slack" }));
    const threads = screen.getByRole("navigation", { name: "Slack threads" });
    expect(threads).toBeVisible();
    fireEvent.click(within(threads).getByRole("button", { name: /voice AI meetup/ }));
    expect(document.querySelector(".mossline-slack-header")).toBeNull();
    const chat = screen.getByRole("region", { name: "Instinct · Slack conversation" });
    expect(chat).toBeVisible();
    expect(within(chat).getByText(/offer a short demo on a call flow/)).toBeVisible();
    expect(screen.getByPlaceholderText("Reply in thread…")).toBeVisible();
  });

  it("keeps opened Slack threads in tabs, with + bringing the list back", () => {
    roomForTabs();
    const { unmount } = render(createElement(Mossline));
    fireEvent.click(screen.getByRole("button", { name: "Instinct · Slack" }));
    const strip = () => within(screen.getByRole("tablist", { name: "Open tabs" }));
    expect(strip().getAllByRole("tab")).toHaveLength(1);
    expect(strip().getByRole("tab", { name: /Threads/ })).toBeVisible();
    fireEvent.click(
      within(screen.getByRole("navigation", { name: "Slack threads" })).getByRole("button", {
        name: /competitor notes/,
      }),
    );
    // Picking a thread turns the list tab into that thread, full width.
    expect(screen.queryByRole("navigation", { name: "Slack threads" })).toBeNull();
    expect(strip().getAllByRole("tab")).toHaveLength(1);
    expect(strip().getByRole("tab", { name: /competitor notes/ })).toHaveAttribute(
      "aria-selected",
      "true",
    );
    fireEvent.click(screen.getByRole("button", { name: "New tab" }));
    expect(screen.getByRole("navigation", { name: "Slack threads" })).toBeVisible();
    expect(strip().getAllByRole("tab")).toHaveLength(2);
    // A thread waiting in a tab you are not on shows its count there.
    const waiting = strip().getByRole("tab", { name: /competitor notes/ });
    expect(waiting.querySelector(".tab-badge")).toHaveTextContent("2");
    fireEvent.click(waiting);
    expect(screen.queryByRole("navigation", { name: "Slack threads" })).toBeNull();
    unmount();
    render(createElement(Mossline));
    fireEvent.click(screen.getByRole("button", { name: "Instinct · Slack" }));
    expect(strip().getAllByRole("tab")).toHaveLength(2);
  });

  it("groups Slack threads under the day they last moved, by title alone", () => {
    render(createElement(Mossline));
    fireEvent.click(screen.getByRole("button", { name: "Instinct · Slack" }));
    const threads = within(screen.getByRole("navigation", { name: "Slack threads" }));
    expect(threads.getByRole("heading", { name: /November 30th/ })).toBeVisible();
    const row = threads.getByRole("button", { name: /voice AI meetup/ });
    expect(row).toHaveTextContent(/^Who should we reach out to after the voice AI meetup\?$/);
  });

  it("sends from the signed-in Slack composer and shows its confirmed reply live", async () => {
    localStorage.setItem("mossline:mode", '"live"');
    vi.useFakeTimers();
    const root = "1796109100.846839";
    vi.setSystemTime(new Date(Number(root) * 1000));
    const native = vi.fn().mockResolvedValue(undefined);
    vi.stubGlobal("isTauri", true);
    vi.stubGlobal("__TAURI_INTERNALS__", { invoke: native, transformCallback: vi.fn(() => 1) });
    vi.stubGlobal("__TAURI_EVENT_PLUGIN_INTERNALS__", { unregisterListener: vi.fn() });
    const parent = { id: root, text: "Plan the pilot", self: true, replies: 2, lastReply: root };
    const standalone = {
      id: "1796109099.846839",
      text: "Standalone update",
      self: false,
      replies: 0,
      lastReply: "1796109099.846839",
    };
    const confirmation = { id: "1796109101.846839", text: "Can we use Friday?", self: true };
    const reply = { id: "1796109102.846839", text: "Friday works.", self: false };
    const target = {
      url: "https://example.slack.com/messages/D123/p1796109100846839?thread_ts=1796109100.846839",
      root,
      team: "T123",
      channel: "D123",
    };
    let emit = (_: Response) => {};
    let received = false;
    const transport = vi.fn(async (path: string) => {
      if (path === "/api/slack/status") return Response.json({ ready: true, live: true });
      if (path.startsWith("/api/slack/updates")) {
        return new Promise<Response>((resolve) => {
          emit = resolve;
        });
      }
      if (path.startsWith("/api/slack/threads?")) {
        return Response.json({ threads: [parent, standalone] });
      }
      if (path === `/api/slack/threads/${root}/composer`) return Response.json(target);
      if (path.startsWith(`/api/slack/threads/${root}`)) {
        return Response.json({ messages: received ? [parent, confirmation, reply] : [parent] });
      }
      return Response.json(path === "/api/session" ? { service: "agent-hub" } : { statuses: {} });
    });
    vi.stubGlobal("fetch", transport);
    await act(async () => render(createElement(Mossline)));
    fireEvent.click(screen.getByRole("button", { name: "Instinct · Slack" }));
    const threads = within(screen.getByRole("navigation", { name: "Slack threads" }));
    const filter = threads.getByRole("button", { name: "All messages" });
    expect(threads.queryByRole("button", { name: "Standalone update" })).toBeNull();
    fireEvent.click(filter);
    expect(threads.getByRole("button", { name: "Standalone update" })).toBeVisible();
    fireEvent.click(filter);
    expect(threads.queryByRole("button", { name: "Standalone update" })).toBeNull();
    await act(async () => fireEvent.click(threads.getByRole("button", { name: /Plan the pilot/ })));
    const open = screen.getByRole("button", { name: "Open in Slack" });
    expect(open).toHaveAttribute("title", "Open in Slack");
    expect(open).toHaveTextContent("");
    expect(open.querySelector("svg")).not.toBeNull();
    fireEvent.change(screen.getByPlaceholderText("Reply in thread…"), {
      target: { value: confirmation.text },
    });
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Send message" })));
    expect(native).toHaveBeenCalledWith(
      "open_slack_composer",
      { ...target, text: confirmation.text },
      undefined,
    );
    expect(screen.getByRole("textbox", { name: "Message Instinct on Slack" })).toHaveValue(
      confirmation.text,
    );
    received = true;
    await act(async () =>
      emit(
        Response.json({
          revision: 1,
          live: true,
          events: [{ thread: root, incoming: true, ts: reply.id }],
        }),
      ),
    );
    await act(async () => vi.advanceTimersByTime(350));
    expect(screen.getByText(reply.text)).toBeVisible();
    expect(screen.getAllByText(confirmation.text)).toHaveLength(1);
    expect(native).toHaveBeenCalledWith("close_slack_composer", {}, undefined);
    // Let the native listener promises unsubscribe before the Tauri stubs go away.
    cleanup();
    await Promise.resolve();
  });

  it("shows the original Clovy bubble immediately and renders replies as Markdown in the agent thread", async () => {
    localStorage.removeItem("mossline:mode");
    const rows = [{ id: "old", text: "Earlier reply", self: false }];
    let confirm: ((response: Response) => void) | undefined;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (path: string, request?: RequestInit) => {
        if (path === "/api/status") {
          return Response.json({ statuses: { instinct: { label: "Connected", ready: true } } });
        }
        if (path === "/api/messages/instinct") {
          return request?.method === "POST"
            ? new Promise<Response>((resolve) => {
                confirm = resolve;
              })
            : Response.json(rows);
        }
        return Response.json({});
      }),
    );
    render(createElement(Mossline));
    const draft = await screen.findByPlaceholderText("Message Instinct…");
    fireEvent.change(draft, { target: { value: "Quick check" } });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    const outgoing = await screen.findByText("Quick check", { selector: ".agent-user-turn p" });
    expect(outgoing.closest(".agent-timeline")).toHaveAttribute("data-home", "true");
    expect(outgoing.closest(".agent-user-turn")).toHaveAttribute("data-user-run-end", "true");
    expect(screen.getByRole("region", { name: "Instinct conversation" })).toBeVisible();
    expect(document.querySelector(".agent-typing-dots")).toBeInTheDocument();

    rows.push({ id: "sent", text: "Quick check", self: true });
    rows.push({ id: "answer", text: "**Checked**\n\n- One item", self: false });
    await act(async () => confirm?.(Response.json({ queued: false })));
    const answer = await screen.findByText("Checked");
    expect(answer.tagName).toBe("STRONG");
    expect(answer.closest(".agent-assistant-turn-body")).toBeInTheDocument();
    expect(screen.getAllByText("Quick check")).toHaveLength(1);
    expect(screen.getByText("One item").closest("li")).toBeInTheDocument();
  });

  it.each([
    "feed first",
    "receipt first",
  ])("keeps one clean Grok bubble when the confirmation contains a delivery header (%s)", async (order) => {
    localStorage.removeItem("mossline:mode");
    const prompt = "How would you shorten the ad hook?";
    const tagged = `[Runtime: Codex · Session: codex:fixture · Job: 12345678] ${prompt}`;
    let publish: (response: Response) => void = () => {};
    let confirm: (response: Response) => void = () => {};
    const transport = vi.fn(async (path: string, init?: RequestInit) => {
      if (path === "/api/session") return Response.json({ service: "agent-hub" });
      if (path === "/api/status")
        return Response.json({
          statuses: { grok: { label: "Connected", ready: true, feed: true } },
        });
      if (path.startsWith("/api/grok/updates")) {
        return new Promise<Response>((resolve) => {
          publish = resolve;
        });
      }
      if (init?.method === "POST") {
        return new Promise<Response>((resolve) => {
          confirm = resolve;
        });
      }
      return Response.json([]);
    });
    vi.stubGlobal("fetch", transport);
    await act(async () => render(createElement(Mossline)));
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Grok Bot" })));
    await act(async () =>
      publish(
        Response.json({
          revision: 1,
          bots: { grok: { messages: [] } },
        }),
      ),
    );
    fireEvent.change(screen.getByRole("textbox", { name: "Message Grok Bot" }), {
      target: { value: prompt },
    });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    expect(screen.getByText(prompt, { selector: ".agent-user-turn p" })).toBeVisible();

    const deliver = () =>
      publish(
        Response.json({
          revision: 2,
          bots: {
            grok: {
              messages: [
                {
                  id: "groks-entry-id",
                  clientNonce: "the-sent-id",
                  text: tagged,
                  displayText: prompt,
                  self: true,
                },
                { id: "reply", text: "Who answers your phone at 9 PM?", self: false },
              ],
            },
          },
        }),
      );
    const acknowledge = () =>
      confirm(Response.json({ queued: false, sentMessageId: "the-sent-id" }));
    if (order === "feed first") {
      await act(async () => deliver());
      await act(async () => acknowledge());
    } else {
      await act(async () => acknowledge());
      await act(async () => deliver());
    }
    const conversation = screen.getByRole("region", { name: "Grok Bot conversation" });
    expect(conversation.querySelectorAll(".agent-user-turn")).toHaveLength(1);
    expect(within(conversation).getByText(prompt)).toBeVisible();
    expect(within(conversation).queryByText(tagged)).toBeNull();
    expect(within(conversation).getByText("Who answers your phone at 9 PM?")).toBeVisible();
    expect(conversation.querySelector(".agent-typing-dots")).toBeNull();
    expect(transport.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(1);
  });

  it("opens each linked Dot by its own route even when both have the same name", async () => {
    localStorage.removeItem("mossline:mode");
    const second = `dot-${"a".repeat(24)}`;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (path: string) => {
        if (path === "/api/status") {
          return Response.json({
            statuses: {
              dot: { label: "Connected", ready: true, dotProfile: { name: "Studio" } },
              [second]: {
                label: "Connected",
                ready: true,
                dotProfile: { name: "Studio", accountLabel: "Account 2" },
              },
            },
          });
        }
        if (path === "/api/messages/dot" || path === `/api/messages/${second}`) {
          const text = path.endsWith(second) ? "Secondary Dot only" : "Primary Dot only";
          return Response.json([{ id: path, text, self: false }]);
        }
        return Response.json({});
      }),
    );
    render(createElement(Mossline));
    const sidebar = screen.getByRole("navigation", { name: "Inbox" });
    const secondButton = await screen.findAllByRole("button", { name: "Studio · Account 2" });
    const inSidebar = secondButton.find((button) => sidebar.contains(button));
    if (!inSidebar) throw new Error("The second Dot is missing from the sidebar");
    fireEvent.click(inSidebar);
    expect(await screen.findByText("Secondary Dot only")).toBeVisible();
    expect(screen.queryByText("Primary Dot only")).toBeNull();
    expect(screen.getByRole("textbox", { name: "Message Studio · Account 2" })).toBeVisible();
  });

  it("uses the linked Dot profile for navigation, search, and the thread", async () => {
    localStorage.removeItem("mossline:mode");
    const avatar = `/api/dot/avatar/${"a".repeat(64)}`;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (path: string) => {
        if (path === "/api/status") {
          return Response.json({
            statuses: {
              dot: { label: "Connected", ready: true, dotProfile: { name: "Studio Dot", avatar } },
            },
            beeper: "",
          });
        }
        if (path === "/api/messages/dot") return Response.json([]);
        return Response.json({ service: "agent-hub" });
      }),
    );
    render(createElement(Mossline));
    const shortcut = await screen.findByRole("button", { name: "Studio Dot" });
    expect(shortcut.querySelector("img")).toHaveAttribute("src", avatar);
    fireEvent.mouseDown(screen.getByRole("searchbox", { name: "Search" }));
    const palette = screen.getByRole("dialog", { name: "Search" });
    fireEvent.change(within(palette).getByRole("textbox", { name: "Search" }), {
      target: { value: "Studio" },
    });
    expect(within(palette).queryByRole("button", { name: /Instinct/ })).toBeNull();
    fireEvent.click(within(palette).getByRole("button", { name: /Studio Dot/ }));
    expect(screen.queryByRole("dialog", { name: "Search" })).toBeNull();
    expect(screen.getByRole("textbox", { name: "Message Studio Dot" })).toBeVisible();
    expect(document.querySelector(".mossline-agent-header img")).toHaveAttribute("src", avatar);
  });

  it("keeps a selected file on its Dot, sends it without a caption, and explains Grok support", async () => {
    localStorage.removeItem("mossline:mode");
    const transport = vi.fn(async (path: string, options?: { body?: FormData }) => {
      if (path === "/api/session") return Response.json({ service: "agent-hub" });
      if (path === "/api/status") {
        return Response.json({
          statuses: {
            dot: { label: "Connected", ready: true, attachmentLimit: 20 * 1024 * 1024 },
            grok: { label: "Connected", ready: true },
          },
          beeper: "",
        });
      }
      if (path === "/api/messages/dot" && options?.body) return Response.json({ queued: false });
      return Response.json([]);
    });
    vi.stubGlobal("fetch", transport);
    await act(async () => render(createElement(Mossline)));
    const inbox = screen.getByRole("navigation", { name: "Inbox" });
    fireEvent.click(within(inbox).getByRole("button", { name: /^Dot/ }));
    const picker = screen.getByLabelText("Choose an attachment") as HTMLInputElement;
    const clickSpy = vi.spyOn(picker, "click");
    fireEvent.click(screen.getByRole("button", { name: "Add attachments" }));
    expect(clickSpy).toHaveBeenCalledTimes(1);
    const file = new File(["Clovy attachment test"], "report.txt", { type: "text/plain" });
    fireEvent.change(picker, { target: { files: [file] } });
    expect(screen.getByRole("button", { name: "Remove report.txt" })).toBeVisible();
    expect(transport.mock.calls.some(([, options]) => options?.body)).toBe(false);

    fireEvent.click(within(inbox).getByRole("button", { name: /^Grok Bot/ }));
    expect(screen.queryByRole("button", { name: "Remove report.txt" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Add attachments" }));
    expect(screen.getByRole("menuitem", { name: "Attach files" })).toBeDisabled();

    fireEvent.click(within(inbox).getByRole("button", { name: /^Dot/ }));
    expect(screen.getByRole("button", { name: "Remove report.txt" })).toBeVisible();
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Send message" })));
    const uploads = transport.mock.calls.filter(([, options]) => options?.body instanceof FormData);
    expect(uploads).toHaveLength(1);
    expect(uploads[0][0]).toBe("/api/messages/dot");
    expect(uploads[0][1]?.body?.get("file")).toBe(file);
    expect(uploads[0][1]?.body?.get("text")).toBe("");
    expect(screen.queryByRole("button", { name: "Remove report.txt" })).toBeNull();
    expect(screen.getByRole("group", { name: "Attachments" })).toHaveTextContent("report.txt");
  });

  it("keeps a local Dot name on the same conversation", async () => {
    render(createElement(Mossline));
    const sidebar = screen.getByRole("navigation", { name: "Inbox" });
    fireEvent.click(within(sidebar).getByRole("button", { name: /^Dot/ }));
    fireEvent.click(screen.getByRole("button", { name: "Edit Dot" }));
    const editor = screen.getByRole("dialog", { name: "Edit Dot" });
    expect(editor).toHaveTextContent("Only in Clovy.");
    fireEvent.change(within(editor).getByRole("textbox", { name: "Name" }), {
      target: { value: "  Studio " },
    });
    fireEvent.click(within(editor).getByRole("button", { name: "Save" }));
    // It leaves with a short exit animation first.
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(screen.getByRole("textbox", { name: "Message Studio" })).toBeVisible();
    expect(within(sidebar).getByRole("button", { name: /^Studio/ })).toHaveAttribute(
      "aria-current",
      "page",
    );
    expect(JSON.parse(localStorage.getItem("mossline:agentAliases") || "{}")).toEqual({
      dot: "Studio",
    });
  });

  it("moves the Dot avatar only while its live typing signal is active", async () => {
    localStorage.removeItem("mossline:mode");
    const updates = new Map<string, (response: Response) => void>();
    vi.stubGlobal(
      "fetch",
      vi.fn(async (path: string) => {
        if (path === "/api/status") {
          return Response.json({
            statuses: {
              dot: { label: "Connected", ready: true, dotLive: true },
            },
            beeper: "",
          });
        }
        if (path === "/api/messages/dot") return Response.json([]);
        if (path.startsWith("/api/dot/updates")) {
          return new Promise<Response>((resolve) => updates.set(path, resolve));
        }
        return Response.json({ service: "agent-hub" });
      }),
    );
    render(createElement(Mossline));
    const shortcuts = await screen.findAllByRole("button", { name: "Dot" });
    await act(async () => fireEvent.click(shortcuts[0]));
    const avatar = document.querySelector(".mossline-agent-header .mossline-dot-avatar");
    expect(avatar).not.toHaveAttribute("data-responding");
    const route = "/api/dot/updates";
    async function report(path: string, cursor: string, typing?: boolean) {
      const resolve = updates.get(path);
      expect(resolve).toBeDefined();
      const signal = typing === undefined ? {} : { dot: typing };
      await act(async () => resolve?.(Response.json({ cursor, changed: [], typing: signal })));
    }
    await report(route, "typing", true);
    expect(avatar).toHaveAttribute("data-responding");
    expect(screen.getByText("Responding…")).toBeVisible();
    await report(`${route}?since=typing`, "unchanged");
    expect(avatar).toHaveAttribute("data-responding");
    await report(`${route}?since=unchanged`, "done", false);
    expect(avatar).not.toHaveAttribute("data-responding");
    expect(screen.queryByText("Responding…")).not.toBeInTheDocument();
  });

  it("opens and releases Dot’s view-only browser session from the chat", async () => {
    localStorage.removeItem("mossline:mode");
    const addTransceiver = vi.fn();
    const setRemoteDescription = vi.fn();
    const close = vi.fn();
    let receiveVideo: ((event: { track: { kind: string } }) => void) | undefined;
    vi.stubGlobal(
      "RTCPeerConnection",
      class {
        addTransceiver = addTransceiver;
        createDataChannel = vi.fn();
        createOffer = async () => ({ type: "offer", sdp: "test offer" });
        setLocalDescription = async () => {};
        setRemoteDescription = setRemoteDescription;
        close = close;
        set ontrack(listener: typeof receiveVideo) {
          receiveVideo = listener;
        }
      },
    );
    vi.stubGlobal(
      "MediaStream",
      class {
        addTrack = vi.fn();
      },
    );
    const transport = vi.fn(async (path: string) => {
      if (path === "/api/status") {
        return Response.json({
          statuses: { dot: { label: "Connected", ready: true, dotComputer: true } },
          beeper: "",
        });
      }
      if (path === "/api/messages/dot") return Response.json([]);
      if (path === "/api/dot/computer") return Response.json({ answer: "test answer" });
      return Response.json({ service: "agent-hub" });
    });
    vi.stubGlobal("fetch", transport);
    render(createElement(Mossline));
    await act(async () => fireEvent.click(screen.getAllByRole("button", { name: "Dot" })[0]));
    await act(async () =>
      fireEvent.click(screen.getByRole("button", { name: "Open Your Dot’s browser" })),
    );
    expect(screen.getByRole("region", { name: "Dot conversation" })).toBeVisible();
    expect(screen.queryByRole("button", { name: "Open Your Dot’s browser" })).toBeNull();
    expect(screen.getByRole("button", { name: "Close computer view" })).toHaveAttribute(
      "aria-expanded",
      "true",
    );
    const viewer = screen.getByRole("region", { name: "Dot’s cloud browser" });
    expect(viewer).toBeVisible();
    expect(addTransceiver.mock.calls).toEqual([
      ["audio", { direction: "inactive" }],
      ["video", { direction: "recvonly" }],
    ]);
    expect(transport).toHaveBeenCalledWith(
      "/api/dot/computer",
      expect.objectContaining({ method: "POST" }),
    );
    expect(setRemoteDescription).toHaveBeenCalledWith({ type: "answer", sdp: "test answer" });
    const video = viewer.querySelector("video");
    if (!video) throw new Error("Expected a video element");
    const play = vi
      .spyOn(video, "play")
      .mockRejectedValueOnce(new DOMException("User gesture required", "NotAllowedError"))
      .mockResolvedValue(undefined);
    await act(async () => receiveVideo?.({ track: { kind: "video" } }));
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Play live video" })));
    expect(play).toHaveBeenCalledTimes(2);
    fireEvent.playing(video);
    expect(video).toHaveAttribute("data-playing", "true");
    fireEvent.click(screen.getByRole("button", { name: "Close computer view" }));
    // It leaves with a short exit animation first.
    await waitFor(() => expect(close).toHaveBeenCalled());
    expect(screen.getByRole("textbox", { name: "Message Dot" })).toBeVisible();
  });

  it("prepares the shared Grok viewer only when requested", async () => {
    localStorage.removeItem("mossline:mode");
    const url = "http://localhost:4391/grok-viewer/opaque/index.html";
    const transport = vi.fn(async (path: string) => {
      if (path === "/api/status") {
        return Response.json({
          statuses: { grok: { label: "Connected", ready: true, feed: true } },
          beeper: "",
        });
      }
      if (path.startsWith("/api/grok/updates")) return new Promise<Response>(() => {});
      if (path === "/api/grok/computer") return Response.json({ url });
      if (path === "/api/messages/grok") return Response.json([]);
      return Response.json({ service: "agent-hub" });
    });
    vi.stubGlobal("fetch", transport);
    render(createElement(Mossline));
    await act(async () => fireEvent.click(screen.getAllByRole("button", { name: "Grok Bot" })[0]));
    expect(transport.mock.calls.some(([path]) => path === "/api/grok/computer")).toBe(false);
    const toggle = screen.getByRole("button", { name: "Open Shared Grok computer" });
    const composer = screen.getByRole("textbox", { name: "Message Grok Bot" });
    fireEvent.change(composer, { target: { value: "Keep my draft\nSecond line" } });
    await act(async () => fireEvent.click(toggle));
    expect(screen.getByRole("button", { name: "Close computer view" })).toBe(toggle);
    expect(screen.queryByRole("button", { name: "Open Shared Grok computer" })).toBeNull();
    expect(screen.getByRole("region", { name: "Grok Bot conversation" })).toBeVisible();
    const frame = screen.getByTitle("Live view of the shared Grok computer");
    expect(frame).toHaveAttribute("src", url);

    const grip = screen.getByRole("separator", { name: "Resize browser panel" });
    const workspace = grip.parentElement;
    if (!workspace) throw new Error("Resize grip is outside the workspace");
    vi.spyOn(workspace, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 1000, 600));
    vi.spyOn(grip, "getBoundingClientRect").mockReturnValue(new DOMRect(568, 0, 12, 600));
    vi.stubGlobal(
      "PointerEvent",
      class extends MouseEvent {
        readonly pointerId: number;
        constructor(name: string, options: PointerEventInit) {
          super(name, options);
          this.pointerId = options.pointerId ?? 0;
        }
      },
    );
    Object.defineProperty(grip, "setPointerCapture", { value: vi.fn() });
    fireEvent.pointerDown(grip, { pointerId: 1, button: 0, clientX: 574 });
    fireEvent.pointerMove(grip, { pointerId: 1, clientX: 494 });
    expect(workspace.style.getPropertyValue("--mossline-browser-width")).toBe("500px");
    expect(localStorage.getItem("mossline:browserPanelWidth")).toBeNull();
    fireEvent.pointerUp(grip, { pointerId: 1 });
    expect(localStorage.getItem("mossline:browserPanelWidth")).toBe('"500px"');
    fireEvent.keyDown(grip, { key: "ArrowLeft" });
    expect(grip).toHaveAttribute("aria-valuenow", "53");
    expect(screen.getByTitle("Live view of the shared Grok computer")).toBe(frame);

    const shell = workspace.closest(".app-shell");
    fireEvent.pointerDown(grip, { pointerId: 2, button: 0, clientX: 574 });
    fireEvent.pointerMove(grip, { pointerId: 2, clientX: 424 });
    expect(shell).toHaveAttribute("data-sidebar-preview", "expanded");
    fireEvent.pointerMove(grip, { pointerId: 2, clientX: 402 });
    expect(shell).toHaveAttribute("data-sidebar-preview", "collapsed");
    fireEvent.pointerMove(grip, { pointerId: 2, clientX: 424 });
    expect(shell).toHaveAttribute("data-sidebar-preview", "opening");
    fireEvent.pointerMove(grip, { pointerId: 2, clientX: 402 });
    fireEvent.pointerUp(grip, { pointerId: 2 });
    expect(shell).toHaveAttribute("data-sidebar", "collapsed");
    expect(screen.getByTitle("Live view of the shared Grok computer")).toBe(frame);
    fireEvent.click(screen.getByRole("button", { name: "Show sidebar" }));
    expect(shell).toHaveAttribute("data-sidebar", "expanded");

    fireEvent.keyDown(window, { key: "Escape" });
    // It leaves with a short exit animation first.
    await waitFor(() => expect(frame).not.toBeInTheDocument());
    expect(screen.getByRole("button", { name: "Open Shared Grok computer" })).toBe(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(toggle).toHaveFocus();
    expect(composer).toHaveValue("Keep my draft\nSecond line");
  });

  it("renames a live Dot and lets you pick a ChatGPT preset character", async () => {
    localStorage.removeItem("mossline:mode");
    localStorage.setItem("mossline:agentAliases", JSON.stringify({ dot: "Old alias" }));
    const transport = vi.fn(async (path: string, options?: RequestInit) => {
      if (path.startsWith("/api/status")) {
        return Response.json({
          statuses: { dot: { label: "Connected", ready: true, dotComputer: true } },
          beeper: "",
        });
      }
      if (path === "/api/messages/dot") return Response.json([]);
      if (path === "/api/dot/profile") {
        const body = options?.body ? JSON.parse(String(options.body)) : {};
        return Response.json({
          name: body.name ?? "dot",
          rendered: true,
          character: body.character ?? "kept",
          characters: [
            { id: "alfred", title: "Alfred" },
            { id: "blossie", title: "Blossie" },
          ],
          kept: true,
          locked: false,
        });
      }
      return Response.json({ service: "agent-hub" });
    });
    vi.stubGlobal("fetch", transport);
    render(createElement(Mossline));
    await act(async () => fireEvent.click(screen.getAllByRole("button", { name: "Old alias" })[0]));
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Edit Old alias" })));
    const editor = screen.getByRole("dialog", { name: "Edit Old alias" });
    const field = within(editor).getByRole("textbox", { name: "Name" });
    expect(field).toHaveValue("dot");
    expect(editor).toHaveTextContent("Changes your Dot in ChatGPT too.");
    const alfred = within(editor).getByRole("radio", { name: "Alfred" });
    const save = within(editor).getByRole("button", { name: "Save" });
    expect(save).toBeDisabled();
    fireEvent.change(field, { target: { value: "Moss" } });
    fireEvent.click(alfred);
    await act(async () => fireEvent.click(save));
    const writes = transport.mock.calls.filter(
      ([path, options]) => path === "/api/dot/profile" && options?.body,
    );
    expect(writes.map(([, options]) => JSON.parse(String(options?.body)))).toEqual([
      { name: "Moss", character: "alfred" },
    ]);
    // It leaves with a short exit animation first.
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(JSON.parse(localStorage.getItem("mossline:agentAliases") || "{}")).toEqual({});
  });

  it("changes a Grok bot's name, shape and color through Nuncio", async () => {
    localStorage.removeItem("mossline:mode");
    const transport = vi.fn(async (path: string, options?: RequestInit) => {
      if (path === "/api/status") {
        return Response.json({
          statuses: { grok: { label: "Connected", ready: true, feed: true } },
          beeper: "",
        });
      }
      if (path.startsWith("/api/grok/updates")) return new Promise<Response>(() => {});
      if (path === "/api/messages/grok") return Response.json([]);
      if (path === "/api/grok/profile") {
        if (options?.body)
          return Response.json({ error: "Unknown Grok avatar shape." }, { status: 400 });
        return Response.json({ name: "Grok Bot", avatarShape: "blob", avatarColor: "black" });
      }
      return Response.json({ service: "agent-hub" });
    });
    vi.stubGlobal("fetch", transport);
    render(createElement(Mossline));
    await act(async () => fireEvent.click(screen.getAllByRole("button", { name: "Grok Bot" })[0]));
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Edit Grok Bot" })));
    const editor = screen.getByRole("dialog", { name: "Edit Grok Bot" });
    expect(within(editor).getByRole("radio", { name: "Shape blob" })).toBeChecked();
    expect(within(editor).getByRole("radio", { name: "Color black" })).toBeChecked();
    fireEvent.click(within(editor).getByRole("radio", { name: "Shape hex" }));
    fireEvent.click(within(editor).getByRole("radio", { name: "Color violet" }));
    expect(editor.querySelector(".mossline-editor-hero [data-shape]")).toHaveAttribute(
      "data-shape",
      "hex",
    );
    await act(async () => fireEvent.click(within(editor).getByRole("button", { name: "Save" })));
    const write = transport.mock.calls.find(
      ([path, options]) => path === "/api/grok/profile" && options?.body,
    );
    expect(JSON.parse(String(write?.[1]?.body))).toEqual({
      avatarShape: "hex",
      avatarColor: "violet",
    });
    expect(within(editor).getByRole("alert")).toHaveTextContent("Unknown Grok avatar shape.");
    expect(screen.getByRole("dialog", { name: "Edit Grok Bot" })).toBe(editor);
  });

  it("reuses setup cards to confirm a subset of the shared iMessage chats", () => {
    render(createElement(Mossline));
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    fireEvent.click(screen.getByRole("button", { name: "Connect iMessage" }));
    fireEvent.click(screen.getByRole("button", { name: "Check Messages access" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "Fo" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "Boardy" }));
    fireEvent.click(screen.getByRole("button", { name: "Confirm selection" }));
    expect(screen.getByRole("heading", { name: "Ready to chat" })).toBeVisible();
    expect(JSON.parse(localStorage.getItem("mossline:sampleLinked") || "[]")).toEqual(["instinct"]);
    fireEvent.click(screen.getByRole("button", { name: "Open chat" }));
    expect(screen.getByRole("textbox", { name: "Message Instinct" })).toBeVisible();
  });

  it("opens Settings as a dialog over the chat you were in", async () => {
    render(createElement(Mossline));
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    const dialog = screen.getByRole("dialog", { name: "Settings" });
    expect(within(dialog).getByRole("region", { name: "Connections" })).toBeVisible();
    expect(screen.getByRole("textbox", { name: "Message Instinct" })).toBeInTheDocument();
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Settings" })).toBeNull());
    expect(screen.getByRole("textbox", { name: "Message Instinct" })).toBeVisible();
  });

  it("keeps only inbox preferences in Settings and saves the theme", () => {
    render(createElement(Mossline));
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    expect(screen.getByRole("region", { name: "Connections" })).toBeVisible();
    expect(screen.queryByText(/billing|model picker|dictation|meetings/i)).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Appearance" }));
    fireEvent.click(screen.getByRole("button", { name: "Dark" }));
    expect(document.documentElement.dataset.theme).toBe("dark");
    const animation = screen.getByRole("switch", { name: "Reply animation" });
    fireEvent.click(animation);
    expect(animation).toHaveAttribute("aria-checked", "false");
  });

  it("leaves a fitted row alone, then grows and shrinks when the draft wraps", () => {
    render(createElement(Mossline));
    const input = screen.getByRole("textbox", { name: "Message Instinct" });
    const box = input.closest(".mossline-compose-box");
    input.style.minHeight = "32px";
    let height = 32;
    Object.defineProperties(input, {
      clientHeight: { get: () => 32 },
      scrollHeight: { get: () => height },
    });
    const changes = new MutationObserver(() => {});
    changes.observe(input, { attributes: true, attributeFilter: ["style"] });
    fireEvent.change(input, { target: { value: "fits" } });
    expect(changes.takeRecords()).toHaveLength(0);
    changes.disconnect();
    height = 64;
    fireEvent.change(input, { target: { value: "first\nsecond" } });
    expect(box).toHaveAttribute("data-multiline");
    expect(input.style.height).toBe("64px");
    if (!box) throw new Error("Missing composer box");
    changes.observe(box, { attributes: true, attributeFilter: ["data-multiline"] });
    fireEvent.change(input, { target: { value: "first\nsecond!" } });
    expect(changes.takeRecords()).toHaveLength(0);
    changes.disconnect();
    height = 32;
    fireEvent.change(input, { target: { value: "first" } });
    expect(box).not.toHaveAttribute("data-multiline");
    expect(input.style.height).toBe("32px");
  });

  it("persists each edit without rendering the shell and clears an immediate send", async () => {
    render(createElement(Mossline));
    const field = screen.getByRole("textbox", { name: "Message Instinct" });
    const listener = vi.spyOn(window, "addEventListener");
    try {
      for (const value of ["a", "ab", "abc"]) {
        fireEvent.change(field, { target: { value } });
        expect(field).toHaveValue(value);
        expect(JSON.parse(localStorage.getItem("mossline:drafts") ?? "{}")["sample:instinct"]).toBe(
          value,
        );
      }
      expect(listener.mock.calls.filter(([type]) => type === "keydown")).toHaveLength(0);
    } finally {
      listener.mockRestore();
    }
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    });
    expect(field).toHaveValue("");
    expect(JSON.parse(localStorage.getItem("mossline:drafts") ?? "{}")["sample:instinct"]).toBe("");
    expect(screen.getByText("abc", { selector: ".agent-user-turn p" })).toBeVisible();
  });

  it.each([
    "",
    "newer draft",
  ])("restores failed sends without overwriting edits (%s)", async (next) => {
    localStorage.removeItem("mossline:mode");
    let finish!: (response: Response) => void;
    const response = new Promise<Response>((resolve) => {
      finish = resolve;
    });
    vi.stubGlobal(
      "fetch",
      vi.fn(async (path: string, request?: RequestInit) => {
        if (path === "/api/status")
          return Response.json({ statuses: { instinct: { label: "Connected", ready: true } } });
        if (path === "/api/messages/instinct")
          return request?.method === "POST" ? response : Response.json([]);
        return Response.json({});
      }),
    );
    render(createElement(Mossline));
    const field = await screen.findByPlaceholderText("Message Instinct…");
    fireEvent.change(field, { target: { value: "original" } });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    expect(field).toHaveValue("");
    if (next) fireEvent.change(field, { target: { value: next } });
    await act(async () => finish(Response.json({ error: "offline" }, { status: 500 })));
    expect(field).toHaveValue(next || "original");
  });

  it("keeps a sample draft with its intended agent and hands off from wait to reply", async () => {
    localStorage.setItem("mossline:showOrb", "false");
    vi.useFakeTimers();
    render(createElement(Mossline));
    fireEvent.change(screen.getByRole("textbox", { name: "Message Instinct" }), {
      target: { value: "Instinct’s draft" },
    });
    const sidebar = screen.getByRole("navigation", { name: "Inbox" });
    fireEvent.click(within(sidebar).getByRole("button", { name: /^Fo/ }));
    expect(screen.getByRole("textbox", { name: "Message Fo" })).toHaveValue("");
    fireEvent.change(screen.getByRole("textbox", { name: "Message Fo" }), {
      target: { value: "Make it shorter." },
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    });
    expect(screen.getByRole("status")).toHaveTextContent("Waiting for reply");
    await act(async () => {
      vi.advanceTimersByTime(14850);
    });
    expect(screen.getByText(/I’d send/)).toBeVisible();
    expect(screen.queryByText("Waiting for reply")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Instinct" }));
    expect(screen.getByRole("textbox", { name: "Message Instinct" })).toHaveValue(
      "Instinct’s draft",
    );
  });

  it.each([
    "Fo",
    "Boardy",
  ])("keeps a background reply from %s unread until its chat opens", async (name) => {
    localStorage.removeItem("mossline:mode");
    vi.useFakeTimers();
    const id = name.toLowerCase();
    const ready = { label: "Connected", ready: true };
    const messages = [{ id: "one", text: "Earlier reply", self: false }];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (path: string) => {
        if (path === "/api/session") return Response.json({ service: "agent-hub" });
        if (path === "/api/status")
          return Response.json({ statuses: { instinct: ready, [id]: ready }, beeper: "" });
        return Response.json(
          path === `/api/messages/${id}`
            ? messages
            : [{ id: "two", text: "Instinct reply", self: false }],
        );
      }),
    );
    const app = render(createElement(Mossline));
    await act(async () => fireEvent.click(screen.getAllByRole("button", { name: "Instinct" })[0]));
    expect(screen.getByText("Instinct reply")).toBeVisible();
    expect(screen.getByRole("button", { name })).not.toHaveAccessibleDescription();
    messages.push({ id: "mine", text: "A message I sent from my phone", self: true });
    await act(async () => vi.advanceTimersByTime(5000));
    expect(screen.getByRole("button", { name })).not.toHaveAccessibleDescription();
    messages.push({ id: "three", text: "New iMessage reply", self: false });
    await act(async () => vi.advanceTimersByTime(5000));
    expect(screen.getByRole("button", { name })).toHaveAccessibleDescription("1 new reply");
    // The sidebar counts every reply that came in since you last looked.
    messages.push({ id: "three-b", text: "And another", self: false });
    await act(async () => vi.advanceTimersByTime(5000));
    expect(screen.getByRole("button", { name })).toHaveAccessibleDescription("2 new replies");
    app.unmount();
    await act(async () => render(createElement(Mossline)));
    expect(screen.getByRole("button", { name })).toHaveAccessibleDescription("2 new replies");
    await act(async () => fireEvent.click(screen.getByRole("button", { name })));
    expect(screen.getByRole("button", { name })).not.toHaveAccessibleDescription();
    expect(screen.getByText("New iMessage reply")).toBeVisible();
    messages.push({ id: "four", text: "A reply in the open chat", self: false });
    await act(async () => vi.advanceTimersByTime(5000));
    expect(screen.getByRole("button", { name })).not.toHaveAccessibleDescription();
  });

  it("marks the exact Dot account and Grok bot unread from their background feeds", async () => {
    localStorage.removeItem("mossline:mode");
    const otherDot = `dot-${"a".repeat(24)}`;
    const worker = `grok-${"b".repeat(8)}-bbbb-bbbb-bbbb-bbbbbbbbbbbb`;
    const dot: { id: string; self: boolean; text: string }[] = [];
    const grok = [{ id: "existing", self: false, text: "Earlier Grok reply" }];
    const ready = { label: "Connected", ready: true };
    let pushDot = (_: Response) => {};
    let pushGrok = (_: Response) => {};
    let dotStarted = false;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (path: string) => {
        if (path === "/api/session") return Response.json({ service: "agent-hub" });
        if (path === "/api/status") {
          return Response.json({
            statuses: {
              instinct: ready,
              dot: { ...ready, dotLive: true },
              [otherDot]: { ...ready, dotLive: true, dotProfile: { accountLabel: "Account 2" } },
              grok: ready,
              [worker]: { ...ready, feed: true },
            },
            beeper: "",
            grokBots: [
              { id: "grok", name: "Grok Bot" },
              { id: worker, name: "Research Bot" },
            ],
          });
        }
        if (path.startsWith("/api/dot/updates")) {
          if (!dotStarted) {
            dotStarted = true;
            return Response.json({ cursor: "initial", changed: [], typing: {} });
          }
          return new Promise<Response>((resolve) => {
            pushDot = resolve;
          });
        }
        if (path.startsWith("/api/grok/updates")) {
          if (path.endsWith("=-1")) {
            return Response.json({
              revision: 1,
              bots: { [worker]: { messages: grok } },
            });
          }
          return new Promise<Response>((resolve) => {
            pushGrok = resolve;
          });
        }
        return Response.json(path === `/api/messages/${otherDot}` ? dot : []);
      }),
    );
    await act(async () => render(createElement(Mossline)));
    const dotButton = screen.getByRole("button", { name: "Dot · Account 2" });
    const grokButton = screen.getByRole("button", { name: "Research Bot" });
    expect(dotButton).not.toHaveAccessibleDescription();
    expect(grokButton).not.toHaveAccessibleDescription();

    dot.push({ id: "dot-reply", self: false, text: "Reply from the second Dot" });
    grok.push({ id: "grok-reply", self: false, text: "Reply from Research Bot" });
    await act(async () => {
      pushDot(Response.json({ cursor: "next", changed: [otherDot], typing: {} }));
      pushGrok(Response.json({ revision: 2, bots: { [worker]: { messages: grok } } }));
    });
    expect(dotButton).toHaveAccessibleDescription("1 new reply");
    expect(grokButton).toHaveAccessibleDescription("1 new reply");
    expect(screen.getByRole("button", { name: "Dot" })).not.toHaveAccessibleDescription();
    expect(screen.getByRole("button", { name: "Grok Bot" })).not.toHaveAccessibleDescription();
    await act(async () => fireEvent.click(dotButton));
    expect(dotButton).not.toHaveAccessibleDescription();
    expect(grokButton).toHaveAccessibleDescription("1 new reply");
  });

  it("starts every newly connected history without waiting for Grok or opening the chat", async () => {
    localStorage.removeItem("mossline:mode");
    vi.useFakeTimers();
    const ready = { label: "Connected", ready: true };
    let dotConnected = false;
    let finishGrok: (response: Response) => void = () => {};
    const grok = new Promise<Response>((resolve) => {
      finishGrok = resolve;
    });
    const transport = vi.fn(async (path: string) => {
      if (path === "/api/session") return Response.json({ service: "agent-hub" });
      if (path === "/api/status") {
        return Response.json({
          statuses: { instinct: ready, grok: ready, ...(dotConnected ? { dot: ready } : {}) },
          beeper: "",
        });
      }
      if (path === "/api/messages/grok") return grok;
      return Response.json([{ id: path, text: "History loaded independently", self: false }]);
    });
    vi.stubGlobal("fetch", transport);
    await act(async () => render(createElement(Mossline)));
    expect(transport).toHaveBeenCalledWith("/api/messages/grok", expect.any(Object));
    dotConnected = true;
    await act(async () => vi.advanceTimersByTimeAsync(5000));
    expect(transport).toHaveBeenCalledWith("/api/messages/dot", expect.any(Object));
    expect(transport.mock.calls.filter(([path]) => path === "/api/messages/grok")).toHaveLength(1);
    await act(async () => fireEvent.click(screen.getAllByRole("button", { name: "Grok Bot" })[0]));
    expect(screen.getByRole("heading", { name: "Syncing history…" })).toBeVisible();
    await act(async () => {
      finishGrok(Response.json([{ id: "g", text: "Grok history", self: false }]));
    });
    expect(screen.queryByText("Up to date")).not.toBeInTheDocument();
    expect(screen.getByText("Grok history")).toBeVisible();
  });

  it.each([
    "Linux x86_64",
    "MacIntel",
    "Win32",
  ] as const)("identifies the Linux renderer on %s", (platform) => {
    const restore = pretendPlatform(platform);
    try {
      expect(isLinuxPlatform()).toBe(platform === "Linux x86_64");
    } finally {
      restore();
    }
  });

  it("keeps Grok avatars, activity, drafts, and messages separate by bot", async () => {
    localStorage.setItem("mossline:sidebarFolds", JSON.stringify({ grok: true }));
    localStorage.removeItem("mossline:mode");
    const research = "grok-3f0ac3f5-5ff8-4b46-8f81-0f79545d3ef9";
    const ready = { label: "Connected", ready: true, feed: true };
    let pushUpdate: (value: Response) => void = () => {};
    let finishFallback: (value: Response) => void = () => {};
    const transport = vi.fn(async (path: string, init?: RequestInit) => {
      if (path === "/api/session") return Response.json({ service: "agent-hub" });
      if (path === "/api/status")
        return Response.json({
          statuses: { grok: ready, [research]: ready },
          beeper: "",
          grokBots: [
            { id: "grok", name: "Grok Bot" },
            { id: research, name: "Research Bot" },
          ],
        });
      if (path.startsWith("/api/grok/updates")) {
        return new Promise<Response>((resolve) => {
          pushUpdate = resolve;
        });
      }
      if (init?.method === "POST") return Response.json({ queued: false });
      return new Promise<Response>((resolve) => {
        finishFallback = resolve;
      });
    });
    vi.stubGlobal("fetch", transport);
    await act(async () => render(createElement(Mossline)));
    const profile = { shape: "blob", color: "black" };
    await act(async () =>
      pushUpdate(
        Response.json({
          revision: 1,
          bots: {
            grok: { profile, activity: "working", messages: [] },
            [research]: {
              profile: { shape: "hex", color: "blue" },
              activity: "idle",
              messages: [],
            },
          },
        }),
      ),
    );
    const inbox = screen.getByRole("navigation", { name: "Inbox" });
    const faces = inbox.querySelector(".mossline-family-faces");
    expect(faces?.querySelector('[data-shape="blob"]')).toHaveAttribute("data-animate");
    expect(faces?.querySelector('[data-shape="hex"]')).not.toHaveAttribute("data-animate");
    fireEvent.click(within(inbox).getByRole("button", { name: /^Grok 2/ }));
    expect(inbox.querySelector('[data-shape="blob"]')).toHaveStyle({ color: "rgb(0, 0, 0)" });
    fireEvent.click(screen.getAllByRole("button", { name: "Grok Bot" })[0]);
    expect(screen.getByText("Working")).toBeVisible();
    const firstAvatar = document.querySelector('.mossline-agent-header [data-shape="blob"]');
    expect(firstAvatar).toBeInTheDocument();
    fireEvent.change(screen.getByRole("textbox", { name: "Message Grok Bot" }), {
      target: { value: "Main draft" },
    });
    fireEvent.click(screen.getAllByRole("button", { name: "Research Bot" })[0]);
    expect(screen.getByRole("textbox", { name: "Message Research Bot" })).toHaveValue("");
    expect(firstAvatar).not.toBeInTheDocument();
    expect(document.querySelector('.mossline-agent-header [data-shape="hex"]')).toBeInTheDocument();
    expect(screen.queryByText("Idle")).toBeNull();
    await act(async () =>
      pushUpdate(
        Response.json({
          revision: 2,
          bots: {
            [research]: {
              activity: "waiting",
              messages: [{ id: "reply", text: "Research reply", self: false }],
            },
          },
        }),
      ),
    );
    await act(async () => finishFallback(Response.json([])));
    expect(screen.getByText("Waiting for input")).toBeVisible();
    expect(screen.getByText("Research reply")).toBeVisible();
    expect(transport).toHaveBeenCalledWith("/api/grok/updates?after=2", expect.any(Object));
    fireEvent.change(screen.getByRole("textbox", { name: "Message Research Bot" }), {
      target: { value: "Research draft" },
    });
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Send message" })));
    expect(transport).toHaveBeenCalledWith(
      `/api/messages/${research}`,
      expect.objectContaining({ method: "POST", body: '{"text":"Research draft"}' }),
    );
    fireEvent.click(screen.getAllByRole("button", { name: "Grok Bot" })[0]);
    expect(screen.getByRole("textbox", { name: "Message Grok Bot" })).toHaveValue("Main draft");
    expect(screen.queryByText("Research reply")).not.toBeInTheDocument();
  });

  it("groups a family only once it has two agents, after the solo agents", () => {
    expect(sidebarLayout(["instinct", "fo", "dot", "grok"])).toEqual([
      { kind: "agent", id: "instinct" },
      { kind: "agent", id: "fo" },
      { kind: "agent", id: "dot" },
      { kind: "agent", id: "grok" },
    ]);
    expect(
      sidebarLayout(["instinct", "dot", "dot-2", "boardy", "grok-a", "grok-b", "grok-c"]),
    ).toEqual([
      { kind: "agent", id: "instinct" },
      { kind: "agent", id: "boardy" },
      { kind: "family", family: "dot", ids: ["dot", "dot-2"] },
      { kind: "family", family: "grok", ids: ["grok-a", "grok-b", "grok-c"] },
    ]);
  });

  it("keeps Fo's account chats as a group, first among groups, even before a chat", () => {
    expect(sidebarLayout(["instinct", "boardy", "dot", "dot-2"], ["fo"])).toEqual([
      { kind: "agent", id: "instinct" },
      { kind: "agent", id: "boardy" },
      { kind: "family", family: "fo", ids: [] },
      { kind: "family", family: "dot", ids: ["dot", "dot-2"] },
    ]);
    expect(sidebarLayout(["instinct", "fo-a1", "grok"], ["fo"])).toEqual([
      { kind: "agent", id: "instinct" },
      { kind: "agent", id: "grok" },
      { kind: "family", family: "fo", ids: ["fo-a1"] },
    ]);
  });

  it("names a Fo chat after the chat and switches Fo over only once signed in", () => {
    const chats = [{ id: "fo-a1" as const, name: "Trip to Lisbon", pinned: true }];
    expect(agentInfo("fo-a1", chats)).toMatchObject({ name: "Trip to Lisbon", channel: "Fo" });
    expect(agentInfo("fo-zz", chats).name).toBe("Fo chat");
    expect(usingFoAccount({ route: "account", signedIn: true, account: "", chats })).toBe(true);
    expect(usingFoAccount({ route: "account", signedIn: false, account: "", chats: [] })).toBe(
      false,
    );
    expect(usingFoAccount({ route: "imessage", signedIn: true, account: "", chats })).toBe(false);
    expect(foReplying({ "fo-a1": { label: "Connected", ready: true, responding: true } })).toBe(
      true,
    );
    expect(foReplying({ "fo-a1": { label: "Connected", ready: true } })).toBe(false);
  });

  it("counts the replies that came in after the last one you saw", () => {
    const thread = [
      { id: "a", self: false, text: "Seen", timestamp: "2026-12-04T10:00:00Z" },
      { id: "me", self: true, text: "Mine", timestamp: "2026-12-04T10:01:00Z" },
      { id: "b", self: false, text: "New", timestamp: "2026-12-04T10:02:00Z" },
      { id: "c", self: false, text: "Newer", timestamp: "2026-12-04T10:03:00Z" },
    ];
    expect(unreadCount(thread, { id: "a" })).toBe(2);
    expect(unreadCount(thread, { id: "c" })).toBe(0);
    expect(unreadCount(thread)).toBe(0);
    // The last one you saw has scrolled out of the window: count what is newer.
    expect(unreadCount(thread, { id: "gone", timestamp: "2026-12-04T10:02:30Z" })).toBe(1);
  });

  it("counts the agent's reactions, not yours, as answers that end the wait", () => {
    const sent = { id: "sent", text: "Check this", self: true };
    expect(responses([sent])).toEqual([]);
    expect(
      responses([
        { ...sent, reactions: [{ emoji: "👀", self: false }] },
        { id: "theirs", text: "On it", self: false, reactions: [{ emoji: "👍", self: true }] },
      ]),
    ).toEqual(["sent 👀", "theirs"]);
  });

  it("indexes thread search text once and reuses it across queries", () => {
    let reads = 0;
    const entry = {
      id: "a",
      self: false,
      displayText: "Shown text",
      get text() {
        reads += 1;
        return "Raw Meeting Notes";
      },
    };
    const indexed = indexThread([entry]);
    const afterIndex = reads;
    // Searching the index per keystroke must not re-read (and re-lowercase)
    // the source messages: that re-read is what made Ctrl+K typing lag.
    for (const needle of ["meeting", "raw", "notes", "absent", "shown"]) {
      threadMatchesNeedle(indexed, needle);
      indexed[0].messageLower.indexOf(needle);
    }
    expect(reads).toBe(afterIndex);
    // The agent filter searches raw text; the Messages results search displayText.
    expect(threadMatchesNeedle(indexed, "meeting")).toBe(true);
    expect(threadMatchesNeedle(indexed, "shown")).toBe(false);
    expect(indexed[0].messageText).toBe("Shown text");
    expect(indexed[0].messageLower).toContain("shown");
    // Approvals index for Messages but never for the agent filter.
    const approval = indexThread([{ id: "p", approval: "Review the Draft" }]);
    expect(approval[0].messageLower).toContain("draft");
    expect(threadMatchesNeedle(approval, "draft")).toBe(false);
  });

  it("matches cached message text and changes orb motion at stable boundaries", () => {
    expect(matchesAgent("fo", "meeting", sampleThreads.fo)).toBe(true);
    expect(matchesAgent("instinct", "meeting", sampleThreads.instinct)).toBe(false);
    expect(waitMotion("message", 699)).toBeUndefined();
    expect(waitMotion("message", 700)).toBe(waitMotion("message", 11999));
    expect(waitMotion("message", 12000)).not.toBe(waitMotion("message", 700));
    expect(waitMotion("message", 35000)).toBe("breathing");
  });

  it("loads older Dot pages above live messages and retains them after syncing", async () => {
    localStorage.removeItem("mossline:mode");
    vi.useFakeTimers();
    const live = { id: "live", text: "Live Dot message", self: false };
    vi.stubGlobal(
      "fetch",
      vi.fn(async (path: string) => {
        if (path === "/api/session") return Response.json({ service: "agent-hub" });
        if (path === "/api/status")
          return Response.json({
            statuses: { dot: { label: "Connected", ready: true, older: true } },
            beeper: "",
          });
        if (path === "/api/dot/older")
          return Response.json({
            before: "older/page",
            messages: [{ id: "old", text: "Older Dot message", self: true }],
          });
        if (path === "/api/dot/older?before=older%2Fpage")
          return Response.json({
            before: "",
            messages: [{ id: "oldest", text: "Oldest Dot message", self: false }],
          });
        return Response.json([live]);
      }),
    );
    // The chat is short, so the loader at its top is already in view.
    vi.stubGlobal(
      "IntersectionObserver",
      class {
        constructor(private callback: IntersectionObserverCallback) {}
        observe(target: Element) {
          queueMicrotask(() =>
            this.callback([{ target, isIntersecting: true }] as never, this as never),
          );
        }
        disconnect() {}
        unobserve() {}
        takeRecords() {
          return [];
        }
      },
    );
    await act(async () => render(createElement(Mossline)));
    await act(async () => fireEvent.click(screen.getAllByRole("button", { name: "Dot" })[0]));
    await act(async () => vi.advanceTimersByTimeAsync(5000));
    await act(async () => vi.advanceTimersByTimeAsync(5000));
    expect(
      Array.from(
        document.querySelectorAll(
          ".agent-timeline .agent-user-turn-body p, .agent-timeline .agent-assistant-turn-body p",
        ),
        (message) => message.textContent,
      ),
    ).toEqual(["Oldest Dot message", "Older Dot message", "Live Dot message"]);
    // Both older pages arrived without a click, and the loader is gone once there are no more.
    expect(document.querySelector(".mossline-scroll-loader")).toBeNull();
  });

  it("prepares a selected Dot chat even if the desktop starts covered", async () => {
    localStorage.removeItem("mossline:mode");
    const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(true);
    try {
      vi.stubGlobal(
        "fetch",
        vi.fn(async (path: string) => {
          if (path === "/api/session") return Response.json({ service: "agent-hub" });
          if (path.startsWith("/api/status"))
            return Response.json({
              statuses: { dot: { label: "Connected", ready: true, older: true } },
              beeper: "",
            });
          return Response.json([]);
        }),
      );
      await act(async () => render(createElement(Mossline)));
      await act(async () => fireEvent.click(screen.getAllByRole("button", { name: "Dot" })[0]));
      expect(document.querySelector(".mossline-scroll-loader")).not.toBeNull();
      expect(screen.queryByText("Up to date")).not.toBeInTheDocument();
    } finally {
      hidden.mockRestore();
    }
  });

  it("preloads the saved Dot archive once and syncs live messages independently", async () => {
    localStorage.removeItem("mossline:mode");
    vi.useFakeTimers();
    const saved = { id: "saved", text: "Saved Dot message", self: false };
    const live = [{ id: "live", text: "Live Dot message", self: false }];
    const transport = vi.fn(async (path: string) => {
      if (path === "/api/session") return Response.json({ service: "agent-hub" });
      if (path === "/api/status")
        return Response.json({
          statuses: { dot: { label: "Connected", ready: true, older: true, archiveKey: "linked" } },
          beeper: "",
        });
      if (path === "/api/dot/archive") return Response.json({ messages: [saved], before: "" });
      return Response.json(live);
    });
    vi.stubGlobal("fetch", transport);
    await act(async () => render(createElement(Mossline)));
    expect(transport).toHaveBeenCalledWith("/api/dot/archive", expect.any(Object));
    fireEvent.click(screen.getAllByRole("button", { name: "Dot" })[0]);
    expect(screen.getByText("Saved Dot message")).toBeVisible();
    live.push({ id: "new", text: "New Dot message", self: false });
    await act(async () => vi.advanceTimersByTimeAsync(5000));
    expect(screen.getByText("New Dot message")).toBeVisible();
    expect(transport.mock.calls.filter(([path]) => path === "/api/dot/archive")).toHaveLength(1);
    expect(transport.mock.calls.some(([path]) => path.startsWith("/api/dot/older"))).toBe(false);
  });
});

describe("Dot accounts", () => {
  it("are listed by their kept number, not by route", () => {
    expect(
      dotIds({
        "dot-ffffffffffffffffffffffff": { label: "", ready: true, dotNumber: 2 },
        "dot-000000000000000000000000": { label: "", ready: true, dotNumber: 3 },
      }),
    ).toEqual(["dot", "dot-ffffffffffffffffffffffff", "dot-000000000000000000000000"]);
  });
  it("leave out the primary slot once its account is removed", () => {
    const other = { label: "Connected", ready: true, dotNumber: 2 };
    const removed = { label: "Sign in", ready: false };
    expect(dotIds({ dot: removed, "dot-ffffffffffffffffffffffff": other })).toEqual([
      "dot-ffffffffffffffffffffffff",
    ]);
    expect(
      dotIds({ dot: { ...removed, canRemove: true }, "dot-ffffffffffffffffffffffff": other }),
    ).toEqual(["dot", "dot-ffffffffffffffffffffffff"]);
    expect(dotIds({ dot: removed })).toEqual(["dot"]);
  });
  it("count as linking only while a Dot is waiting for its conversation", () => {
    const waiting = { label: "Waiting for Dot", ready: false };
    const connected = { label: "Connected", ready: true };
    expect(linkingDot({ dot: connected, "dot-ffffffffffffffffffffffff": waiting })).toBe(true);
    expect(linkingDot({ dot: waiting })).toBe(true);
    expect(linkingDot({ dot: connected, "dot-ffffffffffffffffffffffff": connected })).toBe(false);
    expect(linkingDot({ dot: { label: "Sign in", ready: false } })).toBe(false);
    expect(linkingDot({ grok: { label: "Waiting for Dot", ready: false } })).toBe(false);
  });
});

describe("iMessage replies", () => {
  it("quotes only replies that don't answer the message right above them", () => {
    const you = (id: string, extra = {}) => ({ id, text: id, self: true, ...extra });
    const them = (id: string, extra = {}) => ({ id, text: id, self: false, ...extra });
    const quote = (id: string, self: boolean) => ({ replyTo: { id, self, text: id } });
    expect(
      quotedReplies([
        you("ask"),
        them("first", quote("ask", true)),
        them("second", quote("ask", true)),
        you("later"),
        them("far", quote("ask", true)),
        them("same", quote("ask", true)),
        them("own", quote("first", false)),
      ]),
    ).toEqual(new Set(["far", "own"]));
  });
});

describe("iMessage text", () => {
  it("turns bare addresses into short links and leaves markdown links alone", () => {
    expect(linkify("Contact page: https://ekadentalcare.com/contact/.")).toBe(
      "Contact page: [ekadentalcare.com/contact](https://ekadentalcare.com/contact/).",
    );
    expect(linkify("See [the deck](https://example.com/deck) and `https://x.dev`")).toBe(
      "See [the deck](https://example.com/deck) and `https://x.dev`",
    );
  });
});

describe("older messages", () => {
  const before = { first: "root", last: "c", count: 3 };
  it("holds your place when older messages go in above, wherever they land", () => {
    expect(olderInserted(before, ["x", "y", "root", "b", "c"])).toBe(true);
    // A Slack thread keeps its first message first, so older replies land under it.
    expect(olderInserted(before, ["root", "x", "y", "b", "c"])).toBe(true);
  });
  it("leaves new replies at the bottom and unchanged chats alone", () => {
    expect(olderInserted(before, ["root", "b", "c", "d"])).toBe(false);
    expect(olderInserted(before, ["root", "b", "c"])).toBe(false);
    expect(olderInserted(undefined, ["root"])).toBe(false);
  });
});

describe("Slack text", () => {
  it("marks a pause of over an hour inside a long thread", () => {
    expect(slackTimeBreak("2026-12-13T09:00:00Z", "2026-12-13T10:01:00Z")).toBe(true);
    expect(slackTimeBreak("2026-12-13T09:00:00Z", "2026-12-13T09:59:00Z")).toBe(false);
    expect(slackTimeBreak("", "2026-12-13T09:59:00Z")).toBe(false);
  });

  it("names the day a thread moved the way Slack's history does", () => {
    const now = new Date(2026, 11, 13, 15, 0);
    const at = (d: Date) => String(d.getTime() / 1000);
    expect(slackDayLabel(at(new Date(2026, 11, 13, 9, 5)), now)).toBe("Today");
    expect(slackDayLabel(at(new Date(2026, 11, 12, 22, 0)), now)).toBe("Yesterday");
    expect(slackDayLabel(at(new Date(2026, 11, 11, 8, 0)), now)).toBe("Friday, December 11th");
    expect(slackDayLabel(at(new Date(2026, 11, 2, 8, 0)), now)).toBe("Wednesday, December 2nd");
    expect(slackDayLabel(at(new Date(2026, 10, 23, 8, 0)), now)).toBe("Monday, November 23rd");
    expect(slackDayLabel(at(new Date(2025, 10, 2, 8, 0)), now)).toBe("Sunday, November 2nd, 2025");
    expect(slackDayLabel("not a time", now)).toBe("Earlier");
  });

  it("restores the lists and paragraphs Slack flattened into spaces", () => {
    expect(
      slackMarkdown(
        "Morning batch, two warm intros sitting on you:  1. Marco (<http://Neuram.ai|Neuram.ai>, Milan): pick a slot.  2. New one overnight: Hari at Lookout AI.  Want me to draft it?",
      ),
    ).toBe(
      "Morning batch, two warm intros sitting on you:\n\n1. Marco ([Neuram.ai](http://Neuram.ai), Milan): pick a slot.\n2. New one overnight: Hari at Lookout AI.\n\nWant me to draft it?",
    );
  });

  it("turns Slack links, mentions and entities into readable text", () => {
    expect(
      slackMarkdown(
        "Drafts: <https://files.instinct.com/0n9fgrw9meit-todays-20-outreach-drafts>  Sweep still running. Founder &amp; CEO, ping <@U123|maya> in <#C9|growth>",
      ),
    ).toBe(
      "Drafts: [files.instinct.com/0n9fgrw9meit-todays-20-outre…](https://files.instinct.com/0n9fgrw9meit-todays-20-outreach-drafts)\n\nSweep still running. Founder & CEO, ping @maya in #growth",
    );
    expect(slackPlain("Warm intro: <http://Neuram.ai|Neuram.ai>  &amp; more")).toBe(
      "Warm intro: Neuram.ai & more",
    );
  });

  it("maps Slack emphasis and bullets onto markdown", () => {
    expect(slackMarkdown("*Done* and _soon_, not ~this~\n• one\n• two")).toBe(
      "**Done** and *soon*, not ~~this~~\n\n- one\n- two",
    );
    expect(slackMarkdown("keep snake_case_names and 2*3*4 as they are")).toBe(
      "keep snake_case_names and 2*3*4 as they are",
    );
  });
});

describe("Fo account chats in tabs", () => {
  function liveFo() {
    localStorage.removeItem("mossline:mode");
    const chat = (id: string, name: string, pinned = false) => ({
      id: `fo-${id}`,
      name,
      pinned,
      kind: "chat",
      at: "2026-12-06T09:00:00Z",
    });
    const chats = [
      chat("p", "Pinned plan", true),
      chat("a", "Groceries"),
      chat("b", "Flights"),
      chat("c", "Dentist"),
      chat("d", "Old taxes"),
    ];
    const ready = { label: "Connected", ready: true };
    const fetch = vi.fn(async (path: string, request?: RequestInit) => {
      if (path.startsWith("/api/status")) {
        return Response.json({
          statuses: Object.fromEntries(chats.map((row) => [row.id, ready])),
          fo: { route: "account", signedIn: true, account: "Sam", chats },
        });
      }
      if (path === "/api/fo/history") return Response.json({ chats });
      if (path.endsWith("/pin")) return Response.json(JSON.parse(String(request?.body)));
      return Response.json([]);
    });
    vi.stubGlobal("fetch", fetch);
    return fetch;
  }

  it("shows Fo as one sidebar row that opens its chats in tabs", async () => {
    roomForTabs();
    liveFo();
    render(createElement(Mossline));
    const inbox = screen.getByRole("navigation", { name: "Inbox" });
    const fo = await within(inbox).findByRole("button", { name: /^Fo\b/ });
    for (const name of ["Pinned plan", "Groceries", "Flights"]) {
      expect(within(inbox).queryByRole("button", { name: new RegExp(name) })).toBeNull();
    }
    fireEvent.click(fo);
    expect(await screen.findByRole("heading", { name: "Chat history" })).toBeVisible();
    expect(screen.getByRole("button", { name: "New chat" })).toBeVisible();
    const strip = within(screen.getByRole("tablist", { name: "Open tabs" }));
    expect(strip.getByRole("tab", { name: /Chats/ })).toBeVisible();
    fireEvent.click(await screen.findByRole("button", { name: /^Flights/ }));
    expect(strip.getAllByRole("tab")).toHaveLength(1);
    expect(strip.getByRole("tab", { name: /Flights/ })).toHaveAttribute("aria-selected", "true");
    expect(screen.queryByRole("heading", { name: "Chat history" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "New tab" }));
    expect(await screen.findByRole("heading", { name: "Chat history" })).toBeVisible();
    fireEvent.click(strip.getByRole("tab", { name: /Flights/ }));
    expect(screen.queryByRole("heading", { name: "Chat history" })).toBeNull();
  });

  it("opens an older Fo chat from Chat history without hijacking it away", async () => {
    const olderChat = {
      id: "fo-old" as const,
      name: "Archived taxes",
      kind: "chat" as const,
      pinned: false,
      at: "2026-04-01T12:00:00Z",
    };
    const topChats = [
      {
        id: "fo-a" as const,
        name: "Groceries",
        kind: "chat" as const,
        pinned: false,
        at: "2026-04-12T12:00:00Z",
      },
      {
        id: "fo-b" as const,
        name: "Flights",
        kind: "chat" as const,
        pinned: false,
        at: "2026-04-11T12:00:00Z",
      },
      {
        id: "fo-c" as const,
        name: "Dentist",
        kind: "chat" as const,
        pinned: false,
        at: "2026-04-10T12:00:00Z",
      },
    ];
    localStorage.removeItem("mossline:mode");
    const ready = { label: "Connected", ready: true };
    vi.stubGlobal(
      "fetch",
      vi.fn(async (path: string) => {
        if (path.startsWith("/api/status")) {
          return Response.json({
            statuses: Object.fromEntries(topChats.map((row) => [row.id, ready])),
            fo: { route: "account", signedIn: true, account: "Sam", chats: topChats },
          });
        }
        if (path === "/api/fo/history") return Response.json({ chats: [...topChats, olderChat] });
        if (path === "/api/messages/fo-old") {
          return Response.json([
            {
              id: "m1",
              self: false,
              text: "Found your archived tax return",
              timestamp: "2026-04-01T12:01:00Z",
            },
          ]);
        }
        return Response.json([]);
      }),
    );
    render(createElement(Mossline));
    const inbox = screen.getByRole("navigation", { name: "Inbox" });
    fireEvent.click(await within(inbox).findByRole("button", { name: /^Fo\b/ }));
    fireEvent.click(await screen.findByRole("button", { name: /^Archived taxes/ }));
    expect(await screen.findByText("Found your archived tax return")).toBeVisible();
    expect(screen.getByRole("button", { name: "Edit Archived taxes" })).toBeVisible();
  });
});

describe("Clovy stability and UX upgrades", () => {
  it("keeps Instinct · Slack accessible when Instinct is inside a custom sidebar group", () => {
    localStorage.setItem(
      "mossline:agentGroups",
      JSON.stringify([{ id: "g-work", name: "Work", members: ["instinct"] }]),
    );
    localStorage.setItem("mossline:sidebarFolds", JSON.stringify({ "group:g-work": false }));
    render(createElement(Mossline));
    const slackBtn = screen.getByRole("button", { name: "Instinct · Slack" });
    expect(slackBtn).toBeVisible();
    fireEvent.click(slackBtn);
    expect(screen.getByRole("navigation", { name: "Slack threads" })).toBeVisible();
  });

  it("preserves inline and fenced code in slackMarkdown and linkify, and splits labels on first pipe", () => {
    const md = slackMarkdown(
      "Check `*not-bold*` and ```\n_keep_literal_\n``` and <https://example.com|Docs | v2>",
    );
    expect(md).toContain("`*not-bold*`");
    expect(md).toContain("_keep_literal_");
    expect(md).toContain("[Docs | v2](https://example.com)");

    const linked = linkify("Visit https://example.com and `https://code.example.com`");
    expect(linked).toContain("[example.com](https://example.com)");
    expect(linked).toContain("`https://code.example.com`");
  });

  it("recovers from a component render crash inside ErrorBoundary", () => {
    const spy = vi.spyOn(console, "error").mockImplementation(() => {});
    let shouldThrow = true;
    function Flaky() {
      if (shouldThrow) throw new Error("Simulated panel crash");
      return createElement("p", null, "Recovered cleanly");
    }
    try {
      render(
        createElement(
          ErrorBoundary,
          { compact: true, fallbackTitle: "Panel error" },
          createElement(Flaky),
        ),
      );
      expect(screen.getByRole("alert")).toHaveTextContent("Simulated panel crash");
      shouldThrow = false;
      fireEvent.click(screen.getByRole("button", { name: /Try again/i }));
      expect(screen.getByText("Recovered cleanly")).toBeVisible();
    } finally {
      spy.mockRestore();
    }
  });

  it("opens Cmd+K command palette with Actions and Cmd+F in-thread find bar", () => {
    render(createElement(Mossline));
    fireEvent.keyDown(window, { key: "k", metaKey: true });
    const palette = screen.getByRole("dialog", { name: "Search" });
    expect(palette).toBeVisible();
    expect(within(palette).getByText("Actions")).toBeVisible();
    expect(within(palette).getByRole("button", { name: /Keyboard shortcuts/ })).toBeVisible();
    expect(within(palette).getByRole("button", { name: /Add Dot account/ })).toBeVisible();
    expect(within(palette).getByRole("button", { name: /Add Grok account/ })).toBeVisible();
    expect(within(palette).getByRole("button", { name: /Add Fo account/ })).toBeVisible();
    fireEvent.keyDown(window, { key: "Escape" });

    fireEvent.keyDown(window, { key: "f", metaKey: true });
    const findInput = screen.getByRole("searchbox", { name: "Find in thread" });
    expect(findInput).toBeVisible();
    fireEvent.keyDown(findInput, { key: "Escape" });
    expect(screen.queryByRole("searchbox", { name: "Find in thread" })).toBeNull();
  });

  it("echoes each palette character without re-rendering the shell behind it", () => {
    render(createElement(Mossline));
    fireEvent.keyDown(window, { key: "k", metaKey: true });
    const palette = screen.getByRole("dialog", { name: "Search" });
    const input = within(palette).getByRole("textbox", { name: "Search" }) as HTMLInputElement;
    // The shell's global shortcut effect has no dependency array, so it tears
    // down and re-adds its window keydown listener on every Mossline render.
    // Typing in the palette must not re-render Mossline (its query lives in
    // the prompt now), so no keydown listener churn may appear per character.
    const addEventListener = vi.spyOn(window, "addEventListener");
    try {
      let typed = "";
      for (const char of "launch") {
        typed += char;
        fireEvent.change(input, { target: { value: typed } });
        expect(input.value).toBe(typed);
      }
      const keydownRegistrations = addEventListener.mock.calls.filter(
        ([type]) => type === "keydown",
      );
      expect(keydownRegistrations).toHaveLength(0);
    } finally {
      addEventListener.mockRestore();
    }
    // Results still follow the final query, messages included.
    expect(within(palette).getByRole("button", { name: /launch prep/i })).toBeVisible();
  });

  it("renders GrokAvatar with visible silver-white ink in dark mode instead of pitch black", async () => {
    const prevTheme = document.documentElement.dataset.theme;
    try {
      document.documentElement.dataset.theme = "dark";
      const { container } = render(
        createElement(GrokAvatar, {
          shape: "blob",
          color: "black",
        }),
      );
      const wrap = container.querySelector('[data-shape="blob"]') as HTMLElement;
      expect(wrap).toBeTruthy();
      expect(wrap).toHaveStyle({ color: "rgb(228, 228, 231)" });

      // Switching back to light mode restores black ink reactively.
      await act(async () => {
        document.documentElement.dataset.theme = "light";
        await Promise.resolve();
      });
      await waitFor(() => {
        expect(wrap).toHaveStyle({ color: "rgb(0, 0, 0)" });
      });

      // Near-black hex colors like #171717 also lift to silver-white in dark mode.
      await act(async () => {
        document.documentElement.dataset.theme = "dark";
      });
      const darkCharcoal = render(
        createElement(GrokAvatar, {
          shape: "blob",
          color: "#171717",
        }),
      );
      expect(darkCharcoal.container.querySelector('[data-shape="blob"]')).toHaveStyle({
        color: "rgb(228, 228, 231)",
      });
    } finally {
      if (prevTheme === undefined) delete document.documentElement.dataset.theme;
      else document.documentElement.dataset.theme = prevTheme;
    }
  });

  it("encodes 24 kHz mono PCM16 and RIFF WAV headers cleanly for speech-to-text", () => {
    const samples = new Float32Array(480);
    for (let i = 0; i < samples.length; i++) samples[i] = Math.sin(i * 0.1) * 0.5;
    const pcm = downsampleToPcm16([samples], 48000);
    expect(pcm.length).toBe(240);
    const wav = encodeWavFromPcm16(pcm, 24000);
    expect(wav.byteLength).toBe(44 + pcm.byteLength);
    expect(String.fromCharCode(...wav.subarray(0, 4))).toBe("RIFF");
    expect(String.fromCharCode(...wav.subarray(8, 12))).toBe("WAVE");
  });

  it("auto-opens macOS Microphone Settings and offers a 1-click settings button when dictation mic is denied", async () => {
    const denied = new DOMException("Permission denied", "NotAllowedError");
    const fetchMock = vi.fn(async (path: string) => {
      if (path === "/api/session") return Response.json({ service: "agent-hub" });
      if (path === "/api/system/microphone-access") return Response.json({ ok: true });
      return Response.json({});
    });
    vi.stubGlobal("fetch", fetchMock);
    const origMedia = navigator.mediaDevices;
    Object.defineProperty(navigator, "mediaDevices", {
      configurable: true,
      value: { getUserMedia: vi.fn().mockRejectedValue(denied) },
    });
    try {
      render(createElement(Mossline));
      const micBtn = screen.getByRole("button", { name: "Dictate message" });
      expect(micBtn).toBeVisible();
      await act(async () => {
        fireEvent.click(micBtn);
      });
      await waitFor(() => {
        expect(screen.getByRole("button", { name: "Open Microphone Settings" })).toBeVisible();
      });
      expect(fetchMock).toHaveBeenCalledWith(
        "/api/system/microphone-access",
        expect.objectContaining({ method: "POST" }),
      );
    } finally {
      Object.defineProperty(navigator, "mediaDevices", {
        configurable: true,
        value: origMedia,
      });
    }
  });

  it("opens the Grok/Dot right-hand AgentInspector with Details, Routines toggle, Voice chat, and Library tabs", async () => {
    localStorage.removeItem("mossline:mode");
    const ready = { label: "Connected", ready: true, feed: true };
    const fetchMock = vi.fn(async (path: string) => {
      if (path === "/api/session") return Response.json({ service: "agent-hub" });
      if (path === "/api/status") {
        return Response.json({
          statuses: { grok: ready },
          beeper: "",
          grokBots: [{ id: "grok", name: "Grok Bot" }],
        });
      }
      if (path.startsWith("/api/grok/updates")) {
        return new Promise<Response>(() => {});
      }
      if (path.startsWith("/api/grok/inspector")) {
        return Response.json({
          routines: [
            {
              automationId: "auto-1",
              id: "r1",
              name: "Daily sales report email",
              prompt: "Send daily report",
              trigger: "cron",
              schedule: "Weekdays around 7:00 AM",
              enabled: true,
              nextRunAt: null,
            },
          ],
          files: [
            {
              section: "team",
              name: "2026-12-10.md",
              path: "/workspace/shared/2026-12-10.md",
              sizeBytes: 2048,
              mimeType: "text/markdown",
              updatedAt: null,
            },
          ],
          computers: [{ id: "c1", status: "running" }],
        });
      }
      if (path === "/api/grok/routines/toggle") return Response.json({ ok: true, enabled: false });
      return Response.json([]);
    });
    vi.stubGlobal("fetch", fetchMock);
    await act(async () => render(createElement(Mossline)));
    fireEvent.click(screen.getAllByRole("button", { name: /^Grok Bot/ })[0]);
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Show Grok Bot details" }));
    });
    expect(await screen.findByText("Daily sales report email")).toBeVisible();
    expect(screen.getByText("Weekdays around 7:00 AM")).toBeVisible();
    expect(screen.getByText("Bot’s computer")).toBeVisible();
    expect(screen.getByText("Voice chat")).toBeVisible();

    // Toggle routine OFF and verify POST /api/grok/routines/toggle is called!
    const toggle = screen.getByRole("switch", { name: "Toggle Daily sales report email" });
    expect(toggle).toHaveAttribute("aria-checked", "true");
    await act(async () => {
      fireEvent.click(toggle);
    });
    expect(fetchMock).toHaveBeenCalledWith(
      "/api/grok/routines/toggle",
      expect.objectContaining({ method: "POST" }),
    );

    // Switch to Library tab and verify shared file appears!
    fireEvent.click(screen.getByRole("tab", { name: /Library/ }));
    expect(screen.getByText("2026-12-10.md")).toBeVisible();
  });
});

describe("Report a bug", () => {
  it("opens from the sidebar and from Settings", async () => {
    render(createElement(Mossline));
    const sidebar = screen
      .getByRole("navigation", { name: "Inbox" })
      .closest("aside") as HTMLElement;
    fireEvent.click(within(sidebar).getByRole("button", { name: "Report a bug" }));
    expect(await screen.findByRole("dialog", { name: "Report a bug" })).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    fireEvent.click(screen.getByRole("button", { name: "Appearance" }));
    const help = screen.getByRole("heading", { name: "Help" }).nextElementSibling as HTMLElement;
    fireEvent.click(within(help).getByRole("button", { name: "Report a bug" }));
    expect(await screen.findByRole("dialog", { name: "Report a bug" })).toBeVisible();
  });
});
