import { recentFiles } from './cache.js';

function check(url, response) {
  if (!response.ok) throw new Error(`${url} failed with HTTP ${response.status}`);
  return response;
}

export async function request(url) {
  return check(url, await fetch(url));
}

const CORE = 'horizon-assets', MEDIA = 'horizon-media';

// Cache Storage shares the origin's quota with world saves.
async function discardAssetCaches() {
  try {
    // Deleting an entire cache leaves its entries charged to open handles
    // until garbage collection. Delete entries before retrying the write.
    const present = await caches.keys();
    const drops = [];
    for (const name of [MEDIA, CORE]) {
      if (!present.includes(name)) continue;
      const cache = await caches.open(name);
      for (const key of await cache.keys()) drops.push(cache.delete(key));
    }
    return (await Promise.all(drops)).some(Boolean);
  } catch {
    return false;
  }
}

// The pack and WASM exceed Chromium's ordinary HTTP cache entry limit.
// Revalidate both on every launch. The game must also work without storage.
export async function asset(url) {
  let cache, saved;
  try {
    cache = await caches.open(CORE);
    saved = await cache.match(url);
  } catch {
    return request(url);
  }
  const etag = saved?.headers.get('etag');
  const modified = saved?.headers.get('last-modified');
  const headers = etag ? { 'If-None-Match': etag } : modified ? { 'If-Modified-Since': modified } : {};
  const response = await fetch(url, { cache: 'no-store', headers });
  if (response.status === 304 && saved) return saved;
  check(url, response);
  if (/\bno-store\b/i.test(response.headers.get('cache-control'))) {
    if (saved) cache.delete(url).catch(() => {});
  } else if (response.headers.has('etag') || response.headers.has('last-modified')) {
    cache.put(url, response.clone()).catch(() => {});
  }
  return response;
}

// All workers see the same immutable bytes once the download is complete.
// Keep the thousands of individual WASI file views on the file worker.
async function readPack(length, size, progress) {
  const bytes = new Uint8Array(new SharedArrayBuffer(length));
  if (!length) return bytes;
  const body = (await asset('../resources.bin')).body;
  let reader, buffer;
  try {
    // Byte streams transfer the buffer. Reuse the returned storage instead
    // of allocating another pack's worth of temporary buffers at startup.
    reader = body.getReader({ mode: 'byob' });
    buffer = new ArrayBuffer(1024 * 1024);
  } catch (error) {
    if (!(error instanceof TypeError)) throw error;
    reader = body.getReader();
  }
  let offset = 0;
  while (true) {
    const { value, done } = buffer ? await reader.read(new Uint8Array(buffer)) : await reader.read();
    if (done) break;
    bytes.set(value, offset);
    if (buffer) buffer = value.buffer;
    const next = offset + value.byteLength;
    if (next === length || Math.floor(next / 1048576) !== Math.floor(offset / 1048576)) {
      progress({ loaded: next, size });
    }
    offset = next;
  }
  if (offset !== length) throw new Error('Incomplete resources. Rebuild the local asset pack.');
  return bytes;
}

// The manifest names each group by its content hash. Listing the cache
// once avoids opening hundreds of files (including every music track)
// before the first frame. Unused versions can go away after an update.
async function mediaCache(manifest) {
  try {
    const cache = await caches.open(MEDIA);
    const current = new Set(manifest.filter(row => row[2]).map(row => row[0]));
    const prefix = new URL('../media/', self.location).href;
    const saved = new Set();
    for (const key of await cache.keys()) {
      if (!key.url.startsWith(prefix)) continue;
      const name = key.url.slice(prefix.length);
      if (current.has(name)) saved.add(name);
      else cache.delete(key).catch(() => {});
    }
    return { cache, saved };
  } catch {
    return {};
  }
}

// Sound variants share one read. A failure only resets this group.
function media(name, length, files, assets, storage) {
  if (!/^[a-f0-9]{64}\.(bin|json)$/.test(name)) throw new Error('Invalid asset manifest.');
  const url = '../media/' + name;
  const { cache } = storage;
  let saved = storage.saved?.has(name);
  let loading, fallback;
  async function load() {
    if (fallback) return new Uint8Array(await fallback.arrayBuffer());
    if (saved) {
      try {
        const response = await cache.match(url);
        const data = await response?.arrayBuffer();
        if (data?.byteLength === length) return new Uint8Array(data);
      } catch {
        // A damaged or evicted entry can be downloaded again.
      }
      saved = false;
    }
    const response = check(url, await fetch(url, {
      signal: AbortSignal.timeout(30000), cache: cache ? 'no-store' : 'default',
    }));
    const bytes = new Uint8Array(await response.arrayBuffer());
    if (bytes.length !== length) throw new Error('Incomplete asset download.');
    const policy = response.headers.get('cache-control');
    if (cache && /\bimmutable\b/i.test(policy) && !/\bno-store\b/i.test(policy)) {
      try {
        await cache.put(url, new Response(bytes));
        saved = true;
      } catch {
        // Fall back to a local Blob if the cache is full.
      }
    }
    if (!saved && !storage.online) fallback = new Blob([bytes]);
    return bytes;
  }
  function acquire() {
    return loading ??= {
      opened: false,
      bytes: load().catch(error => {
        loading = null;
        throw error;
      }),
    };
  }
  const group = {
    release() { loading = null; },
    async preload({ pin = false } = {}) {
      if (fallback || (saved && !pin)) return length;
      const request = acquire();
      const bytes = await request.bytes;
      // A Blob from cache.match() can keep disk quota charged. Copy the
      // bytes before discarding the cache to make room for a world save.
      if (pin) fallback ??= new Blob([bytes]);
      // Response and Blob have copied the data. Release unused downloads
      // now instead of waiting for the whole preload to be collected.
      if (!request.opened) {
        group.release();
        bytes.buffer.transfer?.(0);
      }
      return length;
    },
  };
  let offset = 0;
  for (const [path, size] of files) {
    const start = offset;
    offset += size;
    assets.push([path, {
      length: size,
      async read() {
        const request = acquire();
        // A file can keep this view even after the group is evicted.
        request.opened = true;
        const bytes = await request.bytes;
        storage.recent.keep(group, length);
        return bytes.subarray(start, start + size);
      },
    }]);
  }
  if (offset !== length) throw new Error('Invalid asset lengths.');
  return group;
}

async function processGroups(groups, action) {
  async function run() {
    for (let group; (group = groups.pop());) await action(group);
  }
  await Promise.all(Array.from({ length: Math.min(4, groups.length) }, run));
}

export async function readAssets(progress, multiplayer = false) {
  const manifest = await (await request('../resources.json')).json();
  const packed = manifest.reduce((sum, [, length, files]) => sum + (files ? 0 : length), 0);
  const size = multiplayer ? packed : manifest.reduce((sum, [, length]) => sum + length, 0);
  const [bytes, storage] = await Promise.all([
    readPack(packed, size, progress),
    multiplayer ? { online: true } : mediaCache(manifest),
  ]);
  storage.recent = recentFiles(group => group.release());
  const assets = [], pending = [], offline = [];
  let offset = 0, loaded = packed;
  for (const [name, length, files] of manifest) {
    if (files) {
      const group = media(name, length, files, assets, storage);
      if (multiplayer) continue;
      offline.push(group);
      if (storage.saved?.has(name)) loaded += length;
      else pending.push(group);
    } else {
      assets.push([name, bytes.subarray(offset, offset + length)]);
      offset += length;
    }
  }
  // The immutable pack can mount immediately. Prepare offline media while
  // Rust builds the title screen. A read during preload shares the download.
  if (loaded > packed) progress({ loaded, size });
  let ready;
  function preload() {
    return ready ??= processGroups(pending, async group => {
      const length = await group.preload();
      loaded += length;
      progress({ loaded, size });
    });
  }
  async function freeSpace() {
    // Keep offline media usable even if a save needs its disk space.
    if (!multiplayer) {
      await preload();
      await processGroups(offline, group => group.preload({ pin: true }).catch(() => {}));
    }
    return discardAssetCaches();
  }
  return { assets, pack: bytes.buffer, media: { preload, freeSpace } };
}
