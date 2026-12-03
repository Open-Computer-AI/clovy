(() => {
  if (window.location.origin !== "https://chatgpt.com") return;
  const deadline = Date.now() + 15 * 60 * 1000;

  async function checkSignIn() {
    if (Date.now() > deadline) return;
    let session;
    try {
      const response = await fetch("/api/auth/session", {
        credentials: "same-origin",
        signal: AbortSignal.timeout(12000),
      });
      if (response.ok) session = await response.json();
    } catch {
      // Leave network recovery and sign-in visible to the user.
    }
    if (!session?.accessToken || !session?.sessionToken) {
      window.setTimeout(checkSignIn, 2000);
      return;
    }
    try {
      await window.__TAURI_INTERNALS__.invoke("finish_dot_login", {
        accessToken: session.accessToken,
        sessionToken: session.sessionToken,
      });
    } catch {
      window.alert("Clovy could not finish linking Dot. Close this window and check Connections.");
    }
  }

  window.addEventListener("DOMContentLoaded", checkSignIn, { once: true });
})();
