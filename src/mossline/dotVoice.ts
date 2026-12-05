// Voice calls with a ChatGPT Dot. Agent Hub allocates the call with ChatGPT,
// signed in as the linked account (the sign-in the Dots bridge keeps); the audio
// then flows over WebRTC straight between this window and ChatGPT's realtime
// service. Live events (Dot's turns) arrive on the "oai-events" data channel.
import { inboxRequest } from "./useInbox";

type Turn = { role?: unknown };
type DotEvent = { type?: unknown; turn?: Turn };
type Started = { answer: string; callId: string; attachmentOwner: string };

export type DotCall = {
  kind: "dot";
  agentId: string;
  callId: string;
  stream: MediaStream;
  audio: AudioContext;
  peer: RTCPeerConnection;
  /** Dot's voice plays through this element; WebRTC echo cancellation hears it. */
  player: HTMLAudioElement;
  outputLevel?: AnalyserNode;
  inputLevel?: AnalyserNode;
  startedAt: number;
  closed: boolean;
};

export type DotCallEvents = {
  /** Dot started or finished a spoken turn. */
  onSpeaking: (speaking: boolean) => void;
  /** The connection dropped on its own (not a hang-up). */
  onLost: () => void;
};

function post<T>(agentId: string, action: "start" | "attach" | "stop", body: object) {
  return inboxRequest<T>(`/api/${agentId}/voice/${action}`, body);
}

/** Resolve once ICE gathering finishes, or after a short wait (ChatGPT
 * takes one offer, so it should carry the candidates we have). */
function gathered(peer: RTCPeerConnection) {
  if (peer.iceGatheringState === "complete") return Promise.resolve();
  return new Promise<void>((resolve) => {
    const timer = window.setTimeout(resolve, 2500);
    peer.addEventListener("icegatheringstatechange", () => {
      if (peer.iceGatheringState !== "complete") return;
      window.clearTimeout(timer);
      resolve();
    });
  });
}

/** Wait for the media connection, failing if it can't be made. */
function connected(peer: RTCPeerConnection) {
  return new Promise<void>((resolve, reject) => {
    const timer = window.setTimeout(() => reject(new Error("Dot did not answer the call.")), 20000);
    const check = () => {
      if (peer.connectionState === "connected") {
        window.clearTimeout(timer);
        resolve();
      } else if (peer.connectionState === "failed" || peer.connectionState === "closed") {
        window.clearTimeout(timer);
        reject(new Error("The call to Dot could not connect."));
      }
    };
    peer.addEventListener("connectionstatechange", check);
    check();
  });
}

export async function openDotCall(
  agentId: string,
  stream: MediaStream,
  audio: AudioContext,
  events: DotCallEvents,
): Promise<DotCall> {
  const peer = new RTCPeerConnection();
  const player = new Audio();
  player.autoplay = true;
  const call: DotCall = {
    kind: "dot",
    agentId,
    callId: "",
    stream,
    audio,
    peer,
    player,
    startedAt: 0,
    closed: false,
  };
  try {
    for (const track of stream.getAudioTracks()) peer.addTrack(track, stream);
    const input = audio.createMediaStreamSource(stream);
    call.inputLevel = audio.createAnalyser();
    call.inputLevel.fftSize = 512;
    input.connect(call.inputLevel);

    peer.addEventListener("track", ({ streams: [remote] }) => {
      if (!remote || call.closed) return;
      player.srcObject = remote;
      void player.play().catch(() => {});
      // Only for the loudness meter; the element does the playing.
      call.outputLevel = audio.createAnalyser();
      call.outputLevel.fftSize = 512;
      audio.createMediaStreamSource(remote).connect(call.outputLevel);
    });

    const channel = peer.createDataChannel("oai-events");
    channel.addEventListener("message", ({ data }) => {
      let event: DotEvent;
      try {
        event = JSON.parse(String(data)) as DotEvent;
      } catch {
        return;
      }
      if (call.closed || event.turn?.role !== "assistant") return;
      if (event.type === "turn.created") events.onSpeaking(true);
      if (event.type === "turn.done") events.onSpeaking(false);
    });

    await peer.setLocalDescription(await peer.createOffer());
    await gathered(peer);
    const offer = peer.localDescription?.sdp;
    if (!offer) throw new Error("Clovy could not prepare the call.");
    const started = await post<Started>(agentId, "start", { offer });
    call.callId = started.callId;
    if (call.closed) throw new Error("Voice call was cancelled.");
    await peer.setRemoteDescription({ type: "answer", sdp: started.answer });
    await connected(peer);
    call.startedAt = Date.now();
    // Bring Dot itself into the call unless ChatGPT already did. Dot can
    // already talk before this finishes, so the call doesn't wait for it.
    if (started.attachmentOwner !== "voice-backend") {
      void post(agentId, "attach", { callId: call.callId }).catch(() => {});
    }
    peer.addEventListener("connectionstatechange", () => {
      if (
        !call.closed &&
        (peer.connectionState === "failed" || peer.connectionState === "closed")
      ) {
        events.onLost();
      }
    });
    return call;
  } catch (error) {
    await closeDotCall(call);
    throw error;
  }
}

export async function closeDotCall(call: DotCall) {
  if (call.closed) return;
  call.closed = true;
  call.player.pause();
  call.player.srcObject = null;
  call.peer.close();
  call.inputLevel?.disconnect();
  call.outputLevel?.disconnect();
  for (const track of call.stream.getTracks()) track.stop();
  await call.audio.close().catch(() => {});
  if (call.callId) {
    const durationMs = call.startedAt ? Date.now() - call.startedAt : 0;
    // ChatGPT may still be bringing Dot into the call; the hang-up is
    // already done here, so don't make the caller wait for ChatGPT to agree.
    void post(call.agentId, "stop", { callId: call.callId, durationMs }).catch(() => {});
  }
}
