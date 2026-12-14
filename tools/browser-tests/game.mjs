// node tools/browser-tests/game.mjs [--direct | --copy] after tools/browser.py build.
// Exercise the installed WebAssembly and private resources in a fresh profile.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { chromium } from 'playwright-core';

const scratch = mkdtempSync(join(tmpdir(), 'horizon-game-'));
const env = { ...process.env, HORIZON_LAUNCHER_NO_SELF_UPDATE: '1', HORIZON_NO_AUDIO: '1' };
delete env.HORIZON_BROWSER_ORIGIN;
for (const key of ['HORIZON_HOME', 'HORIZON_LAUNCHER_HOME', 'XDG_CONFIG_HOME', 'XDG_DATA_HOME']) {
  env[key] = mkdtempSync(join(scratch, key));
}
const display = process.argv.includes('--direct') ? '&display=direct' :
  process.argv.includes('--copy') ? '&display=copy' : '';
const problems = [];
let host, origin, context, page;

async function serve() {
  host = spawn('python3', ['tools/browser.py', 'serve', '--port', origin?.port ?? '0'], {
    cwd: new URL('../../', import.meta.url), env, stdio: ['ignore', 'pipe', 'pipe'],
  });
  let logs = '';
  host.stderr.on('data', chunk => { logs += chunk; });
  const [line] = await Promise.race([
    once(host.stdout, 'data'),
    once(host, 'exit').then(code => { throw Error(`Static host exited ${code}: ${logs}`); }),
  ]);
  const address = new URL(String(line).match(/http:\/\/localhost:\d+\//)[0]);
  if (origin) assert.equal(address.origin, origin.origin);
  origin = address;
}

async function stopHost() {
  if (!host || host.exitCode !== null || host.signalCode !== null) return;
  const exited = once(host, 'exit');
  host.kill();
  await exited;
  host = undefined;
}

// Canvas controls become interactive only once the game finishes loading.
// The browser also needs a fresh gesture to capture the pointer.
async function clickUntil(x, y, ready) {
  const timer = setInterval(() => page.mouse.click(x, y).catch(() => {}), 1000);
  try {
    await page.waitForFunction(ready);
  } finally {
    clearInterval(timer);
  }
}

// A compositor can lose the canvas even while the game advances and plays audio.
function hasPicture(minColors = 32) {
  const ctx = new OffscreenCanvas(32, 18).getContext('2d', { willReadFrequently: true });
  ctx.drawImage(document.querySelector('#game'), 0, 0, 32, 18);
  const pixels = ctx.getImageData(0, 0, 32, 18).data;
  return new Set(new Uint32Array(pixels.buffer)).size > minColors;
}

async function enterWorld(reload) {
  await serve();
  await page.context().setOffline(false);
  if (reload) await page.reload();
  else await page.goto(origin + '?world=Browser&seed=42&creative' + display);
  await page.waitForFunction(() => document.querySelector('#loading').hidden ||
    !document.querySelector('#reload').hidden);
  assert.equal(await page.locator('#reload').isVisible(), false, await page.locator('#status').textContent());
  await page.context().setOffline(true);
  await stopHost();
  assert.equal(await page.evaluate(() => navigator.onLine), false);
  console.log('Static host stopped. Waiting for the offline world.');
  await clickUntil(640, 360, () => document.pointerLockElement || !document.querySelector('#reload').hidden);
  assert.ok(await page.evaluate(() => !!document.pointerLockElement), await page.locator('#status').textContent());
  await page.waitForFunction(hasPicture, undefined, { timeout: 15000, polling: 200 });
}

// F3+C copies a teleport command with the player's actual coordinates.
async function location() {
  await page.evaluate(() => { window.copied = ''; });
  await page.keyboard.press('F3+c');
  await page.waitForFunction(() => window.copied, undefined, { timeout: 10000 });
  const text = await page.evaluate(() => window.copied);
  assert.match(text, /^\/execute in minecraft:overworld run tp @s /);
  const xyz = text.split(' ').slice(-5, -2).map(Number);
  assert.ok(xyz.every(Number.isFinite));
  return xyz;
}

async function screenshot() {
  const download = page.waitForEvent('download', { timeout: 15000 });
  await page.keyboard.press('F2');
  const png = readFileSync(await (await download).path());
  assert.equal(png.subarray(0, 8).toString('hex'), '89504e470d0a1a0a');
  assert.equal(png.readUInt32BE(16), 1280);
  assert.equal(png.readUInt32BE(20), 720);
}

// Exercise the browser's navigation event without discarding the offline page.
function canLeave() {
  return window.dispatchEvent(new Event('beforeunload', { cancelable: true }));
}

try {
  // A real disk-backed profile can persist the large resource pack.
  // The temporary directory keeps it separate from the player's browser.
  context = await chromium.launchPersistentContext(join(scratch, 'profile'), {
    viewport: { width: 1280, height: 720 },
    executablePath: process.env.CHROME_BINARY,
    env, headless: true, args: ['--enable-gpu', '--enable-features=Vulkan', '--mute-audio'],
  });
  context.setDefaultTimeout(120000);
  const transfers = new Map([['/horizon.wasm', []], ['/resources.bin', []]]);
  context.on('response', response => {
    transfers.get(new URL(response.url()).pathname)?.push(response.status());
  });
  await context.addInitScript(() => {
    // Observe browser output without touching the user's clipboard or speakers.
    navigator.clipboard.writeText = async text => { window.copied = text; };
    const connect = AudioNode.prototype.connect;
    AudioNode.prototype.connect = function (to, ...args) {
      if (to === this.context.destination) {
        const meter = this.context.createAnalyser();
        const samples = new Float32Array(meter.fftSize);
        connect.call(this, meter);
        const check = () => {
          meter.getFloatTimeDomainData(samples);
          if (samples.some(v => Math.abs(v) > 0.0001)) window.heardAudio = true;
          else requestAnimationFrame(check);
        };
        check();
      }
      return connect.call(this, to, ...args);
    };
  });
  context.on('request', request => {
    const url = new URL(request.url());
    if (url.origin !== origin.origin || (!host && url.protocol !== 'blob:')) problems.push(request.url());
  });
  page = await context.newPage();
  page.on('websocket', socket => problems.push(socket.url()));
  page.on('crash', () => problems.push('Renderer crashed'));
  page.on('pageerror', error => problems.push(error.message));
  page.on('console', m => { if (m.type() === 'error') problems.push(m.text()); });

  // Hold one translation back on the cold launch. The renderer can draw,
  // but the page must not promise offline play or open a save yet.
  let drewWhileLoading = false;
  await context.route('**/media/*.json', async route => {
    try {
      await page.waitForFunction(hasPicture, 1, { timeout: 20000, polling: 200 });
      drewWhileLoading = await page.locator('#loading').isVisible();
      assert.ok(await page.evaluate(canLeave), 'World opened before offline downloads finished');
    } catch (error) {
      problems.push(error.message);
    } finally {
      await route.continue();
    }
  }, { times: 1 });
  await enterWorld(false);
  assert.ok(drewWhileLoading, 'Expected the renderer to start before offline downloads finished');
  assert.equal(await page.evaluate(canLeave), false, 'Closing an active world should warn about unsaved changes');
  await page.keyboard.press('F11');
  await page.waitForFunction(() => document.fullscreenElement === document.querySelector('#game'));
  const spawnPosition = await location();
  await page.keyboard.down('ControlLeft');
  await page.keyboard.down('w');
  await page.waitForTimeout(800);
  await page.keyboard.up('ControlLeft');
  // A busy worker can batch a timed press and release into one frame.
  // F3+C confirms it processed Ctrl+W. Keep walking for a few ticks.
  await location();
  await page.waitForTimeout(600);
  await page.keyboard.up('w');
  const start = await location();
  assert.ok(start[2] > spawnPosition[2] + 0.5, 'Fullscreen Ctrl+W did not move forward');
  await page.keyboard.press('Escape');
  await page.waitForFunction(() => !document.pointerLockElement);
  assert.ok(await page.evaluate(() => !!document.fullscreenElement), 'Pause exited fullscreen');
  await page.keyboard.press('Escape');
  await page.waitForFunction(() => document.pointerLockElement);
  await page.keyboard.press('F11');
  await page.waitForFunction(() => !document.fullscreenElement);
  await page.keyboard.press('a', { delay: 950 });
  await page.waitForTimeout(600); // Let walking momentum settle before saving.
  const moved = await location();
  console.log('Offline movement', start, 'to', moved);
  const horizontal = (a, b) => Math.hypot(a[0] - b[0], a[2] - b[2]);
  assert.ok(horizontal(start, moved) > 1, 'Strafing did not move the player');

  await page.keyboard.press('Escape');
  await page.waitForFunction(() => !document.pointerLockElement);
  await page.mouse.click(630, 522); // Save and Quit to Title.
  await page.waitForFunction(canLeave, undefined, { timeout: 30000, polling: 150 });
  await clickUntil(800, 646, () => !document.querySelector('#reload').hidden); // Quit Game.
  assert.equal(await page.locator('#status').textContent(), 'Game closed');
  assert.ok(await page.evaluate(() => window.heardAudio), 'Audio output stayed silent');
  assert.deepEqual(problems, []);

  await enterWorld(true);
  for (const [asset, statuses] of transfers) {
    assert.deepEqual(statuses, [200, 304], `Expected the second launch to revalidate ${asset}`);
  }
  const restored = await location();
  console.log('Restored position', restored);
  assert.ok(horizontal(moved, restored) < 0.5, 'Reload did not restore the saved position');
  await screenshot();
  assert.deepEqual(problems, []);
  if (process.argv.includes('--copy')) {
    // The worker waiting for this frame must still run the closing save.
    await page.evaluate(() => {
      CanvasRenderingContext2D.prototype.putImageData = () => { throw Error('Lost drawing surface'); };
    });
    await page.locator('#reload').waitFor({ timeout: 30000 });
    assert.match(await page.locator('#status').textContent(), /Lost drawing surface/);
    assert.ok(await page.evaluate(canLeave), 'The closing save never finished');
  }
  console.log('Offline movement, audio, save, reload and screenshot download passed.');
} catch (error) {
  if (process.env.KEEP) await page?.screenshot({ path: join(scratch, 'failed.png'), timeout: 5000 }).catch(() => {});
  console.error(problems.slice(0, 5));
  throw error;
} finally {
  await context?.close();
  await stopHost();
  if (process.env.KEEP) console.log('Scratch directory', scratch);
  else rmSync(scratch, { recursive: true, force: true });
}
