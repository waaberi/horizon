// node tools/browser-tests/window.mjs, with the browser build environment.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { withBrowser } from './fixture.mjs';

const root = join(import.meta.dirname, '../..');
const build = join(root, '.local/browser-tests');
const target = 'wasm32-wasip1-threads';
execFileSync('cargo', [
  'build', '--manifest-path', join(root, 'web/browser/window/Cargo.toml'),
  '--example', 'window', '--target', target, '--target-dir', build,
], { stdio: 'inherit' });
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
        const stdout = line => postMessage({line});
        const wasi = createWasi({memory, port:new MessageChannel().port1, stdout, stderr:stdout});
        const imports = {env:{memory}, horizon_window:windowImports({memory, canvas}), ...wasi};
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
    worker.onmessage = ({data}) => {
      if (data.error) window.error = data.error;
      if (data.line) window.lines.push(data.line);
    };
    worker.onerror = e => window.error = e.message;
    const offscreen = canvas.transferControlToOffscreen();
    worker.postMessage({canvas:offscreen}, [offscreen]);
    window.dispose = attachWindow(canvas, worker);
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
  });
  await expect('paste é漢');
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
  await page.evaluate(() => window.pads = []);
  await expect('disconnected');
  await page.keyboard.press('p');
  await page.waitForFunction(() => document.pointerLockElement !== null);
  await page.mouse.move(266, 185);
  await expect('motion 16,10');
  await page.evaluate(() => document.exitPointerLock());
  await expect('Escape Pressed');
  await page.keyboard.press('Enter');
  await expect('done');
  await page.evaluate(() => window.dispose());
  console.log('Browser canvas, keyboard, mouse, clipboard, pointer lock and simulated controller passed');
}, {}, {deviceScaleFactor:2, viewport:{width:800, height:600}});
