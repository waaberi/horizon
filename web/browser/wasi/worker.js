// IndexedDB lives on the file worker too, so writes can complete even when
// every WebAssembly worker is blocked in fd_sync.
import { mount, PAGE } from './files.js';
import { describeError } from './index.js';
import { readAssets } from './resources.js';

let invoke, persisted, media, sockets, db, releaseLock, timer, pending;
// A region commits sectors first, then its header. Keep short files inline
// and store the tail in pages, so neither sync copies an entire large region.
let dirty = new Map();

function records(range) {
  return new Promise((resolve, reject) => {
    const request = db.transaction('files').objectStore('files').getAll(range);
    request.onerror = () => reject(request.error);
    request.onsuccess = () => resolve(request.result);
  });
}

const tail = path => IDBKeyRange.bound([path, 1], [path, Infinity]);

async function readFile({ path, bytes, size }) {
  const pages = await records(tail(path));
  const full = new Uint8Array(size);
  full.set(bytes);
  let offset = bytes.length;
  for (const page of pages) {
    if (page.path[1] * PAGE !== offset) throw Error('Missing page in ' + path);
    full.set(page.bytes, offset);
    offset += page.bytes.length;
  }
  if (offset !== size) throw Error('Incomplete file: ' + path);
  return full;
}

async function open(database) {
  if (!database) return;
  if (!navigator.locks || !globalThis.indexedDB) {
    throw new Error('Horizon needs Web Locks and IndexedDB to save worlds safely.');
  }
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
    flush().catch(error => postMessage({ error: describeError(error) }));
  }, 250);
}

async function flush() {
  clearTimeout(timer);
  timer = undefined;
  while (pending) await pending;
  if (!dirty.size) return 0;
  pending = commit().catch(async error => {
    // Retry once with the newest writes after making room for the save.
    if (error.name !== 'QuotaExceededError' || !await media.freeSpace()) throw error;
    return commit();
  }).finally(() => { pending = undefined; });
  return pending;
}

function commit() {
  // Submit a rename, replacement and all its descendants in one transaction.
  // Synchronous structured clones snapshot bytes before the next syscall.
  const batch = dirty;
  dirty = new Map();
  return new Promise((resolve, reject) => {
    const tx = db.transaction('files', 'readwrite', { durability: 'strict' });
    const files = tx.objectStore('files');
    tx.oncomplete = () => {
      // A later write or rename may have arrived since this snapshot.
      for (const [path, { file }] of batch) {
        if (file && !dirty.has(path)) persisted(path, file);
      }
      resolve(0);
    };
    tx.onabort = () => reject(tx.error || new Error('IndexedDB transaction aborted'));
    try {
      for (const [path, { file, pages }] of batch) {
        if (!pages) files.delete(tail(path));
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
      // Merge any writes that arrived during the transaction. A timestamp
      // change may have only the first page resident, so turning it into a
      // full rewrite on retry would discard the untouched pages on disk.
      const newer = dirty.get(path);
      if (!newer) dirty.set(path, entry);
      else if (!entry.pages) newer.pages = null;
      else if (newer.pages) for (const page of entry.pages) newer.pages.add(page);
    }
    throw error;
  });
}

// Report to the page even if the message containing the reply buffer failed.
self.onmessageerror = () => postMessage({ error: 'The filesystem could not read a worker message' });
function connect({ port, reply }) {
  port.onmessageerror = self.onmessageerror;
  port.onmessage = async ({ data }) => {
    const [op, ...args] = data;
    let result;
    try {
      result = op === 'net' ? (sockets?.(...args) ?? -3) : invoke(op, args);
      if (result instanceof Promise) result = await result;
    } catch (error) {
      if (op === 'net') result = -3;
      else {
        result = error.name === 'QuotaExceededError' ? 51 : 29; // NOSPC, IO
        postMessage({ error: op + ': ' + describeError(error) });
      }
    }
    Atomics.store(reply, 0, result);
    Atomics.notify(reply, 0);
  };
}

self.onmessage = async ({ data }) => {
  const { op, id } = data;
  try {
    if (op === 'connect') return connect(data);
    if (op === 'mount') {
      if (data.multiplayer) sockets = (await import('./network.js')).network(data.memory);
      await open(data.database);
      // Read metadata and first pages while the pack downloads. String keys
      // sort before the array keys that hold the rest of each file.
      const [stored, resources] = await Promise.all([
        db ? records(IDBKeyRange.upperBound([], true)) : [],
        readAssets(progress => postMessage({ progress }), data.multiplayer),
      ]);
      const { assets, pack } = resources;
      media = resources.media;
      const mounted = mount({
        memory: data.memory, assets, stored, readFile, changed, flush,
        download: file => postMessage({ file }),
        worldOpen: open => postMessage({ worldOpen: open }),
      });
      invoke = mounted.invoke;
      persisted = mounted.persisted;
      const index = new TextEncoder().encode(JSON.stringify(mounted.index));
      return postMessage({ id, bundle: { pack, index } }, [index.buffer]);
    } else if (op === 'preload') {
      await media.preload();
    } else {
      await flush();
      if (op === 'close') {
        db?.close();
        releaseLock?.();
      }
    }
    postMessage({ id });
  } catch (error) {
    postMessage({ id, error: describeError(error) });
  }
};
