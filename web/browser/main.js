import { startFileSystem } from './wasi/index.js';
import { attachWindow, canvasSize } from './window/host.js';
import { createAudio } from './audio/index.js';
import { requestAdapter } from './gpu/index.js';

const canvas = document.querySelector('#game');
const loading = document.querySelector('#loading');
const status = document.querySelector('#status');
const progress = document.querySelector('progress');
const reload = document.querySelector('#reload');
const sound = document.querySelector('#sound');
reload.addEventListener('click', () => location.reload());

function download(file) {
  const link = document.createElement('a');
  const url = URL.createObjectURL(file);
  link.href = url;
  link.download = file.name;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

async function request(url) {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`${url} failed with HTTP ${response.status}`);
  return response;
}

async function resources() {
  const manifest = await (await request('./resources.json')).json();
  const size = manifest.reduce((sum, [, length]) => sum + length, 0);
  const bytes = new Uint8Array(new SharedArrayBuffer(size));
  const reader = (await request('./resources.bin')).body.getReader();
  let offset = 0;
  progress.max = size;
  while (true) {
    const { value, done } = await reader.read();
    if (done) break;
    bytes.set(value, offset);
    offset += value.byteLength;
    const mib = Math.floor(offset / 1048576);
    if (Math.floor(progress.value / 1048576) !== mib) {
      progress.value = offset;
      status.textContent = `Loading resources · ${mib} / ${Math.ceil(size / 1048576)} MiB`;
    }
  }
  if (offset !== size) throw new Error('Incomplete resources. Rebuild the local asset pack.');
  offset = 0;
  const assets = new Map();
  for (const [path, length] of manifest) {
    assets.set(path, bytes.subarray(offset, offset + length));
    offset += length;
  }
  progress.removeAttribute('value');
  status.textContent = 'Preparing Horizon…';
  return assets;
}

function launchArgs({ width, height }) {
  const args = ['horizon-client', '--developer-single-player', '--resources', '/resources', '--game-dir', '/game',
    '--width', String(width), '--height', String(height)];
  const params = new URLSearchParams(location.search);
  const world = params.get('world');
  if (world) {
    if (!/^[\p{L}\p{N} _-]{1,64}$/u.test(world)) throw new Error('Invalid world name');
    args.push('--world', world);
    if (params.has('creative')) args.push('--creative');
    if (/^-?\d{1,18}$/.test(params.get('seed'))) args.push('--seed', params.get('seed'));
  }
  return args;
}

async function start() {
  if (!crossOriginIsolated) throw new Error('This page requires cross-origin isolation. Use tools/browser.py to serve it.');
  if (!WebAssembly.Suspending || !WebAssembly.promising) throw new Error('This browser needs WebAssembly JSPI. Try a current Chromium build.');
  const mode = new URLSearchParams(location.search).get('display');
  const copy = mode === 'copy' || (mode !== 'direct' && navigator.platform.startsWith('Linux'));
  if (!await requestAdapter(copy)) {
    throw new Error('WebGPU is unavailable. Check hardware acceleration and Vulkan in chrome://gpu, then restart the browser.');
  }
  const memory = new WebAssembly.Memory({ initial: 4096, maximum: 65536, shared: true });
  const ids = new Int32Array(new SharedArrayBuffer(4));
  const args = launchArgs(canvasSize(canvas));
  // Horizon sizes several pools from this count. Up to three terrain jobs
  // leave headroom for the renderer, simulation, mixer and browser compositor.
  const cores = Math.min(4, Math.max(2, Math.floor((navigator.hardwareConcurrency || 4) / 2)));
  const env = {
    HOME: '/game', HORIZON_HOME: '/game', XDG_DATA_HOME: '/game', XDG_CONFIG_HOME: '/game',
    HORIZON_INSTANCE_ID: String(crypto.getRandomValues(new Uint32Array(1))[0] || 1),
    HORIZON_SUBMIT_THREAD: '0', HORIZON_WORKER_THREADS: String(cores), HORIZON_NO_DATA_FILE: '1',
  };
  const workers = new Set();
  let root, detach, stopped = false;
  let fs, url;
  const input = new AbortController();
  const audio = await createAudio();
  if (audio.shared && audio.suspended) {
    const enableAudio = async () => {
      await audio.resume();
      sound.hidden = true;
      input.abort();
    };
    sound.hidden = false;
    for (const type of ['pointerdown', 'keydown', 'click']) {
      window.addEventListener(type, enableAudio, { signal: input.signal, capture: true });
    }
    if (navigator.userActivation.hasBeenActive) enableAudio();
  } else if (!audio.shared) {
    sound.textContent = 'Audio unavailable';
    sound.disabled = true;
    sound.hidden = false;
  }
  let module;
  async function stop(error) {
    if (stopped) return;
    stopped = true;
    detach?.();
    input.abort();
    sound.hidden = true;
    for (const worker of workers) worker.terminate();
    if (url) URL.revokeObjectURL(url);
    try {
      await Promise.all([fs?.close(), audio.close()]);
    } catch (e) {
      error ??= e;
    }
    finish(error);
  }
  function spawn({ canvas: surface, tid, arg }) {
    if (stopped) return;
    const worker = new Worker(url, { type: 'module', name: surface ? 'Horizon' : `Horizon #${tid}` });
    workers.add(worker);
    worker.onerror = e => stop(new Error(e.message || 'A game worker stopped'));
    worker.onmessage = ({ data }) => {
      if (stopped || data.horizonWindow) return;
      if (data.pixels) {
        const { pixels, width, stride } = data;
        // The buffer includes WebGPU row padding. Clip it to this frame's
        // actual width, including while an older frame is finishing a resize.
        const image = new ImageData(pixels, stride);
        if (canvas.width !== width) canvas.width = width;
        if (canvas.height !== image.height) canvas.height = image.height;
        canvas.getContext('2d', { alpha: false, willReadFrequently: true }).putImageData(image, 0, 0);
        worker.postMessage({ recycle: pixels }, [pixels.buffer]);
      } else if (data.spawn) spawn(data.spawn);
      else if (data.gpuRelease !== undefined) root.postMessage(data);
      else if (data.frame) {
        loading.hidden = true;
        canvas.focus({ preventScroll: true });
      } else if (data.error) stop(new Error(data.error));
      else if (data.exit !== undefined) stop(data.exit ? new Error(`Horizon exited with code ${data.exit}`) : null);
      else if (data.done) {
        if (worker === root) return stop();
        worker.terminate();
        workers.delete(worker);
      }
    };
    const port = fs.connect();
    worker.postMessage({ module, memory, ids, port, canvas: surface, args, env, shared: audio.shared, tid, arg },
      surface && !copy ? [port, surface] : [port]);
    return worker;
  }
  try {
    const [compiled, assets, script] = await Promise.all([
      WebAssembly.compileStreaming(request('./horizon.wasm')), resources(),
      request('./game-worker.js').then(r => r.blob()),
    ]);
    module = compiled;
    fs = await startFileSystem({ memory, assets, onError: stop, onDownload: download });
    url = URL.createObjectURL(script);
    status.textContent = 'Starting the game…';
    const { width, height } = canvasSize(canvas);
    canvas.width = width;
    canvas.height = height;
    root = spawn({ canvas: copy ? { width, height, copy } : canvas.transferControlToOffscreen() });
    detach = attachWindow(canvas, root);
  } catch (error) {
    await stop(error);
  }
}

function finish(error) {
  if (error) console.error(error);
  loading.hidden = false;
  progress.hidden = true;
  reload.hidden = false;
  status.textContent = error ? error.message.split('\n')[0] : 'Game closed';
}

start().catch(finish);
