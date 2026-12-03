({ path, item, text, deadline }) => {
  if (window.top !== window || location.origin !== "https://app.slack.com") return;
  const submission = `clovy-slack-submit:${deadline}`;
  const normalize = (value) => value.replace(/\r\n/g, "\n").trim();

  function composer() {
    if (Date.now() >= deadline || location.pathname !== path) return;
    const container = document.getElementById(item);
    const thread = container?.closest('[role="dialog"]');
    const editor = container?.querySelector('[data-qa="texty_input"][contenteditable="true"]');
    const send = container?.querySelector('button[data-qa="texty_send_button"]');
    const broadcast = thread?.querySelector('[data-qa="threads_footer_broadcast_checkbox"]');
    if (!thread || !editor || !send || !editor.getClientRects().length ||
        broadcast?.checked || broadcast?.getAttribute("aria-checked") === "true") return;
    return { editor, send };
  }

  function prepare() {
    if (Date.now() >= deadline || sessionStorage.getItem(submission)) return;
    const target = composer();
    if (!target) {
      window.setTimeout(prepare, 180);
      return;
    }
    // Leave any existing Slack draft intact.
    if (normalize(target.editor.innerText)) return;
    target.editor.focus();
    if (!document.execCommand("insertText", false, text)) return;
    window.requestAnimationFrame(() => {
      const current = composer();
      if (!current || current.editor !== target.editor ||
          normalize(current.editor.innerText) !== normalize(text) ||
          current.send.disabled || current.send.getAttribute("aria-disabled") === "true") return;
      // A reload or subsequent navigation must never resubmit this draft.
      sessionStorage.setItem(submission, "submitted");
      current.send.click();
    });
  }

  if (document.readyState === "loading") {
    window.addEventListener("DOMContentLoaded", prepare, { once: true });
  } else {
    prepare();
  }
}
