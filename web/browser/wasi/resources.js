function check(url, response) {
  if (!response.ok) throw new Error(`${url} failed with HTTP ${response.status}`);
  return response;
}

export async function request(url) {
  return check(url, await fetch(url));
}

// The pack and WASM exceed Chromium's ordinary HTTP cache entry limit.
// Keep only these static files and revalidate them on every launch. Missing
// storage or insufficient quota must never prevent the game from starting.
export async function asset(url) {
  let cache, saved;
  try {
    cache = await caches.open('horizon-assets');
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
  // Reads transfer the buffer. Reuse the returned storage instead of allocating
  // another pack's worth of temporary buffers during startup.
  const reader = (await asset('../resources.bin')).body.getReader({ mode: 'byob' });
  let buffer = new ArrayBuffer(1024 * 1024);
  let offset = 0;
  while (true) {
    const { value, done } = await reader.read(new Uint8Array(buffer));
    if (done) break;
    bytes.set(value, offset);
    buffer = value.buffer;
    const next = offset + value.byteLength;
    if (next === length || Math.floor(next / 1048576) !== Math.floor(offset / 1048576)) {
      progress({ loaded: next, size });
    }
    offset = next;
  }
  if (offset !== length) throw new Error('Incomplete resources. Rebuild the local asset pack.');
  return bytes;
}

// Sound variants share a small download. Failed reads can be retried without
// discarding the rest of the pack or interrupting other filesystem requests.
function media(name, length, files, assets) {
  if (!/^[a-f0-9]{64}\.(bin|json)$/.test(name)) throw new Error('Invalid asset manifest.');
  const url = '../media/' + name;
  let loading;
  async function download() {
    const response = check(url, await fetch(url, { signal: AbortSignal.timeout(30000) }));
    const bytes = new Uint8Array(await response.arrayBuffer());
    if (bytes.length !== length) throw new Error('Incomplete asset download.');
    return bytes;
  }
  const read = () => loading ??= download().catch(error => {
    loading = null;
    throw error;
  });
  let offset = 0;
  for (const [path, size] of files) {
    const start = offset;
    offset += size;
    assets.push([path, { length: size, read: async () => (await read()).subarray(start, start + size) }]);
  }
  if (offset !== length) throw new Error('Invalid asset lengths.');
  return read;
}

export async function readAssets(progress, multiplayer = false) {
  const manifest = await (await request('../resources.json')).json();
  const packed = manifest.reduce((sum, [, length, files]) => sum + (files ? 0 : length), 0);
  const size = multiplayer ? packed : manifest.reduce((sum, [, length]) => sum + length, 0);
  const bytes = await readPack(packed, size, progress);
  const assets = [], pending = [];
  let offset = 0;
  for (const [name, length, files] of manifest) {
    if (files) {
      const read = media(name, length, files, assets);
      if (!multiplayer) pending.push(read);
    } else {
      assets.push([name, bytes.subarray(offset, offset + length)]);
      offset += length;
    }
  }
  // A singleplayer world must keep working after the static host goes away.
  async function preload() {
    for (let read; (read = pending.pop());) {
      const data = await read();
      offset += data.length;
      progress({ loaded: offset, size });
    }
  }
  await Promise.all(Array.from({ length: Math.min(4, pending.length) }, preload));
  return { assets, pack: bytes.buffer };
}
