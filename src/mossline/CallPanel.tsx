import { IconCallCancel } from "central-icons/IconCallCancel";
import { IconMicrophone } from "central-icons/IconMicrophone";
import { IconMicrophoneOff } from "central-icons/IconMicrophoneOff";
import { IconSettingsGear4 } from "central-icons/IconSettingsGear4";
import { IconVolumeFull } from "central-icons/IconVolumeFull";
import { IconVolumeOff } from "central-icons/IconVolumeOff";
import { type ReactNode, useEffect, useRef, useState } from "react";
import { HoverTip } from "../components/ui/HoverTip";
import { loadVoicePrefs, saveVoicePrefs, type VoicePrefs } from "./AgentInspector";
import {
  setVoiceMicMuted,
  setVoiceSpeakerMuted,
  useGrokVoice,
  type VoiceStatus,
  voiceLevels,
} from "./grokVoice";
import { type AgentId, isGrok } from "./model";
import { inboxRequest } from "./useInbox";

const BAR = 3;
const GAP = 3;
const SAMPLE_MS = 60;
const SPEED_STEPS = ["0.8x", "0.9x", "1x", "1.15x", "1.25x", "1.5x", "2x"] as const;

function clock(seconds: number) {
  const h = Math.floor(seconds / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  const s = String(seconds % 60).padStart(2, "0");
  return h ? `${h}:${String(m).padStart(2, "0")}:${s}` : `${String(m).padStart(2, "0")}:${s}`;
}

/** RMS is small and uneven for speech; lift it into a 0–1 bar height. */
function shape(rms: number) {
  return Math.min(1, Math.max(0, (Math.sqrt(rms) - 0.08) * 2.3));
}

type Sample = { value: number; theirs: boolean };

/**
 * Live scrolling voice waveform: crisp white/brand vertical bars on speech,
 * clean dotted baseline during silence (matching Grok's floating call pill).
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
          context.arc(x, middle, 1.25, 0, Math.PI * 2);
          context.fill();
          return;
        }
        const span = Math.max(BAR + 2, sample.value * (height - 2));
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
  return micMuted ? "Muted" : "Listening";
}

export function CallPanel({
  agentId,
  name,
  avatar,
  onEnd,
}: {
  agentId?: AgentId;
  name: string;
  avatar: ReactNode;
  onEnd: () => void;
}) {
  const voice = useGrokVoice();
  const effectiveId = agentId || (voice.agentId as AgentId) || "grok";
  const grok = isGrok(effectiveId);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [prefs, setPrefs] = useState<VoicePrefs>(() => loadVoicePrefs(effectiveId));
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    setPrefs(loadVoicePrefs(effectiveId));
  }, [effectiveId]);

  useEffect(() => {
    if (!voice.startedAt) return;
    setNow(Date.now());
    const tick = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(tick);
  }, [voice.startedAt]);

  const updatePref = (patch: Partial<VoicePrefs>) => {
    const next = { ...prefs, ...patch };
    setPrefs(next);
    saveVoicePrefs(effectiveId, next);
    if (grok && patch.voice) {
      void inboxRequest("/api/grok/voice/set", { agent: effectiveId, voice: patch.voice }).catch(
        () => {},
      );
    }
  };

  const connected = voice.status === "listening" || voice.status === "speaking";
  const elapsed = voice.startedAt ? Math.max(0, Math.floor((now - voice.startedAt) / 1000)) : 0;
  const speedIdx = Math.max(
    0,
    SPEED_STEPS.indexOf(prefs.speed as (typeof SPEED_STEPS)[number]) === -1
      ? 2
      : SPEED_STEPS.indexOf(prefs.speed as (typeof SPEED_STEPS)[number]),
  );

  return (
    <section
      className="mossline-call mossline-call-grok"
      aria-label={`Call with ${name}`}
      data-status={voice.status}
      data-muted={voice.micMuted || undefined}
      data-expanded={settingsOpen || undefined}
    >
      <div className="mossline-call-bar">
        <HoverTip tip={voice.speakerMuted ? `Hear ${name}` : `Silence ${name}`} compact>
          <button
            type="button"
            className="mossline-call-circle mossline-call-circle-primary"
            aria-label={voice.speakerMuted ? `Turn ${name}'s voice on` : `Turn ${name}'s voice off`}
            aria-pressed={voice.speakerMuted}
            disabled={!connected}
            onClick={() => setVoiceSpeakerMuted(!voice.speakerMuted)}
          >
            {voice.speakerMuted ? <IconVolumeOff size={16} /> : <IconVolumeFull size={16} />}
          </button>
        </HoverTip>

        <div className="mossline-call-wave-wrap">
          <Waveform live={connected} />
          <div className="mossline-call-meta">
            <span className="mossline-call-mini-avatar" aria-hidden="true">
              {avatar}
            </span>
            <span role="status">{statusLabel(voice.status, voice.micMuted, name)}</span>
            {connected && (
              <time className="mossline-call-time" dateTime={`PT${elapsed}S`}>
                {clock(elapsed)}
              </time>
            )}
          </div>
        </div>

        <HoverTip tip="Voice settings" compact>
          <button
            type="button"
            className="mossline-call-circle"
            data-active={settingsOpen || undefined}
            aria-label="Voice call settings"
            aria-expanded={settingsOpen}
            onClick={() => setSettingsOpen((openNow) => !openNow)}
          >
            <IconSettingsGear4 size={16} />
          </button>
        </HoverTip>

        <HoverTip tip={voice.micMuted ? "Unmute" : "Mute"} compact>
          <button
            type="button"
            className="mossline-call-circle"
            data-muted={voice.micMuted || undefined}
            aria-label={voice.micMuted ? "Unmute microphone" : "Mute microphone"}
            aria-pressed={voice.micMuted}
            disabled={!connected}
            onClick={() => setVoiceMicMuted(!voice.micMuted)}
          >
            {voice.micMuted ? <IconMicrophoneOff size={16} /> : <IconMicrophone size={16} />}
          </button>
        </HoverTip>

        <HoverTip tip={voice.status === "connecting" ? "Cancel call" : "End call"} compact>
          <button
            type="button"
            className="mossline-call-circle mossline-call-circle-end"
            onClick={onEnd}
            aria-label={voice.status === "connecting" ? "Cancel call" : `End call with ${name}`}
          >
            <IconCallCancel size={17} />
          </button>
        </HoverTip>
      </div>

      {voice.error && connected && (
        <p className="mossline-call-warning" role="alert">
          {voice.error}
        </p>
      )}

      {settingsOpen && (
        <div className="mossline-call-settings">
          {grok && (
            <label className="mossline-call-field">
              <span>Voice</span>
              <select
                value={prefs.voice}
                onChange={(e) => updatePref({ voice: e.currentTarget.value })}
              >
                <option value="Liora">Liora</option>
                <option value="Ara">Ara</option>
                <option value="Rex">Rex</option>
                <option value="Sal">Sal</option>
                <option value="Eve">Eve</option>
                <option value="Leo">Leo</option>
              </select>
            </label>
          )}
          <label className="mossline-call-field">
            <span>Language</span>
            <select
              value={prefs.language}
              onChange={(e) => updatePref({ language: e.currentTarget.value })}
            >
              <option value="auto">Auto</option>
              <option value="en">English</option>
              <option value="hi">Hindi</option>
              <option value="es">Spanish</option>
              <option value="fr">French</option>
              <option value="de">German</option>
              <option value="ja">Japanese</option>
            </select>
          </label>
          <div className="mossline-call-field">
            <span>Speed</span>
            <div className="mossline-speed-slider">
              <div className="mossline-speed-track">
                <div
                  className="mossline-speed-fill"
                  style={{
                    width: `${((speedIdx + 1) / SPEED_STEPS.length) * 100}%`,
                  }}
                />
                {SPEED_STEPS.map((step, idx) => (
                  <button
                    key={step}
                    type="button"
                    className="mossline-speed-dot"
                    data-active={idx === speedIdx || undefined}
                    data-filled={idx < speedIdx || undefined}
                    aria-label={`Speed ${step}`}
                    aria-pressed={idx === speedIdx}
                    onClick={() => updatePref({ speed: step })}
                  />
                ))}
              </div>
              <span className="mossline-speed-value">
                {SPEED_STEPS[speedIdx].replace("x", "×")}
              </span>
            </div>
          </div>
        </div>
      )}
    </section>
  );
}
