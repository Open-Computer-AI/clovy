'use strict';

class GrokVoiceCapture extends AudioWorkletProcessor {
  constructor() {
    super();
    this.packet = new Int16Array(480);
    this.offset = 0;
  }

  process(inputs) {
    const channels = inputs[0];
    if (!channels?.length) return true;
    const frames = channels[0].length;
    for (let frame = 0; frame < frames; frame++) {
      let sample = 0;
      for (const channel of channels) sample += channel[frame] || 0;
      sample /= channels.length;
      const clipped = Math.max(-1, Math.min(1, sample));
      this.packet[this.offset++] = clipped < 0 ? clipped * 32768 : clipped * 32767;
      if (this.offset === this.packet.length) {
        const packet = this.packet;
        this.packet = new Int16Array(480);
        this.offset = 0;
        this.port.postMessage(packet.buffer, [packet.buffer]);
      }
    }
    return true;
  }
}

registerProcessor('grok-voice-capture', GrokVoiceCapture);
