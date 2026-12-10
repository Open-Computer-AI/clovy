import { IconCallCancel } from "central-icons/IconCallCancel";
import { IconMicrophone } from "central-icons/IconMicrophone";
import { IconMicrophoneOff } from "central-icons/IconMicrophoneOff";
import { IconVolumeFull } from "central-icons/IconVolumeFull";
import { IconVolumeOff } from "central-icons/IconVolumeOff";
import { type ReactNode, useEffect, useRef, useState } from "react";
import { HoverTip } from "../components/ui/HoverTip";
import {
  setVoiceMicMuted,
  setVoiceSpeakerMuted,
  useGrokVoice,
  type VoiceStatus,
  voiceLevels,
} from "./grokVoice";

const BAR = 3;
const GAP = 3;
const SAMPLE_MS = 60;

function clock(seconds: number) {
  const h = Math.floor(seconds / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  const s = String(seconds % 60).padStart(2, "0");
  return h ? `${h}:${String(m).padStart(2, "0")}:${s}` : `${m}:${s}`;
}

/** RMS is small and uneven for speech; lift it into a 0–1 bar height. */
function shape(rms: number) {
  return Math.min(1, Math.max(0, (Math.sqrt(rms) - 0.08) * 2.3));
}

type Sample = { value: number; theirs: boolean };

/**
 * The last few seconds of the call as a scrolling strip: Grok's voice in the
 * brand color, yours in ink, silence as a dotted line. You can read whose
 * turn it is at a glance.
 */
function Waveform({ live }: { live: boolean }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const swatches = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    const element = canvas.current;
    const palette = swatches.current;
    const context = element?.getContext("2d");
    if (!element || !palette || !context) return;
    let history: Sample[] = [];
    let colors = { mine: "", theirs: "", rest: "" };
    let width = 0;
    let height = 0;
    let frame = 0;
    let sampledAt = 0;
    let colorsAt = 0;
    const readColors = () => {
      const [mine, theirs, rest] = [...palette.children].map(
        (swatch) => getComputedStyle(swatch).color,
      );
      colors = { mine, theirs, rest };
    };
    const resize = () => {
      const ratio = window.devicePixelRatio || 1;
      width = element.clientWidth;
      height = element.clientHeight;
      element.width = Math.round(width * ratio);
      element.height = Math.round(height * ratio);
      context.setTransform(ratio, 0, 0, ratio, 0, 0);
    };
    const draw = (now: number) => {
      const slots = Math.max(1, Math.floor((width + GAP) / (BAR + GAP)));
      if (now - colorsAt > 500) {
        readColors();
        colorsAt = now;
      }
      if (now - sampledAt >= SAMPLE_MS) {
        sampledAt = now;
        const { mine, theirs } = live ? voiceLevels() : { mine: 0, theirs: 0 };
        const louder = Math.max(mine, theirs);
        history.push({ value: shape(louder), theirs: theirs >= mine });
        if (history.length > slots) history = history.slice(-slots);
      }
      context.clearRect(0, 0, width, height);
      const middle = height / 2;
      const offset = width - history.length * (BAR + GAP) + GAP;
      history.forEach((sample, index) => {
        const x = offset + index * (BAR + GAP) + BAR / 2;
        if (sample.value < 0.06) {
          context.fillStyle = colors.rest;
          context.beginPath();
          context.arc(x, middle, 1.15, 0, Math.PI * 2);
          context.fill();
          return;
        }
        const span = Math.max(BAR + 1, sample.value * (height - 2));
        context.strokeStyle = sample.theirs ? colors.theirs : colors.mine;
        context.lineWidth = BAR;
        context.lineCap = "round";
        context.beginPath();
        context.moveTo(x, middle - span / 2 + BAR / 2);
        context.lineTo(x, middle + span / 2 - BAR / 2);
        context.stroke();
      });
      frame = requestAnimationFrame(draw);
    };
    resize();
    readColors();
    // Start with a dotted line of silence so the strip is never empty.
    history = Array.from({ length: Math.max(1, Math.floor((width + GAP) / (BAR + GAP))) }, () => ({
      value: 0,
      theirs: false,
    }));
    const observer = typeof ResizeObserver === "undefined" ? undefined : new ResizeObserver(resize);
    observer?.observe(element);
    frame = requestAnimationFrame(draw);
    return () => {
      cancelAnimationFrame(frame);
      observer?.disconnect();
    };
  }, [live]);
  return (
    <div className="mossline-call-wave">
      <canvas ref={canvas} />
      <span ref={swatches} className="mossline-call-swatches" aria-hidden="true">
        <span data-tone="mine" />
        <span data-tone="theirs" />
        <span data-tone="rest" />
      </span>
    </div>
  );
}

function statusLabel(status: VoiceStatus, micMuted: boolean, name: string) {
  if (status === "connecting") return `Calling ${name}…`;
  if (status === "speaking") return `${name} is speaking`;
  return micMuted ? "You're muted" : "Listening";
}

export function CallPanel({
  name,
  avatar,
  onEnd,
}: {
  name: string;
  avatar: ReactNode;
  onEnd: () => void;
}) {
  const voice = useGrokVoice();
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!voice.startedAt) return;
    setNow(Date.now());
    const tick = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(tick);
  }, [voice.startedAt]);
  const connected = voice.status === "listening" || voice.status === "speaking";
  const elapsed = voice.startedAt ? Math.max(0, Math.floor((now - voice.startedAt) / 1000)) : 0;
  return (
    <section
      className="mossline-call"
      aria-label={`Call with ${name}`}
      data-status={voice.status}
      data-muted={voice.micMuted || undefined}
    >
      <div className="mossline-call-head">
        <span className="mossline-call-avatar">{avatar}</span>
        <div className="mossline-call-who">
          <strong>{name}</strong>
          <span role="status">{statusLabel(voice.status, voice.micMuted, name)}</span>
        </div>
        {connected && (
          <time className="mossline-call-time" dateTime={`PT${elapsed}S`}>
            {clock(elapsed)}
          </time>
        )}
      </div>
      <Waveform live={connected} />
      {voice.error && connected && (
        <p className="mossline-call-warning" role="alert">
          {voice.error}
        </p>
      )}
      <div className="mossline-call-controls">
        <HoverTip tip={voice.micMuted ? "Unmute" : "Mute"} compact>
          <button
            type="button"
            className="mossline-call-control"
            aria-label={voice.micMuted ? "Unmute microphone" : "Mute microphone"}
            aria-pressed={voice.micMuted}
            disabled={!connected}
            onClick={() => setVoiceMicMuted(!voice.micMuted)}
          >
            {voice.micMuted ? <IconMicrophoneOff size={18} /> : <IconMicrophone size={18} />}
          </button>
        </HoverTip>
        <HoverTip tip={voice.speakerMuted ? `Hear ${name}` : `Silence ${name}`} compact>
          <button
            type="button"
            className="mossline-call-control"
            aria-label={voice.speakerMuted ? `Turn ${name}'s voice on` : `Turn ${name}'s voice off`}
            aria-pressed={voice.speakerMuted}
            disabled={!connected}
            onClick={() => setVoiceSpeakerMuted(!voice.speakerMuted)}
          >
            {voice.speakerMuted ? <IconVolumeOff size={18} /> : <IconVolumeFull size={18} />}
          </button>
        </HoverTip>
        <button
          type="button"
          className="mossline-call-end"
          onClick={onEnd}
          aria-label={voice.status === "connecting" ? "Cancel call" : `End call with ${name}`}
        >
          <IconCallCancel size={18} />
          <span>{voice.status === "connecting" ? "Cancel" : "End"}</span>
        </button>
      </div>
    </section>
  );
}
