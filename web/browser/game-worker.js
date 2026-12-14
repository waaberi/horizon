// One WASI instance per Rust thread. All of them see the same linear memory,
// descriptor table and mixer. Only the renderer owns the WebGPU device.
import { createWasi, describeError, WasiExit } from './wasi/index.js';
import { windowImports } from './window/host.js';
import { audioImports } from './audio/index.js';
import { createGpu } from './gpu/index.js';

const prepared = Promise.withResolvers();

async function run({ module, memory, ids, connection, pack, index, canvas, powerPreference, args, env, shared, tid, arg }) {
  Error.stackTraceLimit = 48;
  const wasi = createWasi({
    memory, connection, pack, index, args, env,
    spawn(arg) {
      const tid = Atomics.add(ids, 0, 1) + 2;
      postMessage({ spawn: { tid, arg } });
      return tid;
    },
    stdout: line => console.log(line),
    stderr: line => console.info(line),
  });
  const displayed = [];
  function display(pixels, width, stride) {
    return new Promise(resolve => {
      displayed.push(resolve);
      // Chromium serializes ImageData's pixels even with its buffer in the
      // transfer list. Transfer the typed array itself in both directions.
      postMessage({ pixels, width, stride }, [pixels.buffer]);
    });
  }
  // The browser owns one device for the lifetime of this game. Let winit
  // finish the world's closing save before reporting a failed renderer.
  const shutdown = canvas && new AbortController();
  const fail = error => shutdown.abort(error);
  const gpu = await createGpu({
    memory, canvas, powerPreference, fail, release: id => postMessage({ gpuRelease: id }),
    display: canvas?.copy ? display : undefined,
  });
  const pageReady = canvas && prepared.promise;
  const window = windowImports({
    memory, canvas, repaintOverdue: gpu.repaintOverdue, pageReady, signal: shutdown?.signal,
  });
  if (canvas) {
    addEventListener('message', ({ data }) => {
      if (data.gpuRelease !== undefined) gpu.horizon_gpu.release(data.gpuRelease);
      if (data.recycle) displayed.shift()(data.recycle);
    });
    const present = gpu.horizon_gpu.present;
    let previous;
    gpu.horizon_gpu.present = new WebAssembly.Suspending(async () => {
      // FIFO on native limits the queue depth. requestAnimationFrame alone
      // doesn't, especially when the GPU is slower than the monitor.
      const current = present(window.vsync).catch(fail);
      await (previous ?? current);
      if (!previous) {
        // The window can finish building the renderer behind the loading
        // page. A direct world launch also waits for these files in Rust.
        pageReady.then(() => postMessage({ frame: true }));
      }
      previous = current;
    });
  }
  const instance = await WebAssembly.instantiate(module, {
    ...wasi, ...gpu, ...audioImports({ memory, shared }),
    env: { memory }, horizon_window: window,
  });
  if (canvas) {
    await WebAssembly.promising(instance.exports._start)();
    shutdown.signal.throwIfAborted();
  } else {
    // Helper threads have only synchronous imports, including GPU releases.
    instance.exports.wasi_thread_start(tid, arg);
  }
}

self.onmessageerror = () => postMessage({ error: 'A game worker could not read its startup data' });
addEventListener('message', async ({ data }) => {
  if (data.prepared) return prepared.resolve();
  if (!data.module) return;
  try {
    await run(data);
    postMessage({ done: true });
  } catch (error) {
    if (error instanceof WasiExit) postMessage({ exit: error.code });
    else postMessage({ error: describeError(error) });
  } finally {
    data.connection.port.close();
  }
});
