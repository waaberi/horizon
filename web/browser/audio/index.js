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
    const lifetime = new AbortController();
    const { signal } = lifetime;
    const close = async () => {
      if (signal.aborted) return;
      lifetime.abort();
      ring.close();
      output.disconnect();
      if (context.state !== 'closed') await context.close();
    };
    output.onprocessorerror = event => {
      console.error('Horizon audio worklet stopped', event);
      close().catch(error => console.warn('Horizon could not close browser audio', error));
    };
    context.addEventListener('statechange', () => {
      if (context.state === 'closed') close();
    }, { signal });
    output.connect(context.destination);
    // Autoplay may suspend a new context until the first real input. Do
    // not wait for that permission or consume the player's first action.
    const resume = () => {
      if (context.state !== 'running' && context.state !== 'closed') {
        context.resume().catch(() => {}); // Retry on the next gesture.
      }
    };
    for (const type of ['pointerdown', 'keydown', 'click']) {
      window.addEventListener(type, resume, { signal, capture: true });
    }
    resume();
    return { shared, close };
  } catch (error) {
    await context?.close().catch(() => {});
    console.warn('Horizon could not open browser audio', error);
    return { shared: null, close() {} };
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
