import { startFileSystem } from './wasi/index.js';
import { asset, request } from './wasi/resources.js';
import { attachWindow, canvasSize } from './window/host.js';
import { createAudio } from './audio/index.js';
import { chooseDisplay } from './gpu/index.js';

const params = new URLSearchParams(location.search);
const scale = Number(params.get('scale'));
const renderScale = scale >= 0.5 && scale <= 1 ? scale : 1;
const multiplayer = params.has('online');
const canvas = document.querySelector('#game');
const loading = document.querySelector('#loading');
const status = document.querySelector('#status');
const progress = document.querySelector('progress');
const reload = document.querySelector('#reload');
reload.addEventListener('click', () => location.reload());

function download(file) {
  const link = document.createElement('a');
  const url = URL.createObjectURL(file);
  link.href = url;
  link.download = file.name;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function showProgress({ loaded, size }) {
  if (loaded === size) {
    progress.removeAttribute('value');
    status.textContent = 'Preparing Horizon…';
  } else {
    progress.max = size;
    progress.value = loaded;
    status.textContent = `Loading resources · ${Math.floor(loaded / 1048576)} / ${Math.ceil(size / 1048576)} MiB`;
  }
}

async function launchArgs({ width, height }) {
  const args = ['horizon-client', '--resources', '/resources', '--game-dir', '/game',
    '--width', String(width), '--height', String(height)];
  if (multiplayer) {
    const session = await request('./session').catch(() => null);
    if (!session) {
      location.replace('/');
      return null;
    }
    const { name, error } = await session.json();
    if (!name) {
      location.replace('/?error=' + encodeURIComponent(error || 'expired'));
      return null;
    }
    // The title screen owns server selection, just as on desktop. Only the
    // public player name crosses into WASM. The bridge holds the session.
    args.push('--name', name);
    return args;
  }
  args.push('--developer-single-player');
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
  if (!globalThis.crossOriginIsolated) throw new Error('This page requires cross-origin isolation. Use tools/browser.py to serve it.');
  if (!globalThis.SharedArrayBuffer) throw new Error('Horizon needs shared memory (SharedArrayBuffer) for game workers.');
  if (!WebAssembly.Suspending || !WebAssembly.promising) {
    throw new Error('Horizon needs WebAssembly JSPI. Update your browser or operating system.');
  }
  const size = canvasSize(canvas, renderScale);
  const args = await launchArgs(size);
  if (!args) return;
  const mode = canvas.transferControlToOffscreen ? params.get('display') : 'copy';
  const display = await chooseDisplay(mode, size);
  if (!display) {
    throw new Error('WebGPU is unavailable. Check that your browser supports WebGPU and hardware acceleration is enabled.');
  }
  const { copy, powerPreference } = display;
  const context = copy ? canvas.getContext('2d', { alpha: false }) : null;
  if (copy && !context) throw new Error('Horizon could not open a canvas for frame copies.');
  const memory = new WebAssembly.Memory({ initial: 4096, maximum: 65536, shared: true });
  const ids = new Int32Array(new SharedArrayBuffer(4));
  // Horizon sizes several pools from this count. Up to three terrain jobs
  // leave headroom for the renderer, simulation, mixer and browser compositor.
  const cores = Math.min(4, Math.max(2, Math.floor((navigator.hardwareConcurrency || 4) / 2)));
  const env = {
    HOME: '/game', HORIZON_HOME: '/game', XDG_DATA_HOME: '/game', XDG_CONFIG_HOME: '/game',
    HORIZON_INSTANCE_ID: String(crypto.getRandomValues(new Uint32Array(1))[0] || 1),
    // WebGPU emulates multi-draw with a JS call per section. Let the renderer
    // group terrain by buffer page on devices that support its compute pass.
    HORIZON_FLAT_DRAWS: '1',
    HORIZON_SUBMIT_THREAD: '0', HORIZON_WORKER_THREADS: String(cores), HORIZON_NO_DATA_FILE: '1',
  };
  const workers = new Set();
  const idle = [];
  const lifetime = new AbortController();
  const { signal } = lifetime;
  let root, detach, fs, url, module;
  const audio = await createAudio();
  const opening = startFileSystem({
    memory, multiplayer, signal, onError: stop,
    onDownload: download, onProgress: showProgress,
  });
  async function stop(error) {
    if (signal.aborted) return;
    lifetime.abort();
    detach?.();
    for (const worker of workers) worker.terminate();
    workers.clear();
    idle.length = 0;
    if (url) URL.revokeObjectURL(url);
    const [storage, sound] = await Promise.allSettled([
      opening.then(files => files.close()), audio.close(),
    ]);
    finish(error ?? storage.reason ?? sound.reason);
  }
  function createWorker(name) {
    const worker = new Worker(url, { type: 'module', name });
    workers.add(worker);
    const failed = e => stop(new Error(e.message || 'A game worker stopped'));
    worker.addEventListener('error', failed);
    worker.addEventListener('messageerror', failed);
    worker.onmessage = ({ data }) => {
      if (signal.aborted || data.horizonWindow) return;
      if (data.pixels) {
        const { pixels, width, stride } = data;
        let error;
        try {
          // Clip the WebGPU row padding to this frame's actual width.
          const image = new ImageData(pixels, stride);
          if (canvas.width !== width) canvas.width = width;
          if (canvas.height !== image.height) canvas.height = image.height;
          context.putImageData(image, 0, 0);
        } catch (cause) {
          // Unblock presentation so the game can finish saving before exit.
          error = cause?.message || 'Canvas presentation failed';
        }
        worker.postMessage({ recycle: pixels, error }, [pixels.buffer]);
      } else if (data.spawn) {
        // Rust already has a thread ID. A failed dispatch would strand its join.
        try {
          spawn(data.spawn);
        } catch (error) {
          stop(error);
        }
      } else if (data.gpuRelease !== undefined) root.postMessage(data);
      else if (data.frame) {
        loading.hidden = true;
        canvas.focus({ preventScroll: true });
      } else if (data.error) stop(new Error(data.error));
      else if (data.exit !== undefined) stop(data.exit ? new Error(`Horizon exited with code ${data.exit}`) : null);
      else if (data.done) {
        if (worker === root) return stop();
        // Startup creates bursts of short Rust threads. Keep a few workers
        // warm without limiting how many threads can run or join at once.
        if (idle.length < 2 * cores) idle.push(worker);
        else {
          worker.terminate();
          workers.delete(worker);
        }
      }
    };
    return worker;
  }
  function spawn({ canvas: surface, tid, arg }) {
    if (signal.aborted) return;
    // Only the worker is reused. Each thread gets a fresh WASI connection
    // and WebAssembly instance, including its own stack and globals.
    const worker = idle.pop() ?? createWorker(surface ? 'Horizon' : `Horizon worker ${tid}`);
    const connection = fs.connect();
    // Only the initial thread builds the index in shared WASM memory.
    const index = surface ? fs.index : undefined;
    const transfers = [connection.port];
    if (index) transfers.push(index.buffer);
    if (surface && !copy) transfers.push(surface);
    worker.postMessage({ module, memory, ids, connection, pack: fs.pack, index, canvas: surface,
      powerPreference, args, env, shared: audio.shared, tid, arg }, transfers);
    return worker;
  }
  try {
    const [compiled, files, script] = await Promise.all([
      WebAssembly.compileStreaming(asset('./horizon.wasm')), opening,
      request('./game-worker.js').then(r => r.blob()),
    ]);
    if (signal.aborted) return;
    module = compiled;
    fs = files;
    url = URL.createObjectURL(script);
    if (!progress.hasAttribute('value')) status.textContent = 'Starting the game…';
    const { width, height } = canvasSize(canvas, renderScale);
    canvas.width = width;
    canvas.height = height;
    root = spawn({ canvas: copy ? { width, height, copy } : canvas.transferControlToOffscreen() });
    detach = attachWindow(canvas, root, renderScale);
    // Singleplayer still works without the host from the first visible frame.
    await fs.preload();
    if (!signal.aborted) root.postMessage({ prepared: true });
  } catch (error) {
    await stop(error);
  }
}

function finish(error) {
  if (!error && (multiplayer || params.has('offline'))) {
    location.replace('/');
    return;
  }
  if (error) console.error(error);
  loading.hidden = false;
  progress.hidden = true;
  reload.hidden = false;
  status.textContent = error ? error.message.split('\n')[0] : 'Game closed';
}

start().catch(finish);
