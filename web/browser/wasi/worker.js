// IndexedDB lives on the file worker too, so writes can complete even when
// every WebAssembly worker is blocked in fd_sync.
import { mount } from './files.js';

let invoke, db, releaseLock, timer, pending;
let dirty = new Map();
// A region commits sectors first, then its header. Keep short files inline
// and store the tail in pages, so neither sync copies an entire large region.
const PAGE = 65536;
const describe = error => error.stack || error.message || String(error);

async function open(database) {
  if (!database) return [];
  // WASI doesn't offer native file locks. Hold the whole browser profile
  // exclusively until the game closes, including across same-origin tabs.
  await new Promise((resolve, reject) => {
    navigator.locks.request(database, { ifAvailable: true }, lock => {
      if (!lock) throw new Error('Horizon is already open in another tab');
      return new Promise(release => {
        releaseLock = release;
        resolve();
      });
    }).catch(reject);
  });
  db = await new Promise((resolve, reject) => {
    const request = indexedDB.open(database, 1);
    request.onupgradeneeded = () => request.result.createObjectStore('files', { keyPath: 'path' });
    request.onerror = () => reject(request.error);
    request.onsuccess = () => resolve(request.result);
  });
  const records = await new Promise((resolve, reject) => {
    const request = db.transaction('files').objectStore('files').getAll();
    request.onerror = () => reject(request.error);
    request.onsuccess = () => resolve(request.result);
  });
  // IndexedDB orders string keys (file records) before array keys (pages).
  const entries = new Map();
  for (const record of records) {
    const { path, bytes, size } = record;
    if (Array.isArray(path)) {
      const [name, page] = path;
      entries.get(name).bytes.set(bytes, page * PAGE);
    } else {
      if (size > PAGE) {
        record.bytes = new Uint8Array(size);
        record.bytes.set(bytes);
      }
      entries.set(path, record);
    }
  }
  return entries.values();
}

function changed(path, file, range) {
  if (!db || path.startsWith('logs/') || path.startsWith('crash-reports/')) return;
  // A truncate, rename or deletion replaces the whole file. Later writes to
  // the same path must not downgrade that replacement to a partial update.
  if (!range || !dirty.has(path)) dirty.set(path, { file, pages: range ? new Set() : null });
  const { pages } = dirty.get(path);
  if (pages) {
    for (let i = Math.max(1, Math.floor(range[0] / PAGE)); i * PAGE < range[1]; i++) pages.add(i);
  }
  timer ??= setTimeout(() => {
    flush().catch(error => postMessage({ error: describe(error) }));
  }, 250);
}

async function flush() {
  clearTimeout(timer);
  timer = undefined;
  while (pending) await pending;
  if (!dirty.size) return 0;
  // Submit a rename, replacement and all its descendants in one transaction.
  // Synchronous structured clones snapshot bytes before the next syscall.
  const batch = dirty;
  dirty = new Map();
  pending = new Promise((resolve, reject) => {
    const tx = db.transaction('files', 'readwrite', { durability: 'strict' });
    const files = tx.objectStore('files');
    tx.oncomplete = () => resolve(0);
    tx.onabort = () => reject(tx.error || new Error('IndexedDB transaction aborted'));
    try {
      for (const [path, { file, pages }] of batch) {
        if (!pages) files.delete(IDBKeyRange.bound([path, 1], [path, Infinity]));
        if (!file) {
          files.delete(path);
          continue;
        }
        const { size, mtime } = file;
        const bytes = file.children ? null : file.bytes.slice(0, Math.min(PAGE, size));
        files.put({ path, size, mtime, bytes });
        const putPage = i => files.put({
          path: [path, i], bytes: file.bytes.slice(i * PAGE, Math.min((i + 1) * PAGE, size)),
        });
        if (pages) {
          for (const i of pages) putPage(i);
        } else {
          for (let i = 1; i * PAGE < size; i++) putPage(i);
        }
      }
    } catch (error) {
      tx.abort();
      reject(error);
    }
  }).catch(error => {
    for (const [path, entry] of batch) {
      dirty.set(path, { file: (dirty.get(path) ?? entry).file, pages: null });
    }
    throw error;
  }).finally(() => { pending = undefined; });
  return pending;
}

function connect(port) {
  let reply;
  port.onmessage = async ({ data }) => {
    if (!reply) {
      reply = data;
      return;
    }
    const [op, ...args] = data;
    let result;
    try {
      result = invoke(op, args);
      if (result instanceof Promise) result = await result;
    } catch (error) {
      result = error.name === 'QuotaExceededError' ? 51 : 29; // NOSPC, IO
      postMessage({ error: op + ': ' + describe(error) });
    }
    Atomics.store(reply, 0, result);
    Atomics.notify(reply, 0);
  };
}

self.onmessage = async ({ data }) => {
  const { op, id } = data;
  try {
    if (op === 'connect') return connect(data.port);
    if (op === 'mount') {
      const stored = await open(data.database);
      invoke = mount({ memory: data.memory, assets: data.assets, stored, changed, flush });
    } else {
      await flush();
      if (op === 'close') {
        db?.close();
        releaseLock?.();
      }
    }
    postMessage({ id });
  } catch (error) {
    postMessage({ id, error: describe(error) });
  }
};
