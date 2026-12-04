(() => {
  if (window.location.origin !== "https://chatgpt.com") return;
  const deadline = Date.now() + 15 * 60 * 1000;
  // A failed link is kept for this window, so moving to another ChatGPT page
  // (to pick a Dot, say) does not quietly try again until you ask.
  const FAILED = "clovy-dot-link-failed";
  let card;

  async function currentSession() {
    try {
      const response = await fetch("/api/auth/session", {
        credentials: "same-origin",
        signal: AbortSignal.timeout(12000),
      });
      if (response.ok) return await response.json();
    } catch {
      // Leave network recovery and sign-in visible to the user.
    }
    return undefined;
  }

  async function link(session) {
    show("Linking this account to Clovy…");
    try {
      await window.__TAURI_INTERNALS__.invoke("finish_dot_login", {
        accessToken: session.accessToken,
        sessionToken: session.sessionToken,
      });
      sessionStorage.removeItem(FAILED);
    } catch (error) {
      const reason =
        typeof error === "string" && error.trim()
          ? error.trim()
          : "Clovy could not link this account.";
      sessionStorage.setItem(FAILED, reason);
      show(reason, true);
    }
  }

  async function checkSignIn() {
    if (Date.now() > deadline) return;
    const failed = sessionStorage.getItem(FAILED);
    if (failed) {
      show(failed, true);
      return;
    }
    const session = await currentSession();
    if (!session?.accessToken || !session?.sessionToken) {
      window.setTimeout(checkSignIn, 2000);
      return;
    }
    await link(session);
  }

  async function retry() {
    sessionStorage.removeItem(FAILED);
    const session = await currentSession();
    if (session?.accessToken && session?.sessionToken) await link(session);
    else {
      card?.host.remove();
      card = undefined;
      checkSignIn();
    }
  }

  const STYLE = `
    .card { box-sizing: border-box; width: min(440px, calc(100vw - 32px)); padding: 14px 16px;
      border-radius: 14px; background: #fff; color: #1f1f1f; box-shadow: 0 8px 30px rgb(0 0 0 / 0.25);
      font: 14px/1.4 -apple-system, system-ui, sans-serif; }
    .title { font-weight: 600; margin: 0 0 4px; }
    .message { margin: 0; opacity: 0.8; }
    .actions { display: flex; gap: 8px; justify-content: flex-end; margin-top: 12px; }
    [hidden] { display: none !important; }
    button { font: inherit; padding: 6px 14px; border-radius: 999px; cursor: pointer;
      border: 1px solid currentColor; background: transparent; color: inherit; }
    .primary { background: #1f1f1f; color: #fff; border-color: #1f1f1f; }
    @media (prefers-color-scheme: dark) {
      .card { background: #2b2b2b; color: #f2f2f2; }
      .primary { background: #f2f2f2; color: #1f1f1f; border-color: #f2f2f2; }
    }`;

  function element(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text) node.textContent = text;
    return node;
  }

  // A small card at the foot of ChatGPT's page. It is built node by node in a
  // closed shadow root: ChatGPT's own styles cannot reach it, and nothing in it
  // is parsed as HTML.
  function build() {
    const host = element("div");
    host.style.cssText =
      "position:fixed;left:0;right:0;bottom:24px;z-index:2147483647;display:flex;justify-content:center;pointer-events:none";
    const root = host.attachShadow({ mode: "closed" });
    try {
      const sheet = new CSSStyleSheet();
      sheet.replaceSync(STYLE);
      root.adoptedStyleSheets = [sheet];
    } catch {
      root.append(element("style", "", STYLE));
    }
    const box = element("div", "card");
    box.setAttribute("role", "status");
    box.style.pointerEvents = "auto";
    const title = element("p", "title");
    const message = element("p", "message");
    const actions = element("div", "actions");
    const dots = element("button", "", "Open Dots");
    const again = element("button", "primary", "Try again");
    dots.type = again.type = "button";
    dots.addEventListener("click", () => window.location.assign("https://chatgpt.com/dots"));
    again.addEventListener("click", retry);
    actions.append(dots, again);
    box.append(title, message, actions);
    root.append(box);
    document.body.append(host);
    return { host, title, message, actions, dots };
  }

  function show(text, failed = false) {
    if (!document.body) return;
    card ??= build();
    card.title.textContent = failed ? "This account isn’t linked yet" : "Clovy";
    card.message.textContent = text;
    card.actions.hidden = !failed;
    card.dots.hidden =
      !/chatgpt\.com\/dots/.test(text) || window.location.pathname.startsWith("/dots");
  }

  window.addEventListener("DOMContentLoaded", checkSignIn, { once: true });
})();
