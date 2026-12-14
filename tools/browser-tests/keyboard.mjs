// Run with node tools/browser-tests/keyboard.mjs. No game build required.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { withBrowser } from './fixture.mjs';

const files = new Map(['host', 'keyboard'].map(name => [
  `/${name}.js`, ['text/javascript', readFileSync(new URL(`../../web/browser/window/${name}.js`, import.meta.url))],
]));
await withBrowser(files, async page => {
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  const results = await page.evaluate(async () => {
    const { attachWindow } = await import('/host.js');
    const canvas = document.body.appendChild(document.createElement('canvas'));
    const worker = new EventTarget();
    const messages = [];
    worker.postMessage = ({horizonWindow}) => {
      if (horizonWindow.event?.key) messages.push(horizonWindow.event.key);
    };
    const send = horizonWindow => worker.dispatchEvent(new MessageEvent('message', {data:{horizonWindow}}));
    const menu = {plain:['Escape', 'F11'], combinable:[], control:[]};
    const play = {plain:[...menu.plain, 'F5'], combinable:['ControlLeft', 'KeyW', 'KeyD', 'Space'], control:['KeyQ']};

    // Playwright's injected keys bypass the browser's accelerator routing.
    // Model only that boundary and exercise the real fullscreen and DOM events.
    let locked = [], refuse = false, denials = 0;
    Object.defineProperty(navigator, 'keyboard', {configurable:true, value:{
      async lock(codes) {
        if (refuse) {
          denials++;
          throw new DOMException('Denied', 'NotAllowedError');
        }
        locked = codes?.length ? codes : ['everything'];
      },
      unlock() { locked = []; },
    }});
    const dispose = attachWindow(canvas, worker);
    canvas.focus();
    const key = (code, ctrlKey = false, type = 'keydown', extra = {}) => {
      const event = new KeyboardEvent(type, {code, key:code, ctrlKey, bubbles:true, cancelable:true, ...extra});
      const before = messages.length;
      canvas.dispatchEvent(event);
      if (!code.startsWith('Control') && !event.repeat && event.defaultPrevented !== (messages.length > before)) {
        throw Error(`Browser and game disagreed about handling ${code}`);
      }
      return event.defaultPrevented;
    };
    const controlKeys = (...codes) => codes.filter(code => {
      const taken = key(code, true);
      key(code, true, 'keyup');
      return taken;
    });
    send({shortcuts:play});
    key('ControlLeft', true);
    const windowed = {locked, forward:key('KeyW', true),
      taken:controlKeys('Space', 'KeyD', 'KeyQ', 'KeyR', 'KeyT', 'KeyL')};
    key('ControlLeft', false, 'keyup');
    key('KeyW', false, 'keyup');
    key('ControlRight', true);
    windowed.rightCtrl = controlKeys('KeyW', 'Space', 'KeyD', 'KeyT');
    key('ControlRight', false, 'keyup');
    const change = () => new Promise(resolve => document.addEventListener('fullscreenchange', resolve, {once:true}));
    const entered = change();
    send({fullscreen:true});
    await entered;
    key('ControlRight', true);
    const otherControl = {locked, taken:controlKeys('KeyW', 'KeyQ', 'KeyT')};
    key('ControlRight', false, 'keyup');
    key('ControlLeft', true);
    const sprint = {locked, forward:key('KeyW', true), taken:controlKeys('Space', 'KeyD', 'KeyT', 'KeyL', 'KeyR')};
    send({shortcuts:menu});
    const pause = {locked, released:key('KeyW', true, 'keyup'), taken:controlKeys('KeyW'), reload:key('F5')};
    send({shortcuts:{...play, combinable:['ControlLeft', 'KeyR'], control:['KeyT']}});
    const rebound = {locked, taken:controlKeys('KeyW', 'KeyR', 'KeyQ', 'KeyT')};
    window.dispatchEvent(new Event('blur'));
    const blurred = locked;
    window.dispatchEvent(new Event('focus'));
    const refocused = locked;
    send({shortcuts:{...menu, editing:true}});
    key('ControlLeft', true);
    const editing = {locked, taken:controlKeys('KeyA', 'KeyC', 'KeyX', 'KeyV', 'KeyW', 'KeyR')};
    key('ControlLeft', false, 'keyup');
    send({shortcuts:play});
    const start = messages.length;
    key('Escape');
    key('Escape', false, 'keydown', {repeat:true});
    key('Escape', false, 'keyup');
    const escape = messages.slice(start).map(([, , pressed]) => pressed ? 'down' : 'up');
    send({shortcuts:{...menu, plain:['F11']}}); // Main title screen.
    const title = locked;
    refuse = true;
    send({shortcuts:play});
    await Promise.resolve();
    key('ControlLeft', true);
    const refused = {locked, taken:controlKeys('KeyD', 'KeyL'), denials};
    const detached = change();
    dispose();
    await detached;
    return {windowed, otherControl, sprint, pause, rebound, blurred, refocused, editing, escape, title, refused};
  });
  assert.deepEqual(results, {
    windowed: {locked:[], forward:true, taken:['Space', 'KeyD'], rightCtrl:[]},
    otherControl: {locked:['Escape'], taken:['KeyQ']},
    sprint: {locked:['Escape', 'KeyW'], forward:true, taken:['Space', 'KeyD']},
    pause: {locked:['Escape'], released:true, taken:[], reload:false},
    rebound: {locked:['Escape', 'KeyT'], taken:['KeyR', 'KeyT']},
    blurred: [], refocused: ['Escape'],
    editing: {locked:['Escape'], taken:['KeyA', 'KeyC', 'KeyX']},
    escape: ['down', 'up'], title: [],
    refused: {locked:[], taken:['KeyD'], denials:1},
  });
  assert.deepEqual(errors, []);
  console.log('Windowed and fullscreen movement, remapping, editing and release passed');
});
