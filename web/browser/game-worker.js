// One WASI instance per Rust thread. All of them see the same linear memory,
// descriptor table and mixer. Only the renderer owns the WebGPU device.
import { createWasi, WasiExit } from './wasi/index.js';
import { windowImports } from './window/host.js';
import { audioImports } from './audio/index.js';
import { createGpu } from './gpu/index.js';

async function run({ module, memory, ids, port, canvas, args, env, shared, tid, arg }) {
  Error.stackTraceLimit = 48;
  const wasi = createWasi({
    memory, port, args, env,
    spawn(arg) {
      const tid = Atomics.add(ids, 0, 1) + 2;
      postMessage({ spawn: { tid, arg } });
      return tid;
    },
    stdout: line => console.log(line),
    stderr: line => console.info(line),
  });
  const window = windowImports({ memory, canvas });
  const gpu = await createGpu({ memory, canvas, release: id => postMessage({ gpuRelease: id }) });
  if (canvas) {
    addEventListener('message', ({ data }) => {
      if (data.gpuRelease !== undefined) gpu.horizon_gpu.release(data.gpuRelease);
    });
    const present = gpu.horizon_gpu.present;
    let started = false;
    gpu.horizon_gpu.present = () => {
      present();
      if (!started) {
        started = true;
        postMessage({ frame: true });
      }
    };
  }
  const instance = await WebAssembly.instantiate(module, {
    ...wasi, ...gpu, ...audioImports({ memory, shared }),
    env: { memory }, horizon_window: window,
  });
  if (canvas) {
    await WebAssembly.promising(instance.exports._start)();
  } else {
    await WebAssembly.promising(instance.exports.wasi_thread_start)(tid, arg);
  }
}

addEventListener('message', async ({ data }) => {
  if (!data.module) return;
  try {
    await run(data);
    postMessage({ done: true });
  } catch (error) {
    if (error instanceof WasiExit) postMessage({ exit: error.code });
    else postMessage({ error: error.stack || String(error) });
  } finally {
    data.port.close();
  }
});
