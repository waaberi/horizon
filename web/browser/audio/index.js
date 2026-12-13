import { StereoRing } from './ring.js';

// Web Audio owns the system device and chooses its rate. The Rust mixer uses
// that exact rate, including for pitched sounds and Ogg music.
export async function createAudio() {
  let context;
  try {
    context = new AudioContext({ latencyHint: 'interactive' });
    await context.audioWorklet.addModule(new URL('./processor.js', import.meta.url));
    const ring = new StereoRing();
    const shared = { buffer: ring.buffer, rate: context.sampleRate };
    const output = new AudioWorkletNode(context, 'horizon-stereo', {
      numberOfInputs: 0, numberOfOutputs: 1, outputChannelCount: [2],
      processorOptions: shared,
    });
    output.onprocessorerror = event => {
      ring.close();
      console.error('Horizon audio worklet stopped', event);
    };
    output.connect(context.destination);
    return {
      shared,
      get suspended() { return context.state !== 'running'; },
      resume() {
        if (context.state !== 'running' && context.state !== 'closed') return context.resume();
      },
      async close() {
        ring.close();
        output.disconnect();
        if (context.state !== 'closed') await context.close();
      },
    };
  } catch (error) {
    await context?.close().catch(() => {});
    console.warn('Horizon could not open browser audio', error);
    return { shared: null, resume() {}, close() {} };
  }
}

// Imported in every WASI worker. Only the mixer thread calls audio_write.
export function audioImports({ memory, shared }) {
  const ring = shared && new StereoRing(shared.buffer);
  return {
    horizon_audio: {
      audio_rate: () => shared?.rate ?? 0,
      audio_write: (ptr, count) =>
        ring ? ring.write(new Float32Array(memory.buffer, ptr >>> 0, count)) : -1,
    },
  };
}
