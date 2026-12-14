// node tools/browser-tests/audio.mjs, with the browser build environment.
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { withBrowser } from './fixture.mjs';

const temp = mkdtempSync(join(tmpdir(), 'horizon-audio-'));
try {
  const guest = join(temp, 'audio.wasm');
  execFileSync(process.env.RUSTC || 'rustc', [
    '--edition=2024', '--target=wasm32-wasip1-threads', '-C', 'link-arg=--max-memory=4294967296',
    join(import.meta.dirname, 'audio.rs'), '-o', guest,
  ], {stdio:'inherit'});
  const files = new Map([
    ['/audio.wasm', ['application/wasm', readFileSync(guest)]],
    ['/producer.js', ['text/javascript', `
      import { audioImports } from '/audio/index.js';
      import { createWasi } from '/wasi/index.js';
      self.onmessage = async ({data:{module, shared}}) => {
        try {
          const memory = new WebAssembly.Memory({initial:64, maximum:65536, shared:true});
          const stdout = line => postMessage({rate:Number(line)});
          const wasi = createWasi({memory, port:new MessageChannel().port1, stdout});
          const imports = {env:{memory}, ...wasi, ...audioImports({memory, shared})};
          const instance = await WebAssembly.instantiate(module, imports);
          instance.exports._start();
        } catch(e) { postMessage({error:e.stack}); }
      };
    `]],
  ]);
  for (const file of ['index', 'processor', 'ring']) {
    const path = new URL(`../../web/browser/audio/${file}.js`, import.meta.url);
    files.set(`/audio/${file}.js`, ['text/javascript', readFileSync(path)]);
  }
  await withBrowser(files, page => page.evaluate(async () => {
    const { createAudio } = await import('/audio/index.js');
    const { StereoRing } = await import('/audio/ring.js');
    const module = await WebAssembly.compileStreaming(fetch('/audio.wasm'));
    // Worklet fetches bypass Playwright's request interception. Resolve
    // the real source through the same in-memory fixture as the worker.
    const script = async file => (await fetch(file)).text();
    const blob = text => URL.createObjectURL(new Blob([text], {type:'text/javascript'}));
    const dependency = blob(await script('/audio/ring.js'));
    const processor = blob((await script('/audio/processor.js')).replace('./ring.js', dependency));
    const addModule = Worklet.prototype.addModule;
    Worklet.prototype.addModule = function(url, options) {
      if (new URL(url, location.href).pathname !== '/audio/processor.js') throw Error('Unknown processor');
      return addModule.call(this, processor, options);
    };
    async function write(shared) {
      const worker = new Worker('/producer.js', {type:'module'});
      let timer;
      try {
        await new Promise((resolve, reject) => {
          timer = setTimeout(() => reject(Error('Audio producer stuck')), 5000);
          worker.onerror = e => reject(Error(e.message));
          worker.onmessage = ({data}) => {
            if (data.rate !== shared.rate) reject(Error(data.error || 'Unexpected sample rate'));
            else resolve();
          };
          worker.postMessage({module, shared});
        });
      } finally {
        clearTimeout(timer);
        worker.terminate();
      }
    }

    // Leave 512 unread frames on the first pass. The next write wraps
    // around, and the final quantum must be silent after the queue drains.
    const ring = new StereoRing();
    const shared = {buffer:ring.buffer, rate:48000};
    for (const [length, valid] of [[1024, 1024], [2176, 2048]]) {
      await write(shared);
      const offline = new OfflineAudioContext(2, length, shared.rate);
      await offline.audioWorklet.addModule('/audio/processor.js');
      const output = new AudioWorkletNode(offline, 'horizon-stereo', {
        numberOfInputs:0, outputChannelCount:[2], processorOptions:shared,
      });
      output.connect(offline.destination);
      const samples = await offline.startRendering();
      const left = samples.getChannelData(0), right = samples.getChannelData(1);
      for (let i = 0; i < length; ++i) {
        const expected = i < valid ? ((i % 512) + 1) / 1024 : 0;
        if (left[i] !== expected || right[i] !== -expected) throw Error(`Stereo frame mismatch at ${i}`);
      }
    }
    // A live consumer must wake the blocked producer. Chromium is muted.
    let context;
    window.AudioContext = class extends AudioContext {
      constructor(...args) { super(...args); context = this; }
    };
    const audio = await createAudio();
    try {
      if (!audio.shared) throw Error('Could not start Web Audio');
      await context.suspend();
      window.dispatchEvent(new KeyboardEvent('keydown'));
      await write(audio.shared);
      await write(audio.shared);
      const closed = new Promise(resolve => context.addEventListener('statechange', resolve, {once:true}));
      await context.close();
      await closed;
      if (new StereoRing(audio.shared.buffer).write(new Float32Array(2)) !== -1) {
        throw Error('Closed audio context still accepts samples');
      }
    } finally { await audio.close(); }
  }));
  console.log('Browser WASI stereo output, buffer wrap, underrun and live AudioWorklet passed');
} finally {
  rmSync(temp, {recursive:true, force:true});
}
