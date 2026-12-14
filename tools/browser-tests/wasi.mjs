// node tools/browser-tests/wasi.mjs [--large]
// Needs Rust with wasm32-wasip1-threads and a Playwright Chromium install or CHROME_BINARY.
// All requests are fulfilled in process. No backend, user profile or game resources.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { withBrowser } from './fixture.mjs';

const temp = mkdtempSync(join(tmpdir(), 'horizon-wasi-'));
const guest = join(temp, 'guest.wasm');
try {
  execFileSync(process.env.RUSTC || 'rustc', [
    '--edition=2024', '--target=wasm32-wasip1-threads',
    '-C', 'link-arg=--max-memory=4294967296', '-O',
    join(import.meta.dirname, 'wasi.rs'), '-o', guest,
  ], { stdio: 'inherit' });
  const music = 'a'.repeat(64), unused = 'b'.repeat(64), retry = 'c'.repeat(64);
  const large = process.argv.includes('--large');
  const mediaBytes = (large ? 20 : 4) << 20;
  const files = new Map([
    ['/resources.json', ['application/json', JSON.stringify([
      ['other', 3], [music + '.bin', 7, [['hit.ogg', 3], ['music.ogg', 4]]],
      ['test', 5], [unused + '.bin', mediaBytes, [['unused.ogg', 4], ['long.ogg', mediaBytes - 4]]],
      [retry + '.bin', 4, [['retry.ogg', 4]]],
    ])]],
    [`/media/${music}.bin`, ['application/octet-stream', 'hitsong', { 'Cache-Control': 'private, immutable' }]],
    [`/media/${retry}.bin`, ['application/octet-stream', 'sho']],
    ['/resources.bin', ['application/octet-stream', 'abcasse']],
    ['/guest.wasm', ['application/wasm', readFileSync(guest)]],
    ['/guest.js', ['text/javascript', `
      import { createWasi, WasiExit } from '/wasi/index.js';
      self.onmessage = async ({ data: { memory, connection, pack, module, args, env, thread } }) => {
        try {
          const spawn = arg => {
            postMessage({ spawn: arg });
            return 2;
          };
          const imports = createWasi({ memory, connection, pack, args, env, spawn });
          if (args[1] === 'rename') {
            // Change only the timestamp before the region's tail has been read.
            // The retry must preserve the pages that rename and resume will use.
            const wasi = imports.wasi_snapshot_preview1;
            const name = new TextEncoder().encode('game/saves/Overworld ☁/region.mca');
            new Uint8Array(memory.buffer).set(name);
            if (wasi.path_filestat_set_times(3, 0, 0, name.length, 0n, 1n, 4)) {
              throw Error('Failed to change region timestamp');
            }
          }
          const instance = await WebAssembly.instantiate(module, { env: { memory }, ...imports });
          if (thread !== undefined) instance.exports.wasi_thread_start(2, thread);
          else instance.exports._start();
        } catch (e) {
          if (!(e instanceof WasiExit && e.code === 0)) return postMessage({ error: e.stack });
        }
        if (thread === undefined) postMessage({ done: true });
      };
    `]],
  ]);
  await withBrowser(files, async page => {
    // The writer can shut down a shared socket between two reads of the
    // server's final message. The reader still owns the unread bytes.
    await page.routeWebSocket('**/socket?*', socket => {
      socket.send(Buffer.from('bye'));
      socket.close();
    });
    assert.equal(await page.evaluate(async () => {
      const { network } = await import('/wasi/network.js');
      const memory = new WebAssembly.Memory({ initial: 1 });
      const net = network(memory);
      const id = await net('connect', 0, 0, 25565, 5000);
      if (await net('receive', id, 0, 1, 5000) !== 1) throw Error('Missing first byte');
      net('shutdown', id);
      if (net('send', id, 0, 1) >= 0) throw Error('Write after shutdown');
      const count = await net('receive', id, 1, 8, 5000);
      if (await net('receive', id, 9, 1, 5000) !== 0) throw Error('Missing EOF');
      net('close', id);
      return new TextDecoder().decode(new Uint8Array(memory.buffer, 0, 1 + count));
    }), 'bye');
    // The 4 MiB optional group and a 3 MiB write fit separately. The
    // large run needs room for its own 20 MiB region exercise instead.
    if (!large) {
      const session = await page.context().newCDPSession(page);
      await session.send('Storage.overrideQuotaForOrigin', { origin: 'https://localhost', quotaSize: 5 << 20 });
    }
    await page.context().route('**/pack', route => {
      const request = route.request();
      if (request.method() !== 'POST') return route.abort();
      const url = request.postData();
      if (url === 'https://packs.test/timeout') return;
      const failure = /^https:\/\/packs\.test\/(401|413|429|502)$/.exec(url);
      if (failure) return route.fulfill({ status: Number(failure[1]), body: '' });
      if (url !== 'https://packs.test/game.zip') return route.abort();
      return route.fulfill({ contentType: 'application/zip', body: 'PK\x03\x04test' });
    });
    // TransformStream produces an ordinary stream, as a service worker can.
    // An empty chunk must not end either the asset or server pack download.
    const worker = files.get('/wasi/worker.js');
    files.set('/wasi/worker.js', [worker[0], `
      const request = self.fetch.bind(self);
      self.fetch = async (...args) => {
        const reply = await request(...args);
        if (!['/pack', '../resources.bin'].includes(args[0]) || !reply.ok) return reply;
        const body = reply.body.pipeThrough(new TransformStream({
          transform(chunk, controller) {
            controller.enqueue(new Uint8Array());
            controller.enqueue(chunk);
          }
        }));
        return new Response(body, reply);
      };
    ` + worker[1]]);
    const tracks = [];
    page.on('request', request => {
      if (request.url().includes('/media/')) tracks.push(new URL(request.url()).pathname);
    });
    page.on('response', response => {
      if (response.url().endsWith(`/media/${retry}.bin`)) {
        files.set(`/media/${retry}.bin`, ['application/octet-stream', 'full', { 'Cache-Control': 'no-store' }]);
      }
    });
    const run = mode => page.evaluate(async ({ mode, large }) => {
      const { startFileSystem } = await import('/wasi/index.js');
      const module = await WebAssembly.compileStreaming(fetch('/guest.wasm'));
      const memory = new WebAssembly.Memory({ initial: 64, maximum: 65536, shared: true });
      const downloads = [], errors = [];
      const options = { memory, multiplayer: mode === 'create', database: 'wasi-fixture',
        onDownload: file => downloads.push(file), onError: error => errors.push(error) };
      const fs = await startFileSystem(options);
      const workers = [];
      try {
        await fs.preload();
        const entries = JSON.parse(new TextDecoder().decode(fs.index));
        const [, offset, size] = entries.find(([path]) => path === 'test');
        const [, deferred] = entries.find(([path]) => path === 'unused.ogg');
        if (offset !== 3 || size !== 5 || deferred !== null) throw Error('Wrong packed or deferred asset');
        const second = await startFileSystem(options).catch(error => {
          if (!error.message.includes('already open')) throw error;
        });
        if (second) throw Error('Two writers opened the same save database');
        await new Promise((resolve, reject) => {
          const timeout = setTimeout(() => reject(Error(`WASI ${mode} timed out`)), 30000);
          const start = thread => {
            const worker = new Worker('/guest.js', { type: 'module' });
            workers.push(worker);
            const connection = fs.connect();
            const env = large ? { TEST_HIGH_POINTERS: '1' } : {};
            worker.onerror = event => reject(Error(event.message));
            worker.onmessage = ({ data }) => {
              if (data.error) reject(Error(data.error));
              else if ('spawn' in data) start(data.spawn);
              else if (data.done) {
                clearTimeout(timeout);
                resolve();
              }
            };
            worker.postMessage({ module, memory, connection, pack: fs.pack, args: ['fixture', mode], env, thread }, [connection.port]);
          };
          start();
        });
        if (mode === 'create') {
          const [image] = downloads;
          if (downloads.length !== 1 || image.name !== 'test.png' || image.type !== 'image/png' ||
              image.size !== 100001 || !(await image.bytes()).every(byte => byte === 17)) {
            throw Error('Invalid screenshot download');
          }
        }
      } finally {
        for (const worker of workers) worker.terminate();
        // The first page goes away without an explicit flush, like a reload.
        if (mode !== 'create') await fs.close();
      }
      if (mode === 'rename' && errors[0]?.message.includes('IndexedDB transaction aborted')) errors.shift();
      if (errors.length) throw errors[0];
    }, { mode, large });
    // A truncated download must fail before the client starts and leave the
    // save database available for a retry with the complete pack.
    await assert.rejects(run('create'), /Incomplete resources/);
    files.set('/resources.bin', ['application/octet-stream', 'abcasset']);
    await run('create');
    assert.deepEqual(tracks, [`/media/${music}.bin`, `/media/${retry}.bin`, `/media/${retry}.bin`]);
    tracks.length = 0;
    files.set(`/media/${unused}.bin`, [
      'application/octet-stream', Buffer.alloc(mediaBytes, 'more'), { 'Cache-Control': 'private, immutable' },
    ]);
    await page.reload();
    // Abort one real IndexedDB transaction after its writes have been queued.
    files.set('/wasi/worker.js', [worker[0], `
      const transaction = IDBDatabase.prototype.transaction;
      IDBDatabase.prototype.transaction = function (...args) {
        const tx = transaction.apply(this, args);
        if (tx.mode === 'readwrite') {
          IDBDatabase.prototype.transaction = transaction;
          queueMicrotask(() => tx.abort());
        }
        return tx;
      };
    ` + worker[1]]);
    await run('rename');
    files.set('/wasi/worker.js', worker);
    assert.deepEqual(tracks.sort(), [`/media/${music}.bin`, `/media/${unused}.bin`, `/media/${retry}.bin`]);
    // Both groups must still be readable after reclaiming space for a save.
    tracks.length = 0;
    files.delete(`/media/${music}.bin`);
    files.delete(`/media/${unused}.bin`);
    await page.reload();
    await run('resume');
    assert.deepEqual(tracks, [`/media/${retry}.bin`]);

    // Cancelling startup must release the profile for a retry. Closing that
    // retry must settle its preload even if a media download never finishes.
    await page.context().route(`**/media/${retry}.bin`, () => {});
    await page.evaluate(async () => {
      const { startFileSystem } = await import('/wasi/index.js');
      const memory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
      const errors = [];
      const options = { memory, database: 'wasi-fixture', onError: error => errors.push(error) };
      const launch = new AbortController();
      const cancelled = await startFileSystem({
        ...options, signal: launch.signal, onProgress: () => launch.abort(),
      }).catch(error => error);
      if (cancelled.name !== 'AbortError') throw Error('Mount did not cancel');
      const fs = await startFileSystem(options);
      let interrupted = false;
      fs.preload().catch(() => { interrupted = true; });
      const closing = fs.close();
      window.dispatchEvent(new Event('pagehide'));
      await closing;
      if (!interrupted) throw Error('Preload still pending after close');
      if (errors.length) throw errors[0];
    });
  });
  console.log('Browser WASI threads and save reload passed');
} finally {
  rmSync(temp, { recursive: true, force: true });
}
