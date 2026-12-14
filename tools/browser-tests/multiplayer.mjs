// A real WASM player joins a throwaway loopback-only Horizon world. No account,
// external server, launcher, credentials or existing save is involved.
import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { createHash, randomBytes, X509Certificate } from 'node:crypto';
import { request } from 'node:http';
import { createServer } from 'node:https';
import { once } from 'node:events';
import { mkdtempSync, readFileSync, rmSync, watch, writeFileSync } from 'node:fs';
import { createConnection, createServer as createListener } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { chromium } from 'playwright-core';

const root = join(import.meta.dirname, '../..');
const scratch = mkdtempSync(join(tmpdir(), 'hz-mp-'));
const socket = join(scratch, 'control.sock');
const env = {
  ...process.env, HORIZON_TEST_LOOPBACK: '1', HORIZON_BROWSER_PORT: '0',
  HORIZON_LAUNCHER_NO_SELF_UPDATE: '1', HORIZON_NO_AUDIO: '1',
};
for (const key of ['HORIZON_HOME', 'HORIZON_LAUNCHER_HOME', 'XDG_CONFIG_HOME', 'XDG_DATA_HOME']) {
  env[key] = mkdtempSync(join(scratch, key));
}
for (const key of ['ORIGIN', 'CLIENT_ID', 'CLIENT_SECRET', 'INVITES', 'LIMIT']) {
  delete env['HORIZON_BROWSER_' + key];
}
delete env.HORIZON_SESSION_FILE;
delete env.HORIZON_ACCOUNT_SESSIONS;

function control(command) {
  return new Promise((resolve, reject) => {
    const stream = createConnection(socket, () => stream.write(command + '\n'));
    stream.setTimeout(150000, () => stream.destroy(Error('Host timed out')));
    stream.on('error', reject);
    let text = '';
    stream.on('data', bytes => {
      text += bytes;
      if (!text.includes('\n')) return;
      stream.destroy();
      try {
        const result = JSON.parse(text);
        if (result.error) throw Error(result.error);
        resolve(result);
      } catch (error) { reject(error); }
    });
    stream.on('end', () => reject(Error('Host ended the control session')));
  });
}

async function stop(child) {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  const exited = once(child, 'exit');
  child.kill();
  await exited;
}

const online = process.argv.includes('--online-fixture');
const front = online && new URL(env.HORIZON_TEST_FRONT);
const deviceProxy = online && front.protocol === 'https:';
const gameLink = online ? env.HORIZON_TEST_GAME_LINK || '' : '';
const player = online ? 'Alex' : 'BrowserTest';
const hosted = process.argv.includes('--hosted');
const pair = process.argv.includes('--pair');
let host, bridge, browser, assets, proxy, bridgePort;
const codes = new Map();
const flags = ['--enable-gpu', '--enable-features=Vulkan', '--mute-audio'];

async function startAssets(port, backend) {
  const args = ['tools/browser.py', 'serve', '--port', String(port)];
  if (backend) args.push('--bridge-port', String(backend));
  assets = spawn('python3', args, { cwd: root, env, stdio: ['ignore', 'pipe', 'inherit'] });
  const [line] = await Promise.race([once(assets.stdout, 'data'),
    once(assets, 'exit').then(() => { throw Error('Static host failed'); })]);
  return Number(String(line).match(/localhost:(\d+)/)[1]);
}

// Exercise secure cookies and WSS behind a TLS terminator. Only this test
// browser trusts the throwaway certificate. Keep the static files separate.
async function setupProxy(port = 0) {
  const cert = join(scratch, 'cert.pem'), key = join(scratch, 'key.pem');
  execFileSync('openssl', ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
    '-subj', '/CN=localhost', '-addext', 'subjectAltName=DNS:localhost', '-out', cert,
    '-keyout', key], { stdio: 'ignore' });
  const publicKey = new X509Certificate(readFileSync(cert)).publicKey;
  flags.push('--ignore-certificate-errors-spki-list=' + createHash('sha256')
    .update(publicKey.export({ type: 'spki', format: 'der' })).digest('base64'));
  const assetPort = await startAssets(0);
  const routes = new Set(['/login', '/logout', '/callback', '/device', '/session', '/pack']);
  proxy = createServer({ cert: readFileSync(cert), key: readFileSync(key) }, (req, res) => {
    const path = req.url.split('?')[0];
    const dynamic = routes.has(path);
    const headers = { ...req.headers };
    if (!dynamic) {
      headers.host = 'localhost:' + assetPort;
      delete headers.cookie;
    }
    const upstream = request({ host: '127.0.0.1', port: dynamic ? bridgePort : assetPort,
      method: req.method, path: path === '/' ? '/launcher.html' + req.url.slice(1) : req.url, headers }, response => {
      res.writeHead(response.statusCode, response.headers);
      response.pipe(res);
    });
    upstream.on('error', () => res.writeHead(503).end());
    req.pipe(upstream);
  });
  proxy.on('upgrade', (req, socket, head) => {
    if (req.url.split('?')[0] !== '/socket') return socket.destroy();
    const upstream = createConnection(bridgePort, '127.0.0.1');
    upstream.on('error', () => socket.destroy());
    socket.on('error', () => upstream.destroy());
    socket.on('close', () => upstream.destroy());
    upstream.write('GET ' + req.url + ' HTTP/1.1\r\n' + Object.entries(req.headers)
      .map(([key, value]) => key + ': ' + value).join('\r\n') + '\r\n\r\n');
    upstream.write(head);
    socket.pipe(upstream).pipe(socket);
  });
  proxy.listen(port, '127.0.0.1');
  await once(proxy, 'listening');
  env.HORIZON_BROWSER_ORIGIN = 'https://localhost:' + proxy.address().port;
  if (online) return;
  env.HORIZON_BROWSER_INVITES = join(scratch, 'invites');
  for (const name of ['BrowserTest', 'SecondTest']) codes.set(name, randomBytes(24).toString('hex'));
  writeFileSync(env.HORIZON_BROWSER_INVITES, [...codes].map(p => p.join(' ')).join('\n'), { mode: 0o600 });
}

// Wait for a rendered, enabled game button: light label over the grey
// vanilla button texture. The first presented frame is the loading screen.
async function waitForButton(page, x, y) {
  await page.waitForFunction(([x, y]) => {
    const canvas = document.querySelector('#game');
    if (!canvas || document.querySelector('#reload')?.hidden === false) return true;
    const surface = new OffscreenCanvas(160, 36);
    const ctx = surface.getContext('2d');
    ctx.drawImage(canvas, x - 80, y - 18, 160, 36, 0, 0, 160, 36);
    const pixels = ctx.getImageData(0, 0, 160, 36).data;
    let gray = 0, white = 0;
    for (let i = 0; i < pixels.length; i += 4) {
      const r = pixels[i], g = pixels[i + 1], b = pixels[i + 2];
      if (r > 230 && g > 230 && b > 230) white++;
      if (r > 85 && r < 170 && Math.abs(r - g) < 5 && Math.abs(r - b) < 5) gray++;
    }
    return gray > 2600 && white > 100;
  }, [x, y], { timeout: 90000, polling: 150 });
  assert.equal(await page.locator('#reload').isVisible(), false, await page.locator('#status').textContent());
}

async function button(page, x, y) {
  await waitForButton(page, x, y);
  await page.mouse.click(x, y);
}

const problems = [];
async function joinGame(page, origin, name, port) {
  const problem = message => problems.push(`${name}: ${message}`);
  page.on('pageerror', error => problem(error.message));
  page.on('crash', () => problem('Renderer crashed'));
  page.on('console', m => {
    if (m.type() === 'error') problem(m.text());
    if (process.env.DEBUG_BRIDGE) console.log(m.type(), m.text().slice(0, 300));
  });
  if (process.env.DEBUG_BRIDGE) page.on('websocket', ws => {
    console.log('opened', ws.url());
    ws.on('close', () => console.log('socket closed'));
  });
  page.on('request', request => {
    const url = new URL(request.url());
    if (gameLink && (url.search.includes('launch=') || url.hash)) problem('Game link leaked');
    if (online && url.origin === new URL(env.HORIZON_API_DISCOVERY).origin) return;
    if (url.origin !== origin && url.protocol !== 'blob:') problem(request.url());
  });
  // A truncated session response must leave the private link usable on retry.
  if (gameLink) await page.route('**/session', route => route.fulfill({ body: '{' }), { times: 1 });
  await page.goto(origin + gameLink);
  if (online) {
    if (gameLink) await page.getByText('Try again', { exact: true }).click();
    else await page.getByRole('button', { name: 'Sign in with Microsoft' }).click();
    if (deviceProxy) {
      await page.getByText('TEST-CODE').waitFor();
      assert.equal(await page.getByRole('link', {name:'Open Microsoft sign-in'}).getAttribute('href'),
        'https://www.microsoft.com/link');
    }
    await page.getByText('Signed in as ' + name).waitFor();
    assert.equal(page.url(), origin + '/');
  } else if (hosted) {
    await page.getByLabel('Private access code').fill(codes.get(name));
    await page.getByRole('button', { name: 'Use invitation' }).click();
    await page.getByText('Signed in as ' + name).waitFor();
  } else {
    await page.getByLabel('Player name').fill(name);
    await page.getByRole('button', { name: 'Continue as guest' }).click();
  }
  if (hosted || deviceProxy) {
    const [cookie] = await page.context().cookies();
    assert.equal(cookie.name, '__Host-horizon-session');
    assert.ok(cookie.secure && cookie.httpOnly);
  }
  const play = page.getByRole('link', { name: 'Play', exact: true });
  await play.waitFor();
  assert.equal(await page.locator('select').count(), 0);
  await play.click();
  await page.waitForURL(origin + '/index.html?online');
  await page.waitForFunction(() => document.querySelector('#loading')?.hidden ||
    document.querySelector('#reload')?.hidden === false, undefined, { timeout: 90000 });
  await button(page, 640, 670); // First-launch accessibility prompt.
  await button(page, 640, 425); // Multiplayer.
  await button(page, 400, 564); // Proceed through the online warning.
  await button(page, 943, 593); // Add Server.
  // The edit screen opens with the address focused. Its pack button is
  // visible before Done becomes enabled, even on a slow second client.
  await waitForButton(page, 640, 426);
  await page.keyboard.type('127.0.0.1:' + port);
  // Done saves servers.dat and schedules a status ping.
  await Promise.all([
    page.waitForEvent('websocket', {
      predicate: socket => new URL(socket.url()).searchParams.get('port') === String(port),
      timeout: 90000,
    }),
    button(page, 640, 555),
  ]);
  await page.mouse.click(490, 150);
  await button(page, 325, 593); // Join Server.
  console.log('Added and joined a server from the in-game Multiplayer screen.');
}

const watcher = watch(scratch);
try {
  const ready = new Promise(resolve => watcher.on('change', (_, name) => {
    if (name === 'control.sock') resolve();
  }));
  const sessionFile = join(scratch, 'host.json');
  if (online) {
    assert.match(env.HORIZON_API_DISCOVERY, /^http:\/\/127\.0\.0\.1:\d+\/discovery$/);
    assert.match(env.HORIZON_TEST_ORIGIN, /^http:\/\/127\.0\.0\.1:\d+$/);
    writeFileSync(sessionFile, JSON.stringify({ name: 'Host', access_token: 'fixture-host',
      uuid: '724ca488bcd24f9580062ef81b991d2b' }), { mode: 0o600 });
  }
  host = spawn(process.env.HORIZON_TEST_CLIENT ?? join(root, 'target/debug/horizon-client'), [
    '--headless', '--offscreen', '--no-pause', '--control-socket', socket,
    ...(online ? ['--session-file', sessionFile] : []),
    '--resources', join(root, '.local/horizon-client/26.3'), '--game-dir', scratch,
    '--world', 'Bridge', '--seed', '5', '--creative', '--render-distance', '4', '--name', 'Host',
  ], { cwd: scratch, env, stdio: 'inherit' });
  await Promise.race([ready, once(host, 'exit').then(() => { throw Error('Host exited before startup'); })]);
  await control('wait-for loaded --timeout 120');
  const { port } = await control('lan open ' + (online ? env.HORIZON_TEST_PORT : '0'));
  if (online) {
    bridgePort = Number(new URL(env.HORIZON_TEST_ORIGIN).port);
    // The TLS proxy publishes its origin after the private asset host binds.
    if (deviceProxy) await setupProxy(Number(front.port));
    else env.HORIZON_BROWSER_ORIGIN = front.origin;
  } else {
    if (hosted) {
      await setupProxy();
    } else {
      const listener = createListener().listen(0, '127.0.0.1');
      await once(listener, 'listening');
      env.HORIZON_BROWSER_ORIGIN = 'http://localhost:' + listener.address().port;
      listener.close();
    }
    bridge = spawn(process.env.HORIZON_TEST_BRIDGE ?? join(root, 'web/bridge/target/debug/horizon-browser-bridge'),
      [...(hosted ? [] : ['--guest']), '127.0.0.1:' + port],
      { cwd: scratch, env, stdio: ['ignore', 'pipe', 'inherit'] });
    const [line] = await Promise.race([
      once(bridge.stdout, 'data'),
      once(bridge, 'exit').then(() => { throw Error('Bridge failed to start'); }),
    ]);
    bridgePort = Number(String(line).match(/127\.0\.0\.1:(\d+)/)[1]);
  }
  const origin = env.HORIZON_BROWSER_ORIGIN;
  if (!proxy) await startAssets(new URL(origin).port, bridgePort);
  browser = await chromium.launch({
    executablePath: process.env.CHROME_BINARY, env, headless: true, args: flags,
  });
  const context = await browser.newContext({ viewport: { width: 1280, height: 720 } });
  const downloads = { startup: 0, optional: 0, groups: 0 };
  if (process.env.DEBUG_BRIDGE) context.on('response', response => {
    const { pathname } = new URL(response.url());
    const count = Number(response.headers()['content-length'] ?? 0);
    if (['/horizon.wasm', '/resources.bin', '/resources.json'].includes(pathname)) {
      downloads.startup += count;
    } else if (pathname.startsWith('/media/')) {
      downloads.optional += count;
      downloads.groups++;
    }
  });
  const page = await context.newPage();
  await joinGame(page, origin, player, port);
  assert.deepEqual(problems, []);
  const guest = guests => guests.find(g => g.name === player);
  // The loading screen is itself the first WebGPU frame. Wait for a
  // server-side PlayerLoaded acknowledgement before sending input.
  async function waitForPlayer(ready, timeout = 15000, client = page) {
    const end = Date.now() + timeout;
    do {
      const { guests } = await control('lan status');
      const first = guest(guests);
      if (ready(first, guests)) return first;
      assert.deepEqual(problems, []);
      if (await client.locator('#reload').isVisible()) throw Error(await client.locator('#status').textContent());
      await control('wait 4');
    } while (Date.now() < end);
    throw Error('Timed out waiting for player state: ' + JSON.stringify(await control('lan status')));
  }
  await waitForPlayer(p => p?.loaded, 90000);
  // LAN spawn is randomized. Give the player a clear runway above the trees.
  await control('command fill -8 95 -8 8 95 8 minecraft:stone');
  await control('command tp ' + player + ' 0.5 96 0.5 0 0');
  await waitForPlayer(p => p?.position[1] === 96);
  await control('wait 10');
  const start = guest((await control('lan status')).guests).position;
  if (!await page.evaluate(() => !!document.pointerLockElement)) await page.mouse.click(640, 360);
  await page.waitForFunction(() => !!document.pointerLockElement);
  // A fresh windowed game must accept jump while sprint and forward are
  // both held, before the player ever toggles fullscreen or keyboard lock.
  assert.equal(await page.evaluate(() => !!document.fullscreenElement), false);
  await page.keyboard.down('w');
  await page.keyboard.down('ControlLeft');
  await waitForPlayer(p => p && p.position[2] > start[2] + 1);
  await page.keyboard.down('Space');
  const jumped = await waitForPlayer(p => p && p.position[1] > start[1] + 0.5);
  await page.keyboard.up('Space');
  await page.keyboard.up('ControlLeft');
  await page.keyboard.up('w');
  console.log('Host observed a windowed sprint jump', start, 'to', jumped.position);
  if (process.env.DEBUG_BRIDGE) console.log('Asset response bytes through first movement', downloads);
  if (pair) {
    // Independent cookies and IndexedDB, like two visitors to one deployment.
    const other = await browser.newContext({ viewport: { width: 1280, height: 720 } });
    const second = await other.newPage();
    await joinGame(second, origin, 'SecondTest', port);
    await waitForPlayer((first, guests) => {
      assert.ok(first?.loaded, 'First guest disconnected');
      return guests.some(g => g.name === 'SecondTest' && g.loaded);
    }, 90000, second);
    console.log('Two distinct WASM players joined the same world.');
  }
  const launcher = await context.newPage();
  await launcher.goto(origin);
  await launcher.getByRole('button', { name: hosted || online ? 'Sign out' : 'Change name' }).click();
  if (gameLink) {
    await launcher.getByText(/Open the private game link/).waitFor();
    const replay = await browser.newPage();
    await replay.goto(origin + gameLink);
    await replay.getByRole('alert').filter({ hasText: /expired/ }).waitFor();
    await replay.close();
  } else if (online) await launcher.getByRole('button', { name: 'Sign in with Microsoft' }).waitFor();
  else await launcher.getByLabel(hosted ? 'Private access code' : 'Player name').waitFor();
  await launcher.goto(origin + '/index.html?online');
  await launcher.getByRole('alert').filter({ hasText: /expired/ }).waitFor({ timeout: 5000 });
  await waitForPlayer(player => !player);
  if (pair) {
    assert.ok((await control('lan status')).guests.some(g => g.name === 'SecondTest' && g.loaded));
  }
  assert.deepEqual(problems, []);
  console.log('Browser join, movement and sign-out passed.');
  if (bridge) {
    for (const profile of browser.contexts()) await profile.close();
    await stop(bridge);
    const offline = await browser.newPage({ viewport: { width: 1280, height: 720 } });
    await offline.goto(origin + '/index.html?online');
    await offline.getByRole('heading', { name: 'Multiplayer unavailable' }).waitFor();
    const requests = [];
    offline.on('request', req => requests.push(new URL(req.url()).pathname));
    await offline.getByRole('link', { name: 'Play offline' }).click();
    await offline.waitForURL(origin + '/index.html?offline');
    await offline.waitForFunction(() => document.querySelector('#loading')?.hidden, undefined, { timeout: 90000 });
    await button(offline, 640, 670);
    assert.ok(requests.includes('/horizon.wasm'));
    assert.ok(!requests.includes('/session'));
    console.log('Offline game started with the bridge stopped.');
  }
} finally {
  watcher.close();
  await browser?.close();
  proxy?.close();
  await stop(assets);
  await stop(bridge);
  await stop(host);
  rmSync(scratch, { recursive: true, force: true });
}
