// One WebSocket per Minecraft connection, shared by the game's reader, writer
// and shutdown threads. A suspended read only parks its own WASI worker.
const FAILED = -3, TIMED_OUT = -2; // -1 is the WASI call's pending sentinel
const MAX_BUFFER = 16 * 1024 * 1024;

export function network(memory) {
  const sockets = new Map();
  let next = 0;
  const text = (ptr, length) =>
    new TextDecoder().decode(new Uint8Array(memory.buffer, ptr >>> 0, length).slice());

  // Read the pack only as the Rust download queue asks for it. Don't retain
  // another full ZIP in the browser, or a WASM view across memory growth.
  async function pack(ptr, length, timeout, sizePtr) {
    const abort = new AbortController();
    async function timed(read) {
      const timer = setTimeout(() => abort.abort(TIMED_OUT), timeout);
      try {
        return await read();
      } catch (error) {
        if (abort.signal.reason === TIMED_OUT) return null;
        throw error;
      } finally {
        clearTimeout(timer);
      }
    }
    const reply = await timed(() => fetch('/pack', {
      method: 'POST', body: text(ptr, length), redirect: 'error', signal: abort.signal,
    }));
    if (!reply) return TIMED_OUT;
    if (!reply.ok || !reply.body) {
      abort.abort();
      // Negative HTTP status codes stay distinct from transport errors.
      return reply.status >= 400 ? -reply.status : FAILED;
    }
    const size = reply.headers.get('content-length');
    new DataView(memory.buffer).setInt32(sizePtr >>> 0, size === null ? -1 : Number(size), true);
    const id = ++next, reader = reply.body.getReader();
    // A zero-byte read means EOF to Rust. Ignore empty chunks under the
    // same timeout until the stream supplies bytes or actually ends.
    async function readChunk() {
      for (;;) {
        const part = await reader.read();
        if (part.done || part.value.length) return part;
      }
    }
    let chunk;
    sockets.set(id, {
      async receive(dest, len) {
        if (!len) return 0;
        if (!chunk?.length) {
          const part = await timed(readChunk);
          if (!part) return TIMED_OUT;
          if (part.done) return 0;
          chunk = part.value;
        }
        const count = Math.min(chunk.length, len);
        new Uint8Array(memory.buffer, dest >>> 0, count).set(chunk.subarray(0, count));
        chunk = chunk.subarray(count);
        return count;
      },
      close() {
        abort.abort();
        return 0;
      },
    });
    return id;
  }

  function connect(ptr, length, port, timeout, list) {
    const host = text(ptr, length);
    const url = new URL('/socket', location.origin);
    url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
    url.search = new URLSearchParams({ host, port });
    if (list) url.searchParams.set('list', 'true');
    const ws = new WebSocket(url);
    ws.binaryType = 'arraybuffer';
    const id = ++next;
    const chunks = [];
    let pending, size = 0, ended = false;
    function consume(dest, len) {
      let n = 0, consumed = 0;
      const out = new Uint8Array(memory.buffer, dest >>> 0, len);
      while (consumed < chunks.length && n < len) {
        const part = chunks[consumed], room = len - n;
        if (part.length > room) {
          out.set(part.subarray(0, room), n);
          chunks[consumed] = part.subarray(room);
          n = len;
          break;
        }
        out.set(part, n);
        n += part.length;
        consumed++;
      }
      // A single read can drain many messages after the game falls behind.
      if (consumed === 1) chunks.shift();
      else if (consumed) chunks.splice(0, consumed);
      size -= n;
      return n;
    }
    // A failed write shuts down the shared transport. Only dropping the
    // last Rust handle can discard bytes queued for its reader.
    function shutdown() {
      if (ended) return 0;
      ended = true;
      pending?.(0);
      ws.close();
      return 0;
    }
    function receive(dest, len, timeout) {
      if (size || ended || !len) return consume(dest, len);
      if (pending) return FAILED;
      return new Promise(resolve => {
        const timer = setTimeout(() => pending(TIMED_OUT), timeout || 30000);
        pending = result => {
          clearTimeout(timer);
          pending = null;
          resolve(result ?? consume(dest, len));
        };
      });
    }
    function send(src, len) {
      if (ended || ws.readyState !== WebSocket.OPEN || ws.bufferedAmount + len > MAX_BUFFER) {
        shutdown();
        return FAILED;
      }
      ws.send(new Uint8Array(memory.buffer, src >>> 0, len).slice());
      return len;
    }
    return new Promise(resolve => {
      const timer = setTimeout(() => { resolve(TIMED_OUT); shutdown(); }, timeout);
      ws.onopen = () => {
        clearTimeout(timer);
        if (ended) return ws.close();
        sockets.set(id, { receive, send, shutdown, close: shutdown });
        resolve(id);
      };
      ws.onmessage = ({ data }) => {
        if (ended || !(data instanceof ArrayBuffer) || size + data.byteLength > MAX_BUFFER) return shutdown();
        if (!data.byteLength) return;
        chunks.push(new Uint8Array(data));
        size += data.byteLength;
        pending?.();
      };
      ws.onclose = () => {
        clearTimeout(timer);
        ended = true;
        pending?.(0);
        resolve(FAILED);
      };
    });
  }
  return (op, ...args) => {
    if (op === 'connect') return connect(...args);
    if (op === 'pack_open') return pack(...args);
    const id = args.shift();
    const socket = sockets.get(id);
    if (!socket) return op === 'close' ? 0 : FAILED;
    if (op === 'close') sockets.delete(id);
    return socket[op](...args);
  };
}
