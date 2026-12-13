// One WASI mixer produces interleaved stereo. The worklet consumes a quantum
// at a time without blocking. Both positions count frames and wrap at 2^32.
const READ = 0, WRITE = 1, CLOSED = 2;
const FRAMES = 2048;
const HEADER = 3 * Int32Array.BYTES_PER_ELEMENT;

export class StereoRing {
  constructor(buffer = new SharedArrayBuffer(HEADER + FRAMES * 2 * Float32Array.BYTES_PER_ELEMENT)) {
    this.buffer = buffer;
    this.state = new Int32Array(buffer, 0, 3);
    this.samples = new Float32Array(buffer, HEADER);
  }

  close() {
    Atomics.store(this.state, CLOSED, 1);
    Atomics.notify(this.state, READ);
  }

  // Called only on the dedicated mixer worker. A bounded wait lets the
  // producer shut down even if autoplay policy has suspended the context.
  write(samples) {
    const frames = samples.length / 2;
    if (!Number.isInteger(frames) || frames > FRAMES || Atomics.load(this.state, CLOSED)) return -1;
    const write = Atomics.load(this.state, WRITE);
    const read = Atomics.load(this.state, READ);
    if (((write - read) >>> 0) + frames > FRAMES) {
      Atomics.wait(this.state, READ, read, 50);
      return 0;
    }
    const pos = (write & (FRAMES - 1)) * 2;
    const room = this.samples.length - pos;
    if (room >= samples.length) this.samples.set(samples, pos);
    else {
      this.samples.set(samples.subarray(0, room), pos);
      this.samples.set(samples.subarray(room));
    }
    Atomics.store(this.state, WRITE, write + frames);
    return 1;
  }

  // AudioWorklet output starts silent. Leave any underrun zero-filled,
  // so the next quantum continues from the first sample that arrives.
  read(left, right) {
    if (Atomics.load(this.state, CLOSED)) return false;
    const read = Atomics.load(this.state, READ);
    const available = (Atomics.load(this.state, WRITE) - read) >>> 0;
    const frames = Math.min(available, left.length);
    for (let i = 0; i < frames; ++i) {
      const pos = ((read + i) & (FRAMES - 1)) * 2;
      left[i] = this.samples[pos];
      right[i] = this.samples[pos + 1];
    }
    if (frames > 0) {
      Atomics.store(this.state, READ, read + frames);
      Atomics.notify(this.state, READ, 1);
    }
    return true;
  }
}
