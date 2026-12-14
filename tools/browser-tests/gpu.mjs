// node tools/browser-tests/gpu.mjs [--hardware]
// Needs Rust wasm32-wasip1-threads and Playwright Chromium or CHROME_BINARY.
// All resources are served in process. No installed game files are read.
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { chromium } from 'playwright-core';

const root = resolve(import.meta.dirname, '../../web/browser');
const hardware = process.argv.includes('--hardware');
const target = 'wasm32-wasip1-threads';
const output = execFileSync('cargo', [
  'build', '--locked', '--manifest-path', join(root, 'gpu/Cargo.toml'),
  '--example', 'gpu', '--target', target, '--message-format=json-render-diagnostics',
], {
  encoding: 'utf8',
  env: {
    ...process.env,
    RUSTFLAGS: process.env.RUSTFLAGS || '-C link-arg=--max-memory=4294967296',
  },
});
const executable = output.trim().split('\n').map(line => JSON.parse(line))
  .find(item => item.target?.name === 'gpu' && item.executable).executable;
const files = new Map([
  ['/resources.json', ['application/json', '[]']],
  ['/', ['text/html', '<!doctype html><canvas width="64" height="64"></canvas>']],
  ['/test.wasm', ['application/wasm', readFileSync(executable)]],
  ['/test.js', ['text/javascript', `
    import { createGpu } from '/gpu/index.js';
    import { createWasi, WasiExit } from '/wasi/index.js';
    self.onmessage = async ({ data: { canvas, memory, port, powerPreference } }) => {
      try {
        const gpu = await createGpu({ canvas, memory, powerPreference });
        // Exercise presentation between repaints. The full-game test
        // covers the default, repaint-paced path.
        const present = gpu.horizon_gpu.present;
        gpu.horizon_gpu.present = () => present(false);
        const wasi = createWasi({ memory, port });
        const { instance } = await WebAssembly.instantiateStreaming(fetch('/test.wasm'), {
          env: { memory }, ...wasi, ...gpu,
        });
        await WebAssembly.promising(instance.exports._start)();
      } catch (e) {
        if (!(e instanceof WasiExit && e.code === 0)) return postMessage({ error: e.stack });
      }
      postMessage({ done: true });
    };
  `]],
]);
for (const name of ['gpu/index', 'wasi/index', 'wasi/worker', 'wasi/files', 'wasi/resources']) {
  files.set(`/${name}.js`, ['text/javascript', readFileSync(join(root, `${name}.js`))]);
}
const browser = await chromium.launch({
  executablePath: process.env.CHROME_BINARY,
  args: hardware ? ['--enable-gpu', '--enable-features=Vulkan'] :
    ['--enable-unsafe-webgpu', '--enable-features=Vulkan', '--use-angle=swiftshader', '--use-vulkan=swiftshader'],
});
try {
  const context = await browser.newContext();
  await context.route('**/*', route => {
    const file = files.get(new URL(route.request().url()).pathname);
    if (!file) return route.abort();
    return route.fulfill({
      contentType: file[0], body: file[1],
      headers: {
        'Cross-Origin-Opener-Policy': 'same-origin',
        'Cross-Origin-Embedder-Policy': 'require-corp',
      },
    });
  });
  const page = await context.newPage();
  page.on('console', m => console.log(m.text()));
  await page.goto('https://localhost/');
  await page.evaluate(async hardware => {
    const { chooseDisplay } = await import('/gpu/index.js');
    const canvas = document.querySelector('canvas');
    const display = await chooseDisplay(null, canvas);
    if (!display || display.copy) throw Error('Expected a working direct WebGPU canvas');
    if (navigator.platform.startsWith('Linux')) {
      // A usable adapter may still produce black when the compositor imports
      // its texture. Leave the actual game canvas available for the CPU path.
      const proto = OffscreenCanvasRenderingContext2D.prototype;
      const read = proto.getImageData;
      try {
        proto.getImageData = () => new ImageData(1, 1);
        const fallback = await chooseDisplay(null, canvas);
        if (!fallback?.copy) throw Error('Blank WebGPU canvas did not select the copy path');
      } finally {
        proto.getImageData = read;
      }
    }
    const { startFileSystem } = await import('/wasi/index.js');
    const memory = new WebAssembly.Memory({ initial: 512, maximum: 65536, shared: true });
    const fs = await startFileSystem({ memory, database: 'gpu-fixture' });
    const worker = new Worker('/test.js', { type: 'module' });
    try {
      if (hardware) {
        const adapter = await navigator.gpu.requestAdapter({ powerPreference: display.powerPreference });
        if (!adapter || adapter.info.isFallbackAdapter) throw Error('Hardware WebGPU unavailable');
      }
      const offscreen = canvas.transferControlToOffscreen();
      await new Promise((resolve, reject) => {
        worker.onmessage = ({ data }) => data.error ? reject(Error(data.error)) : resolve();
        worker.onerror = event => reject(Error(event.message));
        const port = fs.connect();
        worker.postMessage({ canvas: offscreen, port, memory, powerPreference: display.powerPreference }, [offscreen, port]);
        setTimeout(() => reject(Error('WebGPU test timed out')), 30000);
      });

      // The worker already verified the GPU readback. Check that presentation
      // also reached the page, including the color channels of a BGRA surface.
      const ctx = new OffscreenCanvas(64, 64).getContext('2d', { willReadFrequently: true });
      let rgba;
      for (let i = 0; i < 30; i++) {
        await new Promise(requestAnimationFrame);
        ctx.drawImage(canvas, 0, 0);
        rgba = ctx.getImageData(0, 0, 64, 64).data;
        if (rgba[4 * (32 * 64 + 32)]) break;
      }
      for (let y = 0; y < 64; y++) for (let x = 0; x < 64; x++) {
        const i = 4 * (y * 64 + x);
        const colored = x >= 16 && x < 56 && y >= 16 && y < 56;
        const expected = colored ? [16, 32, 240, 255] : [0, 0, 0, 255];
        if (!expected.every((value, channel) => rgba[i + channel] === value)) {
          throw Error(`Unexpected pixel at ${x},${y}: ${rgba.slice(i, i + 4)}`);
        }
      }
    } finally {
      worker.terminate();
      await fs.close();
    }
  }, hardware);
  console.log('Horizon HUD rendering, GPU readback and canvas presentation passed');
} finally {
  await browser.close();
}
