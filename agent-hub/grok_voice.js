'use strict';

(() => {
  let active = null;
  let starting = false;
  let generation = 0;
  let status = 'idle';
  let statusAgent = null;
  let statusError = '';

  function publish(next, agentId, error = '') {
    status = next;
    statusAgent = agentId;
    statusError = error;
    window.dispatchEvent(new CustomEvent('grokvoicechange', {detail: {status, agentId, error}}));
  }

  async function post(path, body, { keepalive = false } = {}) {
    const response = await fetch(path, {
      method: 'POST',
      headers: {'Content-Type': 'application/json'},
      body: JSON.stringify(body),
      ...(keepalive ? { keepalive: true } : {}),
    });
    const result = await response.json();
    if (!response.ok) throw new Error(result.error || 'Grok voice could not complete the request.');
    return result;
  }

  function send(record, event) {
    if (record.socket?.readyState === WebSocket.OPEN) record.socket.send(JSON.stringify(event));
  }

  function clearPlayback(record) {
    for (const source of record.sources) {
      try { source.stop(); } catch {}
    }
    record.sources.clear();
    record.playbackAt = 0;
  }

  function playPcm(record, base64) {
    if (!record.audio || record.closed) return;
    const raw = atob(base64);
    const bytes = new Uint8Array(raw.length);
    for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
    if (bytes.byteLength < 2 || bytes.byteLength % 2) return;
    const view = new DataView(bytes.buffer);
    const samples = new Float32Array(bytes.byteLength / 2);
    for (let i = 0; i < samples.length; i++) samples[i] = view.getInt16(i * 2, true) / 32768;
    const buffer = record.audio.createBuffer(1, samples.length, 24000);
    buffer.copyToChannel(samples, 0);
    const source = record.audio.createBufferSource();
    source.buffer = buffer;
    source.connect(record.audio.destination);
    const startAt = Math.max(record.audio.currentTime + 0.025, record.playbackAt);
    record.playbackAt = startAt + buffer.duration;
    record.sources.add(source);
    source.onended = () => {
      record.sources.delete(source);
      if (!record.closed && !record.responseActive && !record.sources.size && !record.endAfterResponse) {
        publish('listening', record.agentId);
      }
    };
    source.start(startAt);
    publish('speaking', record.agentId);
  }

  function sendToolOutput(record, callId, output) {
    send(record, {
      type: 'conversation.item.create',
      item: {type: 'function_call_output', call_id: callId, output: JSON.stringify(output)},
    });
  }

  function requestResponse(record) {
    record.responseWanted = true;
    if (record.responseActive || record.pendingToolCalls) return;
    record.responseWanted = false;
    send(record, {type: 'response.create'});
  }

  function scheduleTool(record, event) {
    const callId = event.call_id;
    if (typeof callId !== 'string' || !/^[A-Za-z0-9_-]{1,200}$/.test(callId)
        || record.toolCalls.has(callId) || record.toolCalls.size >= 512) return;
    record.toolCalls.add(callId);
    record.pendingToolCalls++;
    void runTool(record, event);
  }

  function finishAfterPlayback(record) {
    if (record.closed) return;
    if (record.sources.size) {
      setTimeout(() => finishAfterPlayback(record), 50);
      return;
    }
    void stop();
  }

  async function runTool(record, event) {
    const toolCallId = event.call_id;
    let output;
    try {
      const name = event.name;
      if (typeof name !== 'string' || !record.tools.has(name)) throw new Error('Undeclared voice tool.');
      if (name === 'end_the_call') {
        record.endAfterResponse = true;
        output = {ok: true};
      } else {
        const input = JSON.parse(event.arguments || '{}');
        if (!input || typeof input !== 'object' || Array.isArray(input)) throw new Error('Invalid voice tool input.');
        const result = await post('/api/grok/voice/tool', {
          callId: record.callId, toolCallId, name, input,
        });
        output = result.output ?? result;
      }
    } catch {
      output = {ok: false, error: 'The voice tool could not complete.'};
    } finally {
      if (!record.closed) {
        if (output !== undefined) sendToolOutput(record, toolCallId, output);
        record.pendingToolCalls--;
        requestResponse(record);
      }
    }
  }

  function configure(record) {
    const config = {
      instructions: record.session.instructions,
      tools: record.session.tools,
      resumption: {enabled: true},
      turn_detection: {type: 'server_vad'},
      audio: {
        input: {
          format: {type: 'audio/pcm', rate: 24000},
          transcription: {model: 'grok-transcribe', language_hint: 'en'},
        },
        output: {format: {type: 'audio/pcm', rate: 24000}},
      },
    };
    if (typeof record.session.voice === 'string') config.voice = record.session.voice;
    send(record, {type: 'session.update', session: config});
  }

  async function openAudio(record) {
    if (record.capture || record.audioOpening) return;
    record.audioOpening = true;
    try {
      if (record.audio.sampleRate !== 24000) throw new Error('This browser could not open 24 kHz audio.');
      await record.audio.audioWorklet.addModule('/grok_voice_worklet.js');
      if (record.closed) return;
      const input = record.audio.createMediaStreamSource(record.stream);
      const capture = new AudioWorkletNode(record.audio, 'grok-voice-capture', {
        numberOfInputs: 1, numberOfOutputs: 1, outputChannelCount: [1],
      });
      const muted = record.audio.createGain();
      muted.gain.value = 0;
      capture.port.onmessage = ({data}) => {
        if (!record.closed && record.socket.readyState === WebSocket.OPEN) {
          send(record, {type: 'input_audio_buffer.append', audio: bytesToBase64(data)});
        }
      };
      input.connect(capture);
      capture.connect(muted);
      muted.connect(record.audio.destination);
      record.capture = capture;
      record.input = input;
      record.muted = muted;
      await record.audio.resume();
    } finally {
      record.audioOpening = false;
    }
  }

  function bytesToBase64(buffer) {
    const bytes = new Uint8Array(buffer);
    let binary = '';
    for (let offset = 0; offset < bytes.length; offset += 0x8000) {
      binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000));
    }
    return btoa(binary);
  }

  async function handleEvent(record, event) {
    switch (event.type) {
      case 'session.updated':
        await openAudio(record);
        if (!record.closed) publish('listening', record.agentId);
        break;
      case 'input_audio_buffer.speech_started':
        clearPlayback(record);
        if (record.responseActive) send(record, {type: 'response.cancel'});
        publish('listening', record.agentId);
        break;
      case 'response.created':
        record.responseActive = true;
        publish('speaking', record.agentId);
        break;
      case 'response.output_audio.delta':
      case 'response.audio.delta':
        if (typeof event.delta === 'string') playPcm(record, event.delta);
        break;
      case 'response.function_call_arguments.done':
        scheduleTool(record, event);
        break;
      case 'response.done':
        record.responseActive = false;
        if (record.responseWanted) requestResponse(record);
        else if (record.endAfterResponse) finishAfterPlayback(record);
        else if (!record.closed && !record.sources.size) publish('listening', record.agentId);
        break;
      case 'error':
        throw new Error('Grok voice returned an error. Check the connection and try again.');
    }
  }

  async function closeRecord(record, notifyServer = true, { keepalive = false } = {}) {
    if (!record || record.closed) return;
    record.closed = true;
    clearPlayback(record);
    record.capture?.disconnect();
    record.input?.disconnect();
    record.muted?.disconnect();
    record.stream?.getTracks().forEach((track) => track.stop());
    if (record.socket && record.socket.readyState < WebSocket.CLOSING) record.socket.close();
    await record.audio?.close().catch(() => {});
    if (notifyServer && record.callId) {
      try { await post('/api/grok/voice/end', {callId: record.callId}, { keepalive }); } catch {}
    }
  }

  async function start(agentId) {
    if (starting) return;
    starting = true;
    const token = ++generation;
    let record;
    let stream;
    let audio;
    publish('connecting', agentId);
    try {
      if (!navigator.mediaDevices?.getUserMedia || !('AudioWorkletNode' in window)) {
        throw new Error('This browser does not support microphone voice calls.');
      }
      audio = new AudioContext({sampleRate: 24000});
      void audio.resume().catch(() => {});
      stream = await navigator.mediaDevices.getUserMedia({audio: {
        channelCount: 1, echoCancellation: true, noiseSuppression: true, autoGainControl: true,
      }});
      if (token !== generation) {
        stream.getTracks().forEach((track) => track.stop());
        await audio.close();
        return;
      }
      const setup = await post('/api/grok/voice/session', {agent: agentId});
      record = {
        agentId, callId: setup.callId, credential: setup.credential, session: setup.session,
        tools: new Set(setup.session.tools.map((tool) => tool.name)), toolCalls: new Set(),
        stream, socket: null, audio, sources: new Set(), playbackAt: 0,
        responseActive: false, responseWanted: false, pendingToolCalls: 0, closed: false,
      };
      active = record;
      if (token !== generation) throw new Error('Voice call was cancelled.');
      if (Number(record.credential.expiresAtUnixSeconds) <= Date.now() / 1000 + 5) {
        throw new Error('Grok voice credentials expired. Try again.');
      }
      const url = new URL(record.credential.websocketUrl);
      if (url.protocol !== 'wss:' || url.hostname !== 'api.x.ai') throw new Error('Grok returned an unsupported voice endpoint.');
      if (record.credential.model) url.searchParams.set('model', record.credential.model);
      const configured = new Promise((resolve, reject) => {
        let configuredSession = false;
        let settled = false;
        let queue = Promise.resolve();
        const settleResolve = () => {
          if (settled) return;
          settled = true;
          clearTimeout(timeout);
          resolve();
        };
        const settleReject = (err) => {
          if (settled) return;
          settled = true;
          clearTimeout(timeout);
          reject(err);
        };
        const timeout = setTimeout(() => settleReject(new Error('Grok voice did not finish connecting.')), 15000);
        record.socket = new WebSocket(url.toString(), [`xai-client-secret.${record.credential.clientSecret}`]);
        record.socket.addEventListener('open', () => {
          configure(record);
          record.credential.clientSecret = '';
        }, {once: true});
        record.socket.addEventListener('message', ({data}) => {
          queue = queue.then(async () => {
            if (record.closed) return;
            const event = JSON.parse(data);
            await handleEvent(record, event);
            if (event.type === 'session.updated') {
              configuredSession = true;
              settleResolve();
            }
          }).catch(() => {
            if (configuredSession) {
              if (active === record) active = null;
              void closeRecord(record);
              publish('error', agentId, 'Grok voice could not continue. Start a new call to reconnect.');
            } else {
              settleReject(new Error('Grok voice could not configure its audio session.'));
            }
          });
        });
        record.socket.addEventListener('error', () => {
          settleReject(new Error('Grok voice could not connect. Check Nuncio sign-in and try again.'));
        }, {once: true});
        record.socket.addEventListener('close', () => {
          if (!configuredSession) {
            settleReject(new Error('Grok voice disconnected before connecting.'));
          }
          if (!record.closed && token === generation) {
            void stop();
            publish('error', agentId, 'Grok voice disconnected. Start a new call to reconnect.');
          }
        }, {once: true});
      });
      await configured;
      if (token !== generation) throw new Error('Voice call was cancelled.');
    } catch (error) {
      if (record) {
        if (active === record) active = null;
        await closeRecord(record);
      } else stream?.getTracks().forEach((track) => track.stop());
      if (!record) await audio?.close().catch(() => {});
      if (token === generation) publish('error', agentId, error.message || 'Grok voice could not start.');
    } finally {
      starting = false;
    }
  }

  async function stop({ keepalive = false } = {}) {
    generation++;
    const record = active;
    active = null;
    if (record) await closeRecord(record, true, { keepalive });
    if (status !== 'error') publish('idle', null);
  }

  async function toggle(agentId) {
    if (starting) return;
    if (active?.agentId === agentId) return stop();
    if (active) await stop();
    await start(agentId);
  }

  async function stopIfOtherAgent(agentId) {
    if (statusAgent && statusAgent !== agentId && (active || starting)) await stop();
  }

  window.grokVoice = {
    toggle,
    stop,
    stopIfOtherAgent,
    statusFor(agentId) {
      return statusAgent === agentId ? {status, error: statusError} : {status: 'idle', error: ''};
    },
    get starting() { return starting; },
  };
  window.addEventListener('pagehide', () => { void stop({ keepalive: true }); });
})();
