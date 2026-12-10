import { useEffect, useRef, useState } from "react";
import { Spinner } from "../components/ui/Spinner";
import type { DotAgentId } from "./model";
import { inboxRequest } from "./useInbox";

export function DotComputer({ route }: { route: DotAgentId }) {
  const [attempt, setAttempt] = useState(0);
  return (
    <DotComputerSession
      key={attempt}
      route={route}
      retry={() => setAttempt((value) => value + 1)}
    />
  );
}

function DotComputerSession({ retry, route }: { retry: () => void; route: DotAgentId }) {
  const video = useRef<HTMLVideoElement>(null);
  const play = useRef<(() => void) | null>(null);
  const [playing, setPlaying] = useState(false);
  const [needsPlay, setNeedsPlay] = useState(false);
  const [error, setError] = useState("");
  const [progress, setProgress] = useState("Connecting to Dot’s browser…");

  useEffect(() => {
    const target = video.current;
    if (!target || typeof RTCPeerConnection !== "function") {
      setError("This view can’t play a live browser stream.");
      return;
    }
    const controller = new AbortController();
    const peer = new RTCPeerConnection();
    const timeout = setTimeout(() => fail("Timed out opening Dot’s browser."), 55_000);
    let disconnectTimer: ReturnType<typeof setTimeout> | undefined;
    const live = new MediaStream();
    setError("");
    setPlaying(false);

    function fail(message: string) {
      if (controller.signal.aborted) return;
      controller.abort();
      clearTimeout(timeout);
      clearTimeout(disconnectTimer);
      peer.close();
      setPlaying(false);
      setError(message);
    }

    function markPlaying() {
      clearTimeout(timeout);
      setNeedsPlay(false);
      setPlaying(true);
    }
    play.current = () => {
      target.muted = true;
      void target.play().catch((cause) => {
        if (controller.signal.aborted) return;
        if (cause instanceof DOMException && cause.name === "NotAllowedError") {
          clearTimeout(timeout);
          setNeedsPlay(true);
        } else {
          fail("Could not play Dot’s browser stream.");
        }
      });
    };
    target.addEventListener("playing", markPlaying);
    peer.ontrack = ({ track }) => {
      if (track.kind !== "video" || controller.signal.aborted) return;
      live.addTrack(track);
      target.srcObject = live;
      track.onended = () => fail("Dot’s browser stream ended.");
      play.current?.();
    };
    peer.onconnectionstatechange = () => {
      clearTimeout(disconnectTimer);
      if (peer.connectionState === "connected") setProgress("Waiting for Dot’s video…");
      if (peer.connectionState === "disconnected") {
        disconnectTimer = setTimeout(() => {
          if (peer.connectionState === "disconnected") {
            fail("The connection to Dot’s browser dropped.");
          }
        }, 6_000);
      }
      if (peer.connectionState === "failed" || peer.connectionState === "closed") {
        fail("The connection to Dot’s browser dropped.");
      }
    };

    async function connect() {
      try {
        peer.addTransceiver("audio", { direction: "inactive" });
        peer.addTransceiver("video", { direction: "recvonly" });
        peer.createDataChannel("events");
        const offer = await peer.createOffer();
        await peer.setLocalDescription(offer);
        const { answer } = await inboxRequest<{ answer: string }>(
          `/api/${route}/computer`,
          { offer: offer.sdp },
          controller.signal,
        );
        if (controller.signal.aborted) return;
        setProgress("Establishing the video connection…");
        await peer.setRemoteDescription({ type: "answer", sdp: answer });
      } catch (cause) {
        fail(cause instanceof Error ? cause.message : "Could not open Dot’s browser.");
      }
    }
    void connect();

    return () => {
      controller.abort();
      clearTimeout(timeout);
      clearTimeout(disconnectTimer);
      peer.ontrack = null;
      peer.onconnectionstatechange = null;
      if (typeof live.getTracks === "function") {
        for (const track of live.getTracks()) track.stop();
      }
      target.removeEventListener("playing", markPlaying);
      target.srcObject = null;
      play.current = null;
      peer.close();
    };
  }, [route]);

  return (
    <section aria-label="Dot’s cloud browser" className="mossline-computer">
      <video
        autoPlay
        playsInline
        muted
        ref={video}
        aria-label="Live view of Dot’s cloud browser"
        data-playing={playing || undefined}
      />
      {playing && (
        <button
          type="button"
          className="mossline-computer-refresh"
          onClick={retry}
          aria-label="Reconnect Dot’s browser"
          title="Reconnect browser"
        >
          Reconnect
        </button>
      )}
      {!playing && (
        <div className="mossline-computer-status">
          <p role="status">
            {!error && !needsPlay && <Spinner aria-hidden />}
            {error || (needsPlay ? "Dot’s live video is ready." : progress)}
          </p>
          {!error && needsPlay && (
            <button className="primary-action" type="button" onClick={() => play.current?.()}>
              Play live video
            </button>
          )}
          {error && (
            <button className="primary-action" type="button" onClick={retry}>
              Try again
            </button>
          )}
        </div>
      )}
    </section>
  );
}
