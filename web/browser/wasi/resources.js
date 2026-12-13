export async function request(url) {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`${url} failed with HTTP ${response.status}`);
  return response;
}

// The file worker owns the pack for the whole session. The game reads files
// through WASI, so neither the bytes nor thousands of views need to cross threads.
export async function readAssets(progress) {
  const manifest = await (await request('../resources.json')).json();
  const size = manifest.reduce((sum, [, length]) => sum + length, 0);
  const bytes = new Uint8Array(size);
  if (!size) return [];
  // Reads transfer the buffer. Reuse the returned storage instead of allocating
  // another pack's worth of temporary buffers during startup.
  const reader = (await request('../resources.bin')).body.getReader({ mode: 'byob' });
  let buffer = new ArrayBuffer(1024 * 1024);
  let offset = 0;
  while (true) {
    const { value, done } = await reader.read(new Uint8Array(buffer));
    if (done) break;
    bytes.set(value, offset);
    buffer = value.buffer;
    const next = offset + value.byteLength;
    if (next === size || Math.floor(next / 1048576) !== Math.floor(offset / 1048576)) {
      progress({ loaded: next, size });
    }
    offset = next;
  }
  if (offset !== size) throw new Error('Incomplete resources. Rebuild the local asset pack.');
  offset = 0;
  return manifest.map(([path, length]) => {
    const start = offset;
    offset += length;
    return [path, bytes.subarray(start, offset)];
  });
}
