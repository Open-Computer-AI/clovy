const AGENTS = {
  MacIntel: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15",
  "Linux x86_64": "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15",
  Win32: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
} as const;

/**
 * Makes `navigator` report `platform`, for code that words things per OS: jsdom
 * otherwise reports the OS the tests run on. Returns the undo.
 */
export function pretendPlatform(platform: keyof typeof AGENTS): () => void {
  Object.defineProperty(navigator, "platform", { configurable: true, get: () => platform });
  Object.defineProperty(navigator, "userAgent", {
    configurable: true,
    get: () => AGENTS[platform],
  });
  // The real values live on Navigator.prototype; dropping the own ones restores them.
  return () => {
    Reflect.deleteProperty(navigator, "platform");
    Reflect.deleteProperty(navigator, "userAgent");
  };
}
