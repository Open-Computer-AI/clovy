import { useEffect, useState } from "react";
import { Spinner } from "../components/ui/Spinner";
import { inboxRequest } from "./useInbox";

export function GrokComputer() {
  const [attempt, setAttempt] = useState(0);
  return <GrokComputerSession key={attempt} retry={() => setAttempt((value) => value + 1)} />;
}

function GrokComputerSession({ retry }: { retry: () => void }) {
  const [url, setUrl] = useState("");
  const [error, setError] = useState("");

  useEffect(() => {
    const controller = new AbortController();
    void inboxRequest<{ url: string }>("/api/grok/computer", {}, controller.signal)
      .then((viewer) => {
        if (controller.signal.aborted) return;
        setUrl(viewer.url);
      })
      .catch((cause) => {
        if (!controller.signal.aborted)
          setError(cause instanceof Error ? cause.message : "Could not open Grok’s computer.");
      });
    return () => controller.abort();
  }, []);

  return (
    <section className="mossline-computer" aria-label="Shared Grok computer">
      {url ? (
        <>
          <iframe
            className="mossline-computer-frame"
            src={url}
            title="Live view of the shared Grok computer"
            referrerPolicy="no-referrer"
            tabIndex={-1}
          />
          <button
            type="button"
            className="mossline-computer-refresh"
            onClick={retry}
            aria-label="Refresh Grok computer"
            title="Refresh computer view"
          >
            Refresh
          </button>
        </>
      ) : (
        <div className="mossline-computer-status">
          <p role="status">
            {!error && <Spinner aria-hidden />}
            {error || "Connecting to Grok’s computer…"}
          </p>
          {error && (
            <button type="button" className="primary-action" onClick={retry}>
              Try again
            </button>
          )}
        </div>
      )}
    </section>
  );
}
