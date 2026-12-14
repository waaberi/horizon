// node tools/browser-tests/window.mjs, with the browser build environment.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { withBrowser } from './fixture.mjs';

const root = join(import.meta.dirname, '../..');
const build = join(root, '.local/browser-tests');
const target = 'wasm32-wasip1-threads';
const env = { ...process.env, RUSTFLAGS: process.env.RUSTFLAGS || '-C link-arg=--max-memory=4294967296' };
// Browser-only builds prepare winit without fetching the desktop crate into Cargo's registry.
const prepared = join(root, '.local/browser-deps/winit');
if (!env.WINIT_SOURCE && existsSync(join(prepared, 'src/lib.rs'))) env.WINIT_SOURCE = prepared;
execFileSync('cargo', [
  'build', '--locked', '--manifest-path', join(root, 'web/browser/window/Cargo.toml'),
  '--example', 'window', '--target', target, '--target-dir', build,
], { stdio: 'inherit', env });
const files = new Map([
  ['/host.js', ['text/javascript', readFileSync(join(root, 'web/browser/window/host.js'))]],
  ['/keyboard.js', ['text/javascript', readFileSync(join(root, 'web/browser/window/keyboard.js'))]],
  ['/window.wasm', ['application/wasm', readFileSync(join(build, target, 'debug/examples/window.wasm'))]],
  ['/worker.js', ['text/javascript', `
    import { windowImports } from './host.js';
    import { createWasi } from './wasi/index.js';
    self.onmessage = async ({data: {canvas}}) => {
      if (!canvas) return;
      try {
        const memory = new WebAssembly.Memory({initial:512, maximum:65536, shared:true});
        let paint = 0, delayed = false;
        addEventListener('message', ({data}) => { if (data.delayed) delayed = true; });
        requestAnimationFrame(function tick() { ++paint; requestAnimationFrame(tick); });
        const stdout = line => postMessage({line, paint});
        const wasi = createWasi({memory, stdout, stderr:stdout});
        const imports = {env:{memory}, horizon_window:windowImports({
          memory, canvas, renderer: { repaintOverdue: () => delayed },
        }), ...wasi};
        const {instance} = await WebAssembly.instantiateStreaming(fetch('./window.wasm'), imports);
        await WebAssembly.promising(instance.exports._start)();
        stdout('done');
      } catch (e) { postMessage({error:e.stack}); }
    };
  `]],
]);

await withBrowser(files, async page => {
  await page.evaluate(async () => {
    const {attachWindow, canvasSize} = await import('/host.js');
    const canvas = document.createElement('canvas');
    canvas.style = 'position:fixed;inset:0;width:100vw;height:100vh';
    document.body.append(canvas);
    const {width, height} = canvasSize(canvas);
    Object.assign(canvas, {width, height});
    const worker = new Worker('/worker.js', { type: 'module' });
    window.lines = [];
    window.redraws = [];
    worker.onmessage = ({data}) => {
      if (data.error) window.error = data.error;
      if (data.line) window.lines.push(data.line);
      if (data.line === 'frame') window.redraws.push(data.paint);
    };
    worker.onerror = e => window.error = e.message;
    const offscreen = canvas.transferControlToOffscreen();
    worker.postMessage({canvas:offscreen}, [offscreen]);
    window.delayRepaint = () => worker.postMessage({delayed:true});
    window.dispose = attachWindow(canvas, worker);
    window.rescale = scale => {
      window.dispose();
      window.dispose = attachWindow(canvas, worker, scale);
    };
    window.pads = [];
    Object.defineProperty(navigator, 'getGamepads', {value: () => window.pads});
  });
  const expect = line => page.waitForFunction(line => {
    if (window.error) throw Error(window.error);
    return window.lines.includes(line);
  }, line);
  await expect('frame');
  assert.equal(await page.title(), 'Window input ✓');
  await page.mouse.click(250, 175);
  await expect('cursor 500,350');
  await expect('click Pressed');
  await expect('click Released');
  await page.mouse.wheel(0, -100);
  await expect('wheel up');
  await page.keyboard.press('Shift+w');
  await expect('shift');
  await expect('KeyW Pressed');
  await expect('KeyW Released');
  await page.evaluate(() => {
    const clipboardData = new DataTransfer();
    clipboardData.setData('text/plain', 'é漢');
    window.dispatchEvent(new ClipboardEvent('paste', {clipboardData}));
    document.querySelector('canvas').dispatchEvent(new CompositionEvent('compositionend', {data:'世界'}));
  });
  await expect('paste é漢');
  await expect('commit 世界');
  await page.setViewportSize({width:900, height:625});
  await expect('size 1800x1250 @2');
  await page.evaluate(() => {
    window.pads = [{
      id:'Gamepad (Vendor: 045e Product: 02ea)', index:0, connected:true, mapping:'standard',
      axes:[-.2, -.6, .7, .3],
      buttons:Array.from({length:17}, (_, i) => ({
        pressed:[0,6,7,9].includes(i), value:i === 6 ? .4 : i === 7 ? .8 : 0,
      })),
      vibrationActuator:{async playEffect(type, effect) {window.effect = {type, effect};}},
    }];
    window.dispatchEvent(new Event('gamepadconnected'));
  });
  await expect('pad Some(1118) 513 [-0.2, 0.6] [0.7, -0.3] [0.4, 0.8]');
  await page.waitForFunction(() => window.effect?.type === 'dual-rumble' && window.effect.effect.duration === 22);
  // A held button disappearing with the active pad is not a release on
  // its replacement, even when the worker receives both in one frame.
  await page.evaluate(() => {
    const [first] = window.pads;
    window.pads = [null, {...first, index:1, buttons:[], axes:[]}];
    window.dispatchEvent(Object.assign(new Event('gamepaddisconnected'), {gamepad:first}));
  });
  await expect('disconnected');
  await expect('pad Some(1118) 0 [0.0, 0.0] [0.0, 0.0] [0.0, 0.0]');
  await page.evaluate(() => { window.lines = []; window.pads = []; });
  await expect('disconnected');
  await page.keyboard.press('p');
  await page.waitForFunction(() => document.pointerLockElement !== null);
  await page.mouse.move(266, 185);
  await expect('motion 16,10');
  await page.evaluate(() => document.exitPointerLock());
  await expect('Escape Pressed');
  // A reduced backing resolution still has to agree with pointer hit testing.
  await page.evaluate(() => window.rescale(0.75));
  await expect('size 1350x938 @1.5');
  await page.setViewportSize({width:900, height:600});
  await expect('size 1350x900 @1.5');
  await page.mouse.move(450, 300);
  await expect('cursor 675,450');
  // Compare redraws against actual worker repaints, independent of monitor Hz.
  await page.evaluate(() => { window.redraws = []; });
  await page.keyboard.press('u');
  await page.waitForFunction(() => window.redraws.length >= 9);
  const frames = await page.evaluate(() => window.redraws);
  assert.ok(new Set(frames.slice(0, 8)).size < 8, 'VSync off still waits for each repaint');
  assert.ok(frames[8] > frames[7], 'Re-enabling VSync did not wait for repaint');
  // A backed-up compositor must get a turn even with VSync disabled.
  await page.evaluate(() => { window.redraws = []; window.delayRepaint(); });
  await page.keyboard.press('u');
  await page.waitForFunction(() => window.redraws.length >= 9);
  const delayed = await page.evaluate(() => window.redraws);
  assert.ok(delayed[7] > delayed[0], 'Render loop ran ahead of overdue repaints');
  await page.keyboard.press('Enter');
  await expect('done');
  await page.evaluate(() => window.dispose());
  console.log('Browser canvas, keyboard, mouse, clipboard, pointer lock and simulated controller passed');
}, {}, {deviceScaleFactor:2, viewport:{width:800, height:600}});
