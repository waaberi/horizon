import { StereoRing } from './ring.js';

class HorizonAudio extends AudioWorkletProcessor {
  constructor(options) {
    super();
    this.ring = new StereoRing(options.processorOptions.buffer);
  }
  process(_inputs, outputs) {
    return this.ring.read(outputs[0][0], outputs[0][1]);
  }
}

registerProcessor('horizon-stereo', HorizonAudio);
