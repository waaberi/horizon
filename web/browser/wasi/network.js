// One WebSocket per Minecraft connection, shared by the game's reader, writer
// and shutdown threads. A suspended read only parks its own WASI worker.
const FAILED = -3, TIMED_OUT = -2; // -1 is the WASI call's pending sentinel
const MAX_BUFFER = 16 * 1024 * 1024;

export function network(memory) {
  const sockets = new Map();
  let next = 0;
  function connect(ptr, length, port, timeout) {
    const host = new TextDecoder().decode(new Uint8Array(memory.buffer, ptr >>> 0, length).slice());
    const url = new URL('/socket', location.origin);
    url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
    url.search = new URLSearchParams({ host, port });
    const ws = new WebSocket(url);
    ws.binaryType = 'arraybuffer';
    const id = ++next;
    const chunks = [];
    let pending, size = 0, ended = false;
    function consume(dest, len) {
      let n = 0;
      const out = new Uint8Array(memory.buffer, dest >>> 0, len);
      while (chunks.length && n < len) {
        const part = chunks[0];
        const count = Math.min(part.length, len - n);
        out.set(part.subarray(0, count), n);
        if (count === part.length) chunks.shift();
        else chunks[0] = part.subarray(count);
        n += count;
      }
      size -= n;
      return n;
    }
    function close() {
      ended = true;
      sockets.delete(id);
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
      if (ws.readyState !== WebSocket.OPEN || ws.bufferedAmount + len > MAX_BUFFER) {
        close();
        return FAILED;
      }
      ws.send(new Uint8Array(memory.buffer, src >>> 0, len).slice());
      return len;
    }
    return new Promise(resolve => {
      const timer = setTimeout(() => { resolve(TIMED_OUT); close(); }, timeout);
      ws.onopen = () => {
        clearTimeout(timer);
        if (ended) return ws.close();
        sockets.set(id, { receive, send, close });
        resolve(id);
      };
      ws.onmessage = ({ data }) => {
        if (ended || !(data instanceof ArrayBuffer) || size + data.byteLength > MAX_BUFFER) return close();
        if (!data.byteLength) return;
        chunks.push(new Uint8Array(data));
        size += data.byteLength;
        pending?.();
      };
      ws.onclose = () => {
        clearTimeout(timer);
        ended = true;
        pending?.(0);
        // Keep already received bytes (including a disconnect reason) until
        // the reader drains them and Rust drops the last handle.
        resolve(FAILED);
      };
    });
  }
  return (op, ...args) => {
    if (op === 'connect') return connect(...args);
    const socket = sockets.get(args.shift());
    if (!socket) return op === 'close' ? 0 : FAILED;
    return socket[op](...args);
  };
}
