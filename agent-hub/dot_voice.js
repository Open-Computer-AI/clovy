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
    window.dispatchEvent(new CustomEvent('dotvoicechange', {detail: {status, agentId, error}}));
  }

  async function post(path, body) {
    const response = await fetch(path, {
      method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify(body),
    });
    const result = await response.json();
    if (!response.ok) throw new Error(result.error || 'Dot voice could not complete the request.');
    return result;
  }

  function waitForICE(peer, timeout = 12000) {
    if (peer.iceGatheringState === 'complete') return Promise.resolve();
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('WebRTC network setup timed out.')), timeout);
      const changed = () => {
        if (peer.iceGatheringState === 'complete') {
          clearTimeout(timer);
          peer.removeEventListener('icegatheringstatechange', changed);
          resolve();
        }
      };
      peer.addEventListener('icegatheringstatechange', changed);
      changed();
    });
  }

  function closeMedia(record) {
    if (record.closed) return;
    record.closed = true;
    record.peer?.close();
    for (const track of record.stream?.getTracks() || []) track.stop();
    if (record.audio) {
      record.audio.pause();
      record.audio.srcObject = null;
      record.audio.remove();
    }
  }

  async function finish(record, report = true) {
    if (!record || record.closing) return;
    record.closing = true;
    let failure = '';
    if (record.callId) {
      try { await post('/api/dot/voice/end', {agent: record.agentId, callId: record.callId}); }
      catch (error) { failure = error.message; }
    }
    closeMedia(record);
    if (active === record) active = null;
    if (report) publish(failure ? 'error' : 'idle', record.agentId, failure);
  }

  async function start(agentId) {
    const current = ++generation;
    const record = {agentId, stream: null, peer: null, audio: null, callId: '', closed: false, closing: false};
    starting = true;
    publish('connecting', agentId);
    try {
      record.stream = await navigator.mediaDevices.getUserMedia({
        audio: {echoCancellation: true, noiseSuppression: true, autoGainControl: true}, video: false,
      });
      if (current !== generation) throw new Error('Dot voice was canceled.');
      record.peer = new RTCPeerConnection();
      for (const track of record.stream.getAudioTracks()) record.peer.addTrack(track, record.stream);
      record.peer.createDataChannel('oai-events');
      record.audio = new Audio();
      record.audio.autoplay = true;
      record.audio.playsInline = true;
      record.audio.hidden = true;
      document.body.append(record.audio);
      record.audio.onplaying = () => { if (!record.closed) publish('speaking', agentId); };
      record.audio.onpause = () => { if (!record.closed && active === record) publish('listening', agentId); };
      record.peer.ontrack = event => {
        record.audio.srcObject = event.streams[0] || new MediaStream([event.track]);
        void record.audio.play().catch(() => publish('error', agentId, 'Allow audio playback in this tab, then start the call again.'));
      };
      record.peer.onconnectionstatechange = () => {
        if (record.peer.connectionState === 'failed' && !record.closed) {
          void finish(record, true);
        }
      };
      const offer = await record.peer.createOffer();
      await record.peer.setLocalDescription(offer);
      await waitForICE(record.peer);
      const result = await post('/api/dot/voice/start', {agent: agentId, offer: record.peer.localDescription.sdp});
      record.callId = result.callId;
      if (typeof result.answer !== 'string' || !result.answer.startsWith('v=0')
          || typeof record.callId !== 'string' || !/^[A-Za-z0-9_-]{24,64}$/.test(record.callId)) {
        throw new Error('Dot returned an invalid voice answer.');
      }
      if (current !== generation) throw new Error('Dot voice was canceled.');
      await record.peer.setRemoteDescription({type: 'answer', sdp: result.answer});
      await post('/api/dot/voice/attach', {agent: agentId, callId: record.callId});
      if (current !== generation) throw new Error('Dot voice was canceled.');
      active = record;
      publish('listening', agentId);
    } catch (error) {
      if (record.callId) {
        try { await post('/api/dot/voice/end', {agent: agentId, callId: record.callId}); } catch {}
      }
      closeMedia(record);
      publish('error', agentId, error.message || 'Dot voice could not start.');
    } finally {
      starting = false;
    }
  }

  async function toggle(agentId) {
    if (starting) return;
    if (active) {
      if (active.agentId === agentId) return finish(active);
      await finish(active, false);
    }
    await start(agentId);
  }

  function statusFor(agentId) {
    return statusAgent === agentId ? {status, error: statusError} : {status: 'idle', error: ''};
  }

  window.dotVoice = {toggle, stop: () => finish(active), statusFor};
})();
