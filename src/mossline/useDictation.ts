import { useCallback, useEffect, useRef, useState } from "react";
import { loadVoicePrefs } from "./AgentInspector";
import {
  ensureNativeMicrophoneAccess,
  isMicPermissionError,
  openMicrophoneSettings,
} from "./grokVoice";
import { inboxRequest } from "./useInbox";

export type DictationStatus = "idle" | "recording" | "transcribing" | "error";

export type DictationState = {
  status: DictationStatus;
  level: number;
  elapsed: number;
  interim: string;
  error: string;
  micDenied: boolean;
  provider: string;
};

type SpeechRecognitionEventLike = {
  resultIndex: number;
  results: ArrayLike<{
    isFinal: boolean;
    0?: { transcript?: string };
  }>;
};

type SpeechRecognitionLike = {
  continuous: boolean;
  interimResults: boolean;
  lang: string;
  onresult: ((event: SpeechRecognitionEventLike) => void) | null;
  onerror: (() => void) | null;
  start: () => void;
  stop: () => void;
  abort: () => void;
};

type SpeechRecognitionCtor = new () => SpeechRecognitionLike;

const TARGET_RATE = 24000;
const MAX_RECORD_SECONDS = 120;

/** Downsample mono Float32 audio from inputRate to 24 kHz signed 16-bit PCM. */
export function downsampleToPcm16(chunks: Float32Array[], inputRate: number): Int16Array {
  let totalLength = 0;
  for (const chunk of chunks) totalLength += chunk.length;
  if (!totalLength) return new Int16Array(0);

  const merged = new Float32Array(totalLength);
  let offset = 0;
  for (const chunk of chunks) {
    merged.set(chunk, offset);
    offset += chunk.length;
  }

  if (inputRate === TARGET_RATE) {
    const out = new Int16Array(merged.length);
    for (let i = 0; i < merged.length; i++) {
      const clamped = Math.max(-1, Math.min(1, merged[i]));
      out[i] = clamped < 0 ? clamped * 0x8000 : clamped * 0x7fff;
    }
    return out;
  }

  const ratio = inputRate / TARGET_RATE;
  const outLength = Math.max(1, Math.floor(merged.length / ratio));
  const out = new Int16Array(outLength);
  for (let i = 0; i < outLength; i++) {
    const start = Math.floor(i * ratio);
    const end = Math.min(merged.length, Math.floor((i + 1) * ratio));
    let sum = 0;
    let count = 0;
    for (let j = start; j < end; j++) {
      sum += merged[j];
      count++;
    }
    const sample = count ? sum / count : merged[start] || 0;
    const clamped = Math.max(-1, Math.min(1, sample));
    out[i] = clamped < 0 ? clamped * 0x8000 : clamped * 0x7fff;
  }
  return out;
}

/** Wrap 24 kHz mono PCM16 samples in a standard 44-byte RIFF WAV container. */
export function encodeWavFromPcm16(pcm: Int16Array, sampleRate = TARGET_RATE): Uint8Array {
  const dataBytes = pcm.byteLength;
  const buffer = new ArrayBuffer(44 + dataBytes);
  const view = new DataView(buffer);
  const writeStr = (pos: number, str: string) => {
    for (let i = 0; i < str.length; i++) view.setUint8(pos + i, str.charCodeAt(i));
  };
  writeStr(0, "RIFF");
  view.setUint32(4, 36 + dataBytes, true);
  writeStr(8, "WAVE");
  writeStr(12, "fmt ");
  view.setUint32(16, 16, true); // PCM chunk size
  view.setUint16(20, 1, true); // Linear PCM
  view.setUint16(22, 1, true); // Mono
  view.setUint32(24, sampleRate, true);
  view.setUint32(28, sampleRate * 2, true); // Byte rate
  view.setUint16(32, 2, true); // Block align
  view.setUint16(34, 16, true); // Bits per sample
  writeStr(36, "data");
  view.setUint32(40, dataBytes, true);
  new Uint8Array(buffer, 44).set(new Uint8Array(pcm.buffer, pcm.byteOffset, pcm.byteLength));
  return new Uint8Array(buffer);
}

function bytesToBase64(bytes: Uint8Array): string {
  let binary = "";
  const step = 0x8000;
  for (let i = 0; i < bytes.length; i += step) {
    binary += String.fromCharCode(...bytes.subarray(i, Math.min(i + step, bytes.length)));
  }
  return btoa(binary);
}

function browserSpeechCtor(): SpeechRecognitionCtor | null {
  if (typeof window === "undefined") return null;
  const win = window as unknown as {
    SpeechRecognition?: SpeechRecognitionCtor;
    webkitSpeechRecognition?: SpeechRecognitionCtor;
  };
  return win.SpeechRecognition || win.webkitSpeechRecognition || null;
}

export function dictationSupported(): boolean {
  return (
    typeof navigator !== "undefined" &&
    (typeof navigator.mediaDevices?.getUserMedia === "function" || browserSpeechCtor() !== null)
  );
}

/**
 * Composer Speech-to-Text hook usable across every agent (Dot, Grok Bot, Fo, Instinct, Boardy).
 * - Captures 24 kHz mono PCM16 + WAV via Web Audio API and routes through /api/transcribe
 *   (ChatGPT/Dot Whisper + Grok native grok-transcribe).
 * - Simultaneously runs native Web Speech API when available for live interim preview and
 *   offline/fallback dictation.
 * - Automatically opens macOS System Settings › Privacy & Security › Microphone on denial.
 */
export function useDictation({
  agentId,
  mode,
  onTranscript,
}: {
  agentId: string;
  mode: "sample" | "live";
  onTranscript: (text: string) => void;
}) {
  const [state, setState] = useState<DictationState>({
    status: "idle",
    level: 0,
    elapsed: 0,
    interim: "",
    error: "",
    micDenied: false,
    provider: "",
  });

  const streamRef = useRef<MediaStream | null>(null);
  const audioCtxRef = useRef<AudioContext | null>(null);
  const processorRef = useRef<ScriptProcessorNode | null>(null);
  const sourceRef = useRef<MediaStreamAudioSourceNode | null>(null);
  const chunksRef = useRef<Float32Array[]>([]);
  const sampleRateRef = useRef(48000);
  const recognitionRef = useRef<SpeechRecognitionLike | null>(null);
  const localFinalRef = useRef("");
  const localInterimRef = useRef("");
  const timerRef = useRef<number | undefined>(undefined);
  const startedAtRef = useRef(0);
  const lastLevelAtRef = useRef(0);
  const activeRef = useRef(false);
  const onTranscriptRef = useRef(onTranscript);
  onTranscriptRef.current = onTranscript;
  const agentRef = useRef(agentId);
  agentRef.current = agentId;
  const modeRef = useRef(mode);
  modeRef.current = mode;

  const cleanupAudio = useCallback(() => {
    window.clearInterval(timerRef.current);
    timerRef.current = undefined;
    try {
      processorRef.current?.disconnect();
    } catch {}
    processorRef.current = null;
    try {
      sourceRef.current?.disconnect();
    } catch {}
    sourceRef.current = null;
    for (const track of streamRef.current?.getTracks() ?? []) {
      try {
        track.stop();
      } catch {}
    }
    streamRef.current = null;
    const ctx = audioCtxRef.current;
    audioCtxRef.current = null;
    if (ctx) void ctx.close().catch(() => {});
    const rec = recognitionRef.current;
    recognitionRef.current = null;
    if (rec) {
      rec.onresult = null;
      rec.onerror = null;
      try {
        rec.stop();
      } catch {}
    }
  }, []);

  const clearError = useCallback(() => {
    setState((prev) =>
      prev.status === "error" ? { ...prev, status: "idle", error: "", micDenied: false } : prev,
    );
  }, []);

  const cancel = useCallback(() => {
    activeRef.current = false;
    chunksRef.current = [];
    localFinalRef.current = "";
    localInterimRef.current = "";
    cleanupAudio();
    setState({
      status: "idle",
      level: 0,
      elapsed: 0,
      interim: "",
      error: "",
      micDenied: false,
      provider: "",
    });
  }, [cleanupAudio]);

  const stop = useCallback(async () => {
    if (!activeRef.current) return;
    activeRef.current = false;
    const capturedChunks = chunksRef.current;
    const inputRate = sampleRateRef.current;
    const browserTranscript = `${localFinalRef.current} ${localInterimRef.current}`.trim();
    chunksRef.current = [];
    cleanupAudio();

    const pcm = downsampleToPcm16(capturedChunks, inputRate);
    // Short tap (< 0.15s of audio) with no browser speech -> quietly return to idle.
    if (pcm.length < TARGET_RATE * 0.15 && !browserTranscript) {
      setState({
        status: "idle",
        level: 0,
        elapsed: 0,
        interim: "",
        error: "",
        micDenied: false,
        provider: "",
      });
      return;
    }

    setState((prev) => ({
      ...prev,
      status: "transcribing",
      level: 0,
      error: "",
      micDenied: false,
    }));

    // In live mode, prefer connected ChatGPT (Dot) or Grok (grok-transcribe) cloud STT
    // so every agent gets studio-grade accuracy; fall back cleanly to browser SpeechRecognition.
    if (modeRef.current === "live" && pcm.length >= TARGET_RATE * 0.15) {
      try {
        const pcmBytes = new Uint8Array(pcm.buffer, pcm.byteOffset, pcm.byteLength);
        const wavBytes = encodeWavFromPcm16(pcm, TARGET_RATE);
        const prefs = loadVoicePrefs(agentRef.current);
        const preferredLang =
          prefs.language && prefs.language !== "auto"
            ? prefs.language
            : (navigator.language || "en").split("-")[0] || "en";
        const result = await inboxRequest<{ text: string; provider?: string }>("/api/transcribe", {
          agent: agentRef.current,
          pcmBase64: bytesToBase64(pcmBytes),
          wavBase64: bytesToBase64(wavBytes),
          language: preferredLang,
        });
        const text = (result.text || "").trim() || browserTranscript;
        if (text) {
          onTranscriptRef.current(text);
          setState({
            status: "idle",
            level: 0,
            elapsed: 0,
            interim: "",
            error: "",
            micDenied: false,
            provider: result.provider || "",
          });
          return;
        }
      } catch (err) {
        if (browserTranscript) {
          onTranscriptRef.current(browserTranscript);
          setState({
            status: "idle",
            level: 0,
            elapsed: 0,
            interim: "",
            error: "",
            micDenied: false,
            provider: "browser",
          });
          return;
        }
        setState({
          status: "error",
          level: 0,
          elapsed: 0,
          interim: "",
          error:
            err instanceof Error && err.message
              ? err.message
              : "Could not transcribe that recording. Try again.",
          micDenied: false,
          provider: "",
        });
        return;
      }
    }

    if (browserTranscript) {
      onTranscriptRef.current(browserTranscript);
      setState({
        status: "idle",
        level: 0,
        elapsed: 0,
        interim: "",
        error: "",
        micDenied: false,
        provider: "browser",
      });
      return;
    }

    setState({
      status: "error",
      level: 0,
      elapsed: 0,
      interim: "",
      error: "No speech was heard. Connect a Dot or Grok account for enhanced dictation.",
      micDenied: false,
      provider: "",
    });
  }, [cleanupAudio]);

  const stopRef = useRef(stop);
  stopRef.current = stop;

  const start = useCallback(async () => {
    if (activeRef.current) {
      await stop();
      return;
    }
    if (!dictationSupported()) {
      setState({
        status: "error",
        level: 0,
        elapsed: 0,
        interim: "",
        error: "Microphone dictation is not supported in this window.",
        micDenied: false,
        provider: "",
      });
      return;
    }

    chunksRef.current = [];
    localFinalRef.current = "";
    localInterimRef.current = "";
    setState({
      status: "recording",
      level: 0,
      elapsed: 0,
      interim: "",
      error: "",
      micDenied: false,
      provider: "",
    });

    try {
      const nativeStatus = await ensureNativeMicrophoneAccess();
      if (nativeStatus === "denied") {
        throw new DOMException("Permission denied", "NotAllowedError");
      }
      if (typeof navigator.mediaDevices?.getUserMedia === "function") {
        const stream = await navigator.mediaDevices.getUserMedia({
          audio: {
            channelCount: 1,
            echoCancellation: true,
            noiseSuppression: true,
            autoGainControl: true,
          },
        });
        streamRef.current = stream;
        const AudioCtx =
          window.AudioContext ||
          (window as unknown as { webkitAudioContext: typeof AudioContext }).webkitAudioContext;
        const ctx = new AudioCtx();
        audioCtxRef.current = ctx;
        sampleRateRef.current = ctx.sampleRate || 48000;
        const source = ctx.createMediaStreamSource(stream);
        sourceRef.current = source;
        // ScriptProcessorNode works reliably across macOS WKWebView, Safari, and Chrome.
        const processor = ctx.createScriptProcessor(4096, 1, 1);
        processorRef.current = processor;
        processor.onaudioprocess = (event) => {
          if (!activeRef.current) return;
          const input = event.inputBuffer.getChannelData(0);
          chunksRef.current.push(new Float32Array(input));
          const now = performance.now();
          if (now - lastLevelAtRef.current >= 60) {
            lastLevelAtRef.current = now;
            let sum = 0;
            for (let i = 0; i < input.length; i++) sum += input[i] * input[i];
            const rms = Math.sqrt(sum / input.length);
            const lifted = Math.min(1, Math.max(0, (Math.sqrt(rms) - 0.06) * 2.6));
            setState((prev) => (prev.status === "recording" ? { ...prev, level: lifted } : prev));
          }
        };
        source.connect(processor);
        // Connect through zero-gain node so audio never echoes back to speakers.
        const silence = ctx.createGain();
        silence.gain.value = 0;
        processor.connect(silence);
        silence.connect(ctx.destination);
      }

      // Run browser/macOS live speech recognition in parallel when available for live interim captions.
      const SpeechCtor = browserSpeechCtor();
      if (SpeechCtor) {
        try {
          const rec = new SpeechCtor();
          rec.continuous = true;
          rec.interimResults = true;
          rec.lang = navigator.language || "en-US";
          rec.onresult = (event) => {
            let finalText = localFinalRef.current;
            let interimText = "";
            for (let i = event.resultIndex; i < event.results.length; i++) {
              const transcript = event.results[i]?.[0]?.transcript || "";
              if (event.results[i]?.isFinal) finalText = `${finalText} ${transcript}`.trim();
              else interimText += transcript;
            }
            localFinalRef.current = finalText;
            localInterimRef.current = interimText.trim();
            const preview = `${finalText} ${interimText}`.trim();
            setState((prev) =>
              prev.status === "recording" ? { ...prev, interim: preview } : prev,
            );
          };
          rec.onerror = () => {};
          rec.start();
          recognitionRef.current = rec;
        } catch {
          recognitionRef.current = null;
        }
      }

      activeRef.current = true;
      startedAtRef.current = Date.now();
      timerRef.current = window.setInterval(() => {
        const secs = Math.floor((Date.now() - startedAtRef.current) / 1000);
        setState((prev) => (prev.status === "recording" ? { ...prev, elapsed: secs } : prev));
        if (secs >= MAX_RECORD_SECONDS) void stopRef.current();
      }, 500);
    } catch (error) {
      cleanupAudio();
      const denied = isMicPermissionError(error);
      if (denied) {
        // Open macOS System Settings › Privacy & Security › Microphone automatically.
        void openMicrophoneSettings().catch(() => {});
      }
      setState({
        status: "error",
        level: 0,
        elapsed: 0,
        interim: "",
        error: denied
          ? "Allow microphone access for Clovy in System Settings › Privacy & Security › Microphone."
          : error instanceof Error && error.message
            ? error.message
            : "Could not access your microphone.",
        micDenied: denied,
        provider: "",
      });
    }
  }, [cleanupAudio, stop]);

  // Clean up automatically if the component unmounts or the active thread switches.
  useEffect(() => {
    return () => {
      activeRef.current = false;
      cleanupAudio();
    };
  }, [cleanupAudio]);

  return {
    ...state,
    supported: dictationSupported(),
    start,
    stop,
    cancel,
    clearError,
  };
}
