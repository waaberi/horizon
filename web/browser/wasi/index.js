// Each game thread receives a port to the same filesystem worker.
export async function startFileSystem({
  memory, multiplayer = false, database = 'horizon-local', signal: launch,
  onError = console.error, onDownload, onProgress,
}) {
  launch?.throwIfAborted();
  const worker = new Worker(new URL('./worker.js', import.meta.url), { type: 'module' });
  const pending = new Map();
  const lifetime = new AbortController();
  const { signal } = lifetime;
  function warnBeforeLeaving(event) { event.preventDefault(); }
  let sequence = 0;
  function terminate(error) {
    if (signal.aborted) return;
    lifetime.abort(error);
    worker.terminate();
    for (const { reject } of pending.values()) reject(error);
    pending.clear();
  }
  function failed(event) {
    const error = new Error(event.message || 'Filesystem worker stopped');
    terminate(error);
    onError(error);
  }
  worker.addEventListener('error', failed);
  worker.addEventListener('messageerror', failed);
  worker.onmessage = ({ data: { id, error, file, worldOpen, progress, bundle } }) => {
    if (progress) return onProgress?.(progress);
    if (file) return onDownload?.(file);
    if (worldOpen !== undefined) {
      if (worldOpen) globalThis.addEventListener('beforeunload', warnBeforeLeaving, { signal });
      else globalThis.removeEventListener('beforeunload', warnBeforeLeaving);
      return;
    }
    if (id === undefined) return onError(new Error(error));
    const { resolve, reject } = pending.get(id);
    pending.delete(id);
    if (error) reject(new Error(error));
    else resolve(bundle);
  };
  function request(op, params = {}) {
    return new Promise((resolve, reject) => {
      signal.throwIfAborted();
      const id = ++sequence;
      pending.set(id, { resolve, reject });
      worker.postMessage({ id, op, ...params });
    });
  }
  let bundle;
  // A failed launch can cancel an unfinished pack download. Once mounted,
  // only close() can stop the worker after its final save.
  const cancelMount = () => terminate(launch.reason);
  launch?.addEventListener('abort', cancelMount);
  try {
    bundle = await request('mount', { memory, database, multiplayer });
  } catch (error) {
    terminate(error);
    throw error;
  } finally {
    launch?.removeEventListener('abort', cancelMount);
  }
  if (typeof document !== 'undefined') {
    const checkpoint = () => request('flush').catch(error => {
      if (!signal.aborted) onError(error);
    });
    document.addEventListener('visibilitychange', () => {
      if (document.hidden) checkpoint();
    }, { signal });
    window.addEventListener('pagehide', checkpoint, { signal });
  }
  return {
    ...bundle,
    preload: () => request('preload'),
    connect() {
      signal.throwIfAborted();
      const { port1, port2 } = new MessageChannel();
      // Give both workers the shared reply with their endpoint. Sending it
      // through a newly transferred port can raise messageerror in Firefox.
      const reply = new Int32Array(new SharedArrayBuffer(8));
      worker.postMessage({ op: 'connect', port: port1, reply }, [port1]);
      return { port: port2, reply };
    },
    flush: () => request('flush'),
    async close() {
      try {
        await request('close');
      } finally {
        terminate(new Error('Filesystem closed'));
      }
    },
  };
}

// The page shows only the first line. Firefox and Safari can omit the
// error message from the stack, leaving just the worker's frame names.
export function describeError(error) {
  const message = String(error);
  const stack = error?.stack;
  if (!stack) return message;
  return stack.startsWith(message) ? stack : `${message}\n${stack}`;
}

export class WasiExit extends Error {
  constructor(code) {
    super(`WASI exit ${code}`);
    this.code = code;
  }
}

// Preview 1 layouts use 32-bit pointers and little-endian fields. WebAssembly
// passes i32 as signed, even if a pointer is in the upper half of 4 GiB.
export function createWasi({
  memory, connection, pack, index, args = ['horizon-client'], env = {}, spawn,
  stdout = console.log, stderr = console.error,
}) {
  // One synchronous call in flight per thread. The file worker can read and
  // write the guest buffers directly while the caller sleeps.
  function call(op, ...params) {
    const { port, reply } = connection;
    Atomics.store(reply, 0, -1);
    port.postMessage([op, ...params]);
    // The previous store can be observed before its notify. Such a late
    // notify must not complete the next call while its reply is still -1.
    while (Atomics.load(reply, 0) === -1) {
      if (Atomics.wait(reply, 0, -1, 60000) === 'timed-out') {
        throw new Error(`Browser worker failed to answer ${op}`);
      }
    }
    return Atomics.load(reply, 0);
  }
  function strings(values) {
    const encoder = new TextEncoder();
    const list = values.map(value => encoder.encode(value + '\0'));
    return {
      sizes(count, total) {
        const view = new DataView(memory.buffer);
        view.setUint32(count >>> 0, list.length, true);
        view.setUint32(total >>> 0, list.reduce((n, bytes) => n + bytes.length, 0), true);
        return 0;
      },
      get(ptr, dest) {
        const bytes = new Uint8Array(memory.buffer);
        const view = new DataView(bytes.buffer);
        for (const item of list) {
          view.setUint32(ptr >>> 0, dest, true);
          bytes.set(item, dest >>> 0);
          ptr += 4;
          dest += item.length;
        }
        return 0;
      },
    };
  }
  const argv = strings(args);
  const environ = strings(Object.entries(env).map(([key, value]) => key + '=' + value));
  const output = [null, stdout, stderr].map(write => ({ write, decoder: new TextDecoder(), line: '' }));
  // Include timeOrigin: each worker's performance.now() has its own epoch.
  const epoch = BigInt(Math.round(performance.timeOrigin * 1e3)) * 1000n;
  const now = id => id === 0 ? BigInt(Date.now()) * 1000000n
    : epoch + BigInt(Math.floor(performance.now() * 1e6));
  const wasi = {
    args_get: argv.get, args_sizes_get: argv.sizes,
    environ_get: environ.get, environ_sizes_get: environ.sizes,
    clock_res_get(id, ptr) {
      new DataView(memory.buffer).setBigUint64(ptr >>> 0, id === 0 ? 1000000n : 5000n, true);
      return 0;
    },
    clock_time_get(id, _precision, ptr) {
      new DataView(memory.buffer).setBigUint64(ptr >>> 0, now(id), true);
      return 0;
    },
    random_get(ptr, size) {
      const dest = new Uint8Array(memory.buffer, ptr >>> 0, size >>> 0);
      for (let i = 0; i < dest.length; i += 65536) {
        dest.set(crypto.getRandomValues(new Uint8Array(Math.min(dest.length - i, 65536))), i);
      }
      return 0;
    },
    // Rust's thread::sleep issues one clock subscription. Network reads
    // wait on their own host call and do not poll WASI file descriptors.
    poll_oneoff(input, output, count, written) {
      const view = new DataView(memory.buffer);
      const src = input >>> 0, out = output >>> 0;
      if (count !== 1 || view.getUint8(src + 8) !== 0) return 58; // NOTSUP
      const clock = view.getUint32(src + 16, true);
      const ns = view.getBigUint64(src + 24, true);
      const absolute = view.getUint16(src + 40, true) & 1;
      const remaining = absolute ? ns - now(clock) : ns;
      // A late filesystem notification on index 0 must not wake a timer.
      if (remaining > 0n) Atomics.wait(connection.reply, 1, 0, Number(remaining) / 1e6);
      view.setBigUint64(out, view.getBigUint64(src, true), true);
      view.setBigUint64(out + 8, 0n, true);
      view.setUint32(written >>> 0, 1, true);
      return 0;
    },
    sched_yield: () => 0,
    proc_exit(code) {
      for (const stream of output) if (stream.line) stream.write(stream.line);
      throw new WasiExit(code);
    },
    fd_write(fd, iovs, count, written) {
      if (fd !== 1 && fd !== 2) return call('fd_write', fd, iovs, count, written);
      const stream = output[fd];
      const view = new DataView(memory.buffer);
      let total = 0;
      for (let i = 0; i < count; i++) {
        const at = (iovs >>> 0) + 8 * i;
        const ptr = view.getUint32(at, true), len = view.getUint32(at + 4, true);
        const bytes = new Uint8Array(view.buffer, ptr, len);
        stream.line += stream.decoder.decode(bytes.slice(), { stream: true });
        total += len;
      }
      const lines = stream.line.split('\n');
      stream.line = lines.pop();
      for (const line of lines) stream.write(line);
      view.setUint32(written >>> 0, total, true);
      return 0;
    },
  };
  for (const op of [
    'fd_advise', 'fd_allocate', 'fd_close', 'fd_datasync', 'fd_fdstat_get',
    'fd_fdstat_set_flags', 'fd_filestat_get', 'fd_filestat_set_size', 'fd_filestat_set_times',
    'fd_pread', 'fd_prestat_get', 'fd_prestat_dir_name', 'fd_pwrite', 'fd_read',
    'fd_readdir', 'fd_seek', 'fd_sync', 'fd_tell', 'path_create_directory',
    'path_filestat_get', 'path_filestat_set_times', 'path_open', 'path_readlink',
    'path_remove_directory', 'path_rename', 'path_unlink_file',
  ]) wasi[op] = (...params) => call(op, ...params);
  for (const op of ['sock_accept', 'sock_recv', 'sock_send', 'sock_shutdown', 'path_link',
    'path_symlink', 'fd_renumber', 'fd_fdstat_set_rights', 'proc_raise']) wasi[op] = () => 58;
  return {
    wasi_snapshot_preview1: wasi,
    wasi: { 'thread-spawn': spawn ?? (() => -1) },
    horizon_net: {
      connect: (...args) => call('net', 'connect', ...args),
      pack_open: (...args) => call('net', 'pack_open', ...args),
      receive: (...args) => call('net', 'receive', ...args),
      send: (...args) => call('net', 'send', ...args),
      shutdown: id => call('net', 'shutdown', id),
      close: id => call('net', 'close', id),
    },
    horizon_files: {
      download: fd => call('download', fd),
      session_lock: (fd, probe) => call('session_lock', fd, probe),
      index_size: () => index.length,
      read_index(dest, len) {
        new Uint8Array(memory.buffer, dest >>> 0, len >>> 0).set(index);
        index = undefined;
      },
      read_asset(offset, dest, len) {
        const bytes = new Uint8Array(pack, offset >>> 0, len >>> 0);
        new Uint8Array(memory.buffer, dest >>> 0, len >>> 0).set(bytes);
      },
    },
  };
}
