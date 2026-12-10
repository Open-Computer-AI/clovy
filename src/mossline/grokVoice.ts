// Voice calls for Clovy, one at a time, with a Grok Bot or a ChatGPT Dot.
// Grok is a port of Agent Hub's grok_voice.js: the inbox service prepares the
// bot's voice session and a short-lived credential through Nuncio, then the
// WebView streams 24 kHz PCM straight to xAI's realtime socket. Conversation
// search goes back through the inbox service. Dot calls run over WebRTC (see
// dotVoice.ts) and share this state, so the call panel works for both.
import { invoke, isTauri } from "@tauri-apps/api/core";
import { useSyncExternalStore } from "react";
import { loadVoicePrefs } from "./AgentInspector";
import { closeDotCall, type DotCall, openDotCall } from "./dotVoice";
import { type AgentId, isDot } from "./model";
import { inboxRequest } from "./useInbox";

export type VoiceStatus = "idle" | "connecting" | "listening" | "speaking" | "error";
export type VoiceState = {
  status: VoiceStatus;
  agentId: string | null;
  error: string;
  micDenied: boolean;
  micMuted: boolean;
  speakerMuted: boolean;
  /** When the call connected, for the call timer. */
  startedAt: number | null;
};

export function openMicrophoneSettings(): Promise<unknown> {
  return inboxRequest("/api/system/microphone-access", {});
}

/**
 * Ask macOS AVFoundation directly for microphone permission from the host app process
 * before WKWebView calls getUserMedia. This triggers the native macOS permission dialog
 * and guarantees Clovy appears in System Settings › Privacy & Security › Microphone.
 */
export async function ensureNativeMicrophoneAccess(): Promise<"authorized" | "denied"> {
  if (!isTauri()) return "authorized";
  try {
    const result = await invoke<string>("request_microphone_access");
    return result === "denied" ? "denied" : "authorized";
  } catch {
    return "authorized";
  }
}

export function isMicPermissionError(error: unknown): boolean {
  if (error instanceof DOMException) {
    if (error.name === "NotAllowedError" || error.name === "PermissionDeniedError") return true;
  }
  if (error instanceof Error) {
    if (error.name === "NotAllowedError" || error.name === "PermissionDeniedError") return true;
    const msg = error.message.toLowerCase();
    if (msg.includes("permission denied") || msg.includes("not allowed by the user agent")) {
      return true;
    }
  }
  return false;
}

type Tool = { name: string; [key: string]: unknown };
type Setup = {
  callId: string;
  credential: {
    clientSecret: string;
    expiresAtUnixSeconds: number;
    model: string;
    websocketUrl: string;
  };
  session: {
    instructions: string;
    tools: Tool[];
    voice?: string;
    greeting?: string;
    userFirstGraceMs?: number;
  };
};
type Call = {
  agentId: string;
  callId: string;
  session: Setup["session"];
  tools: Set<string>;
  toolCalls: Set<string>;
  stream: MediaStream;
  audio: AudioContext;
  socket: WebSocket | null;
  sources: Set<AudioBufferSourceNode>;
  playbackAt: number;
  capture?: AudioWorkletNode;
  /** Grok's playback runs through this gain (the speaker control) and analyser. */
  output: GainNode;
  outputLevel: AnalyserNode;
  inputLevel?: AnalyserNode;
  input?: MediaStreamAudioSourceNode;
  muted?: GainNode;
  responseActive: boolean;
  responseWanted: boolean;
  endAfterResponse: boolean;
  pendingToolCalls: number;
  closed: boolean;
  lastError: string;
  greetTimer?: number;
};
type RealtimeEvent = {
  type?: string;
  delta?: unknown;
  call_id?: unknown;
  name?: unknown;
  arguments?: unknown;
  error?: { message?: unknown; code?: unknown };
};

const RATE = 24000;
let state: VoiceState = {
  status: "idle",
  agentId: null,
  error: "",
  micDenied: false,
  micMuted: false,
  speakerMuted: false,
  startedAt: null,
};
const listeners = new Set<() => void>();
let active: Call | DotCall | null = null;

function isDotCall(call: Call | DotCall): call is DotCall {
  return "peer" in call;
}
let starting = false;
let generation = 0;
let startAbort: AbortController | null = null;

function notify() {
  for (const listener of listeners) listener();
}

function publish(status: VoiceStatus, agentId: string | null, error = "", micDenied = false) {
  const live = status !== "idle" && status !== "error";
  const connected = status === "listening" || status === "speaking";
  state = {
    status,
    agentId,
    error,
    micDenied,
    micMuted: live && state.micMuted,
    speakerMuted: live && state.speakerMuted,
    startedAt: live ? (state.startedAt ?? (connected ? Date.now() : null)) : null,
  };
  notify();
}

/** Mute your microphone. The track keeps sending silence, so the server's
 * turn detection still sees the pause and answers what you already said. */
export function setVoiceMicMuted(muted: boolean) {
  for (const track of active?.stream.getAudioTracks() ?? []) track.enabled = !muted;
  state = { ...state, micMuted: muted };
  notify();
}

/** Silence the other side's voice without ending the call. */
export function setVoiceSpeakerMuted(muted: boolean) {
  if (active && isDotCall(active)) active.player.muted = muted;
  else if (active) active.output.gain.value = muted ? 0 : 1;
  state = { ...state, speakerMuted: muted };
  notify();
}

const samples = new Float32Array(512);
function level(node?: AnalyserNode) {
  if (!node) return 0;
  node.getFloatTimeDomainData(samples);
  let sum = 0;
  for (const sample of samples) sum += sample * sample;
  return Math.sqrt(sum / samples.length);
}

/** Current loudness (RMS, 0–1) of your microphone and of the other side's voice. */
export function voiceLevels() {
  const call = active;
  if (!call || call.closed) return { mine: 0, theirs: 0 };
  return {
    mine: state.micMuted ? 0 : level(call.inputLevel),
    theirs: state.speakerMuted ? 0 : level(call.outputLevel),
  };
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useGrokVoice() {
  return useSyncExternalStore(subscribe, () => state);
}

export function voiceSupported(agentId?: AgentId) {
  if (
    typeof navigator === "undefined" ||
    typeof navigator.mediaDevices?.getUserMedia !== "function"
  )
    return false;
  if (typeof window === "undefined") return false;
  if (agentId && isDot(agentId)) return "RTCPeerConnection" in window;
  return "AudioWorkletNode" in window;
}

function send(call: Call, event: object) {
  if (call.socket?.readyState === WebSocket.OPEN) call.socket.send(JSON.stringify(event));
}

function clearPlayback(call: Call) {
  for (const source of call.sources) {
    try {
      source.stop();
    } catch {}
  }
  call.sources.clear();
  call.playbackAt = 0;
}

function playPcm(call: Call, base64: string) {
  if (call.closed) return;
  const raw = atob(base64);
  if (raw.length < 2 || raw.length % 2) return;
  const bytes = new Uint8Array(raw.length);
  for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
  const view = new DataView(bytes.buffer);
  const samples = new Float32Array(bytes.byteLength / 2);
  for (let i = 0; i < samples.length; i++) samples[i] = view.getInt16(i * 2, true) / 32768;
  const buffer = call.audio.createBuffer(1, samples.length, RATE);
  buffer.copyToChannel(samples, 0);
  const source = call.audio.createBufferSource();
  source.buffer = buffer;
  source.connect(call.output);
  const startAt = Math.max(call.audio.currentTime + 0.025, call.playbackAt);
  call.playbackAt = startAt + buffer.duration;
  call.sources.add(source);
  source.onended = () => {
    call.sources.delete(source);
    // The reply is "done" on the server before its buffered audio finishes
    // here; stay "speaking" until the last chunk has actually played.
    if (!call.closed && !call.sources.size && !call.responseActive && state.status === "speaking") {
      publish("listening", call.agentId);
    }
  };
  source.start(startAt);
  publish("speaking", call.agentId);
}

function requestResponse(call: Call) {
  call.responseWanted = true;
  if (call.responseActive || call.pendingToolCalls) return;
  call.responseWanted = false;
  send(call, { type: "response.create" });
}

async function runTool(call: Call, toolCallId: string, event: RealtimeEvent) {
  let output: unknown;
  try {
    const name = event.name;
    if (typeof name !== "string" || !call.tools.has(name)) throw new Error("Undeclared tool.");
    if (name === "end_the_call") {
      call.endAfterResponse = true;
      output = { ok: true };
    } else {
      const input = JSON.parse(typeof event.arguments === "string" ? event.arguments : "{}");
      if (!input || typeof input !== "object" || Array.isArray(input)) {
        throw new Error("Invalid tool input.");
      }
      const result = await inboxRequest<{ output?: unknown }>("/api/grok/voice/tool", {
        callId: call.callId,
        toolCallId,
        name,
        input,
      });
      output = result.output ?? result;
    }
  } catch {
    output = { ok: false, error: "The voice tool could not complete." };
  } finally {
    if (!call.closed) {
      send(call, {
        type: "conversation.item.create",
        item: { type: "function_call_output", call_id: toolCallId, output: JSON.stringify(output) },
      });
      call.pendingToolCalls--;
      requestResponse(call);
    }
  }
}

function scheduleTool(call: Call, event: RealtimeEvent) {
  const id = event.call_id;
  if (
    typeof id !== "string" ||
    !/^[A-Za-z0-9_-]{1,200}$/.test(id) ||
    call.toolCalls.has(id) ||
    call.toolCalls.size >= 512
  ) {
    return;
  }
  call.toolCalls.add(id);
  call.pendingToolCalls++;
  void runTool(call, id, event);
}

function finishAfterPlayback(call: Call) {
  if (call.closed) return;
  if (call.sources.size) {
    window.setTimeout(() => finishAfterPlayback(call), 50);
    return;
  }
  void stopGrokVoice();
}

function bytesToBase64(buffer: ArrayBuffer) {
  const bytes = new Uint8Array(buffer);
  let binary = "";
  for (let offset = 0; offset < bytes.length; offset += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000));
  }
  return btoa(binary);
}

/** Linearly resample PCM16 little-endian audio when the host AudioContext isn't at 24 kHz. */
function resamplePcm16(buffer: ArrayBuffer, fromRate: number, toRate: number): ArrayBuffer {
  if (fromRate === toRate) return buffer;
  const input = new Int16Array(buffer);
  if (!input.length) return buffer;
  const ratio = fromRate / toRate;
  const outLength = Math.max(1, Math.round(input.length / ratio));
  const out = new Int16Array(outLength);
  for (let i = 0; i < outLength; i++) {
    const pos = i * ratio;
    const lo = Math.floor(pos);
    const hi = Math.min(lo + 1, input.length - 1);
    const frac = pos - lo;
    out[i] = Math.round(input[lo] * (1 - frac) + input[hi] * frac);
  }
  return out.buffer;
}

async function openAudio(call: Call) {
  if (call.capture) return;
  await call.audio.audioWorklet.addModule("/grok-voice-worklet.js");
  if (call.closed) return;
  const input = call.audio.createMediaStreamSource(call.stream);
  const capture = new AudioWorkletNode(call.audio, "grok-voice-capture", {
    numberOfInputs: 1,
    numberOfOutputs: 1,
    outputChannelCount: [1],
  });
  // The worklet must reach the destination to keep running; route it through
  // a silent gain so the caller doesn't hear their own microphone.
  const muted = call.audio.createGain();
  muted.gain.value = 0;
  capture.port.onmessage = ({ data }: MessageEvent<ArrayBuffer>) => {
    if (call.closed) return;
    const pcm = resamplePcm16(data, call.audio.sampleRate, RATE);
    send(call, { type: "input_audio_buffer.append", audio: bytesToBase64(pcm) });
  };
  input.connect(capture);
  const inputLevel = call.audio.createAnalyser();
  inputLevel.fftSize = 512;
  input.connect(inputLevel);
  capture.connect(muted);
  muted.connect(call.audio.destination);
  Object.assign(call, { capture, input, muted, inputLevel });
  await call.audio.resume();
}

/** Like Grok's own client: if the caller stays quiet, the bot opens the call. */
function scheduleGreeting(call: Call) {
  const direction = call.session.greeting;
  if (!direction || call.greetTimer !== undefined) return;
  const grace = call.session.userFirstGraceMs ?? 3000;
  call.greetTimer = window.setTimeout(() => {
    if (call.closed || call.responseActive) return;
    send(call, { type: "response.create", response: { instructions: direction } });
  }, grace);
}

async function handleEvent(call: Call, event: RealtimeEvent) {
  switch (event.type) {
    case "session.updated":
      await openAudio(call);
      if (!call.closed) publish("listening", call.agentId);
      scheduleGreeting(call);
      break;
    case "input_audio_buffer.speech_started":
      window.clearTimeout(call.greetTimer);
      clearPlayback(call);
      if (call.responseActive) send(call, { type: "response.cancel" });
      publish("listening", call.agentId);
      break;
    case "response.created":
      call.responseActive = true;
      publish("speaking", call.agentId);
      break;
    case "response.output_audio.delta":
    case "response.audio.delta":
      if (typeof event.delta === "string") playPcm(call, event.delta);
      break;
    case "response.function_call_arguments.done":
      scheduleTool(call, event);
      break;
    case "response.done":
      call.responseActive = false;
      if (call.responseWanted) requestResponse(call);
      else if (call.endAfterResponse) finishAfterPlayback(call);
      else if (!call.closed && !call.sources.size) publish("listening", call.agentId);
      break;
    case "error": {
      // Realtime error events are usually about one request (a cancel with
      // nothing to cancel, a bad tool output) and the session carries on. Keep
      // the call; if the server really gives up it closes the socket.
      const message = event.error?.message;
      call.lastError = typeof message === "string" ? message.slice(0, 200) : "";
      break;
    }
  }
}

async function closeCall(call: Call, keepalive = false) {
  if (call.closed) return;
  call.closed = true;
  window.clearTimeout(call.greetTimer);
  clearPlayback(call);
  call.capture?.disconnect();
  call.input?.disconnect();
  call.muted?.disconnect();
  call.inputLevel?.disconnect();
  call.output.disconnect();
  for (const track of call.stream.getTracks()) track.stop();
  if (call.socket && call.socket.readyState < WebSocket.CLOSING) call.socket.close();
  await call.audio.close().catch(() => {});
  if (keepalive) {
    void fetch("/api/grok/voice/end", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ callId: call.callId }),
      keepalive: true,
    }).catch(() => {});
  } else {
    await inboxRequest("/api/grok/voice/end", { callId: call.callId }).catch(() => {});
  }
}

function connect(call: Call, setup: Setup, token: number) {
  const url = new URL(setup.credential.websocketUrl);
  if (url.protocol !== "wss:" || url.hostname !== "api.x.ai") {
    throw new Error("Grok returned an unsupported voice endpoint.");
  }
  if (setup.credential.model) url.searchParams.set("model", setup.credential.model);
  return new Promise<void>((resolve, reject) => {
    let configured = false;
    let settled = false;
    let queue = Promise.resolve();
    const settleResolve = () => {
      if (settled) return;
      settled = true;
      window.clearTimeout(timeout);
      resolve();
    };
    const settleReject = (err: Error) => {
      if (settled) return;
      settled = true;
      window.clearTimeout(timeout);
      reject(err);
    };
    const timeout = window.setTimeout(
      () => settleReject(new Error("Grok voice did not finish connecting.")),
      15000,
    );
    const socket = new WebSocket(url.toString(), [
      `xai-client-secret.${setup.credential.clientSecret}`,
    ]);
    call.socket = socket;
    socket.addEventListener(
      "open",
      () => {
        send(call, {
          type: "session.update",
          session: {
            instructions: call.session.instructions,
            tools: call.session.tools,
            resumption: { enabled: true },
            turn_detection: { type: "server_vad" },
            audio: {
              input: {
                format: { type: "audio/pcm", rate: RATE },
                transcription: { model: "grok-transcribe", language_hint: "en" },
              },
              output: { format: { type: "audio/pcm", rate: RATE } },
            },
            ...(call.session.voice ? { voice: call.session.voice } : {}),
          },
        });
        setup.credential.clientSecret = "";
      },
      { once: true },
    );
    socket.addEventListener("message", ({ data }) => {
      queue = queue
        .then(async () => {
          if (call.closed) return;
          const event = JSON.parse(String(data)) as RealtimeEvent;
          await handleEvent(call, event);
          if (event.type === "error" && !configured) {
            throw new Error(call.lastError || "Grok voice rejected the session.");
          }
          if (event.type === "session.updated" && !configured) {
            configured = true;
            settleResolve();
          }
        })
        .catch(() => {
          if (!configured) {
            settleReject(new Error("Grok voice could not configure its audio session."));
            return;
          }
          if (active === call) active = null;
          void closeCall(call);
          publish("error", call.agentId, "Grok voice could not continue. Start a new call.");
        });
    });
    socket.addEventListener(
      "error",
      () => {
        settleReject(
          new Error("Grok voice could not connect. Check the Nuncio sign-in and try again."),
        );
      },
      { once: true },
    );
    socket.addEventListener(
      "close",
      () => {
        if (!configured) {
          const reason = call.lastError ? ` (${call.lastError})` : "";
          settleReject(new Error(`Grok voice disconnected${reason}. Start a new call.`));
          return;
        }
        if (!call.closed && token === generation) {
          const reason = call.lastError ? ` (${call.lastError})` : "";
          void stopGrokVoice().then(() =>
            publish("error", call.agentId, `Grok voice disconnected${reason}. Start a new call.`),
          );
        }
      },
      { once: true },
    );
  });
}

function createVoiceAudioContext(forDot: boolean): AudioContext {
  if (forDot) return new AudioContext();
  try {
    return new AudioContext({ sampleRate: RATE });
  } catch {
    return new AudioContext();
  }
}

async function start(agentId: string) {
  if (starting) return;
  starting = true;
  const token = ++generation;
  const abort = new AbortController();
  startAbort = abort;
  let call: Call | undefined;
  let stream: MediaStream | undefined;
  let audio: AudioContext | undefined;
  publish("connecting", agentId);
  try {
    const dot = isDot(agentId as AgentId);
    if (!voiceSupported(agentId as AgentId)) {
      throw new Error("This window does not support microphone calls.");
    }
    const nativeStatus = await ensureNativeMicrophoneAccess();
    if (nativeStatus === "denied") {
      throw new DOMException("Permission denied", "NotAllowedError");
    }
    audio = createVoiceAudioContext(dot);
    void audio.resume().catch(() => {});
    stream = await navigator.mediaDevices.getUserMedia({
      audio: {
        channelCount: 1,
        echoCancellation: true,
        noiseSuppression: true,
        autoGainControl: true,
      },
    });
    if (token !== generation || abort.signal.aborted) throw new Error("Voice call was cancelled.");
    if (dot) {
      await startDot(agentId, stream, audio, token, abort.signal);
      return;
    }
    const prefs = loadVoicePrefs(agentId);
    const voicePayload: Record<string, string> = { agent: agentId };
    if (prefs.voice) voicePayload.voice = prefs.voice;
    if (prefs.language && prefs.language !== "auto") voicePayload.language = prefs.language;
    const setup = await inboxRequest<Setup>("/api/grok/voice/session", voicePayload, abort.signal);
    if (Number(setup.credential.expiresAtUnixSeconds) <= Date.now() / 1000 + 5) {
      throw new Error("Grok voice credentials expired. Try again.");
    }
    const output = audio.createGain();
    const outputLevel = audio.createAnalyser();
    outputLevel.fftSize = 512;
    output.connect(outputLevel);
    outputLevel.connect(audio.destination);
    call = {
      output,
      outputLevel,
      agentId,
      callId: setup.callId,
      session: setup.session,
      tools: new Set(setup.session.tools.map((tool) => tool.name)),
      toolCalls: new Set(),
      stream,
      audio,
      socket: null,
      sources: new Set(),
      playbackAt: 0,
      responseActive: false,
      responseWanted: false,
      endAfterResponse: false,
      pendingToolCalls: 0,
      closed: false,
      lastError: "",
    };
    if (token !== generation) throw new Error("Voice call was cancelled.");
    active = call;
    await connect(call, setup, token);
    if (token !== generation) throw new Error("Voice call was cancelled.");
  } catch (error) {
    if (call) {
      if (active === call) active = null;
      await closeCall(call);
    } else {
      for (const track of stream?.getTracks() ?? []) track.stop();
      await audio?.close().catch(() => {});
    }
    if (token === generation) {
      const denied = isMicPermissionError(error);
      if (denied) {
        // Open macOS System Settings › Privacy & Security › Microphone automatically
        // so the user only has to toggle Clovy on.
        void openMicrophoneSettings().catch(() => {});
      }
      publish(
        "error",
        agentId,
        denied
          ? "Allow microphone access for Clovy in System Settings › Privacy & Security › Microphone."
          : error instanceof Error && error.message
            ? error.message
            : isDot(agentId as AgentId)
              ? "The call to Dot could not start."
              : "Grok voice could not start.",
        denied,
      );
    }
  } finally {
    if (startAbort === abort) startAbort = null;
    if (token === generation) starting = false;
  }
}

/** Each Dot turn gets a number, so a finished turn's wait can't end a newer one. */
let dotTurn = 0;

/** Dot's turn ends in its events before its audio finishes playing here; stay
 * "speaking" until the voice has actually gone quiet. */
function settleDot(call: DotCall, turn: number) {
  let quietSince = 0;
  const check = () => {
    if (call.closed || active !== call || turn !== dotTurn || state.status !== "speaking") return;
    if (level(call.outputLevel) > 0.01) quietSince = 0;
    else quietSince ||= Date.now();
    if (quietSince && Date.now() - quietSince > 350) publish("listening", call.agentId);
    else window.setTimeout(check, 80);
  };
  check();
}

async function startDot(
  agentId: string,
  stream: MediaStream,
  audio: AudioContext,
  token: number,
  signal: AbortSignal,
) {
  let call: DotCall | undefined;
  // Dot greets as soon as the call connects, possibly before it's ours to show.
  let speaking = false;
  call = await openDotCall(
    agentId,
    stream,
    audio,
    {
      onSpeaking(now) {
        speaking = now;
        if (now) dotTurn++;
        if (!call || active !== call) return;
        if (now) publish("speaking", agentId);
        else settleDot(call, dotTurn);
      },
      onLost() {
        if (!call || active !== call) return;
        void stopGrokVoice().then(() =>
          publish("error", agentId, "The call with Dot dropped. Start a new call."),
        );
      },
      onAudioError(message) {
        if (!call || active !== call) return;
        state = { ...state, error: message };
        notify();
      },
    },
    signal,
  );
  if (token !== generation || signal.aborted) {
    await closeDotCall(call);
    throw new Error("Voice call was cancelled.");
  }
  active = call;
  publish(speaking ? "speaking" : "listening", agentId);
}

export async function stopGrokVoice(keepalive = false) {
  generation++;
  startAbort?.abort();
  startAbort = null;
  starting = false;
  const call = active;
  active = null;
  if (call) await (isDotCall(call) ? closeDotCall(call, keepalive) : closeCall(call, keepalive));
  publish("idle", null);
}

/** Start a call with this bot, or end the one in progress. */
export async function toggleGrokVoice(agentId: string) {
  // Tapping while connecting cancels; the pending attempt sees the new
  // generation and tears itself down.
  const ongoing = starting ? state.agentId === agentId : active?.agentId === agentId;
  if (starting) {
    await stopGrokVoice();
    if (!ongoing) await start(agentId);
    return;
  }
  if (active) await stopGrokVoice();
  if (!ongoing) await start(agentId);
}

/** End a call (or a connecting one) when the user switches to another agent. */
export function stopGrokVoiceUnless(agentId: string) {
  if (state.agentId && state.agentId !== agentId && (active || starting)) void stopGrokVoice();
}

if (typeof window !== "undefined") {
  window.addEventListener("pagehide", () => void stopGrokVoice(true));
}
