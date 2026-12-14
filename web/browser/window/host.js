import { attachKeyboard } from './keyboard.js';

// A DOM endpoint for winit, plus the matching WASI imports in the game worker.
// The canvas is sized by layout. WebGPU updates the backing store when Rust
// configures its surface. Use this before transferControlToOffscreen as well.
export function canvasSize(canvas, renderScale = 1) {
  const box = canvas.getBoundingClientRect();
  const scale = (window.devicePixelRatio || 1) * renderScale;
  return {
    width: Math.max(1, Math.round(box.width * scale)),
    height: Math.max(1, Math.round(box.height * scale)),
    scale,
  };
}

// The standard Gamepad mapping has the same button order as Horizon. Keep
// analog triggers out of the button mask so Horizon applies its threshold.
function readPad(pad) {
  let buttons = 0;
  for (let i = 0; i < 16; i++) {
    if (i !== 6 && i !== 7 && pad.buttons[i]?.pressed) buttons |= 1 << i;
  }
  const id = pad.id;
  const usb = /Vendor: ([0-9a-f]{4}) Product: ([0-9a-f]{4})/i.exec(id) ??
              /^([0-9a-f]{4})-([0-9a-f]{4})-/i.exec(id);
  return {
    name: id, vendor: usb ? parseInt(usb[1], 16) : null, product: usb ? parseInt(usb[2], 16) : null,
    buttons,
    left: [pad.axes[0] || 0, -pad.axes[1] || 0],
    right: [pad.axes[2] || 0, -pad.axes[3] || 0],
    triggers: [pad.buttons[6]?.value || 0, pad.buttons[7]?.value || 0],
  };
}

export function attachWindow(canvas, worker, renderScale = 1) {
  const abort = new AbortController();
  const on = (target, type, listener, options) =>
    target.addEventListener(type, listener, { ...options, signal: abort.signal });
  const send = (message) => worker.postMessage({ horizonWindow: message });
  const input = (event) => send({ event });
  const focused = () => !document.hidden && document.hasFocus() &&
    (document.activeElement === canvas || document.activeElement === document.body);
  const keyboard = attachKeyboard(canvas, on, focused, input);
  const viewport = event => {
    const active = event?.type !== 'blur' && focused();
    keyboard.sync(active);
    send({
      ...canvasSize(canvas, renderScale), focused: active, hidden: document.hidden,
      fullscreen: document.fullscreenElement === canvas,
    });
  };
  canvas.tabIndex = 0;
  const observer = new ResizeObserver(viewport);
  observer.observe(canvas);
  on(window, 'resize', viewport);
  on(window, 'focus', viewport);
  on(window, 'blur', viewport);
  on(window, 'pageshow', viewport);
  on(document, 'focusin', viewport);
  on(document, 'visibilitychange', viewport);
  on(document, 'fullscreenchange', viewport);

  let wantsLock = false, pendingLock = false, canRelock = false, cursor = 'default';
  let visible = true;
  const locked = () => document.pointerLockElement === canvas;
  const updateCursor = () => {
    canvas.style.cursor = visible || (wantsLock && !locked()) ? cursor : 'none';
  };
  // A world may open after transient user activation has expired. In that
  // case the next click acquires the pointer without also breaking a block.
  function tryLock() {
    if (!wantsLock || pendingLock || locked() || !focused()) return;
    pendingLock = true;
    canvas.requestPointerLock()?.catch(() => { pendingLock = false; });
  }
  on(document, 'pointerlockerror', () => { pendingLock = false; });
  on(document, 'pointerlockchange', () => {
    pendingLock = false;
    if (locked()) {
      if (!wantsLock) document.exitPointerLock();
    } else if (wantsLock && focused() && !keyboard.escapeDown) {
      // Chrome consumes Escape when leaving pointer lock.
      wantsLock = false;
      input({ key: ['Escape', 'Escape', true, false, 0, 0] });
      input({ key: ['Escape', 'Escape', false, false, 0, 0] });
    }
    updateCursor();
  });
  const pointer = (event) => {
    const box = canvas.getBoundingClientRect();
    const { width, height } = canvasSize(canvas, renderScale);
    if (box.width && box.height) {
      input({ cursor: [(event.clientX - box.left) * width / box.width,
                       (event.clientY - box.top) * height / box.height] });
    }
  };
  const held = new Set();
  on(canvas, 'mousemove', event => {
    if (locked()) input({ motion: [event.movementX, event.movementY] });
    else pointer(event);
  });
  on(canvas, 'mousedown', event => {
    event.preventDefault();
    canvas.focus({ preventScroll: true });
    viewport();
    if (wantsLock && !locked()) { tryLock(); return; }
    if (!locked()) pointer(event);
    held.add(event.button);
    input({ button: [event.button, true] });
  });
  on(window, 'mouseup', event => {
    if (!held.delete(event.button)) return;
    if (!locked()) pointer(event);
    input({ button: [event.button, false] });
  });
  on(window, 'blur', () => {
    for (const button of held) input({ button: [button, false] });
    held.clear();
  });
  on(canvas, 'contextmenu', event => event.preventDefault());
  on(canvas, 'wheel', event => {
    event.preventDefault();
    const factor = event.deltaMode === WheelEvent.DOM_DELTA_PIXEL ? -0.01 : -1;
    input({ wheel: [event.deltaX * factor, event.deltaY * factor] });
  }, { passive: false });

  let activePad, lastPad, padFrame;
  function selectPad(active) {
    activePad = active?.index;
    const pad = active ? readPad(active) : null;
    const current = JSON.stringify(pad);
    if (lastPad !== current) { lastPad = current; input({ pad }); }
  }
  function samplePad() {
    const pads = Array.from(navigator.getGamepads?.() || []).filter(p => p?.connected && p.mapping === 'standard');
    const previous = pads.find(p => p.index === activePad);
    if (activePad !== undefined && !previous) selectPad(null);
    selectPad(pads.find(p => p.buttons.some(b => b.pressed) || p.axes.some(a => Math.abs(a) > 0.5)) ??
              previous ?? pads[0]);
    padFrame = pads.length ? requestAnimationFrame(samplePad) : undefined;
  }
  on(window, 'gamepadconnected', () => {
    if (padFrame === undefined) samplePad();
  });
  on(window, 'gamepaddisconnected', ({ gamepad }) => {
    // A replacement can reuse this index before the next animation frame.
    if (gamepad.index === activePad) selectPad(null);
  });
  on(worker, 'message', ({data}) => {
    const msg = data?.horizonWindow;
    if (!msg) return;
    if (msg.ready) {
      viewport();
      if (padFrame === undefined) samplePad();
    }
    if (msg.title) document.title = msg.title;
    if (msg.cursor) cursor = msg.cursor;
    if (msg.visible !== undefined) visible = msg.visible;
    if (msg.shortcuts) keyboard.update(msg.shortcuts);
    if (msg.capture !== undefined) {
      wantsLock = msg.capture && typeof canvas.requestPointerLock === 'function';
      // Escape doesn't grant transient activation. A game that released
      // the pointer itself can request it again when resuming with Escape.
      if (wantsLock && (canRelock || navigator.userActivation.isActive)) {
        canRelock = false;
        tryLock();
      }
      if (!wantsLock && locked()) {
        canRelock = true;
        document.exitPointerLock();
      }
    }
    if (msg.fullscreen && !document.fullscreenElement) keyboard.expand().catch(viewport);
    if (msg.fullscreen === false && document.fullscreenElement === canvas) document.exitFullscreen().catch(viewport);
    if (msg.copy && focused() && navigator.userActivation.isActive) {
      navigator.clipboard?.writeText(msg.copy).catch(() => {});
    }
    if (msg.rumble && focused() && activePad !== undefined) {
      const actuator = navigator.getGamepads()[activePad]?.vibrationActuator;
      actuator?.playEffect('dual-rumble', msg.rumble).catch(() => {});
    }
    updateCursor();
  });
  return () => {
    abort.abort();
    keyboard.release();
    if (document.fullscreenElement === canvas) document.exitFullscreen().catch(() => {});
    observer.disconnect();
    cancelAnimationFrame(padFrame);
    if (locked()) document.exitPointerLock();
    else if (pendingLock) {
      // Older browsers signal the result only through these events.
      const pending = new AbortController();
      const release = () => {
        pending.abort();
        if (locked()) document.exitPointerLock();
      };
      document.addEventListener('pointerlockchange', release, { signal: pending.signal });
      document.addEventListener('pointerlockerror', release, { signal: pending.signal });
    }
    canvas.style.cursor = '';
  };
}

export function windowImports({ memory, canvas, renderer, pageReady }) {
  function outsideRenderer() {
    throw new Error('Window wait called outside the rendering worker');
  }
  const suspend = fn => canvas ? new WebAssembly.Suspending(fn) : outsideRenderer;
  const decoder = new TextDecoder();
  const encoder = new TextEncoder();
  const text = (p, n) => decoder.decode(new Uint8Array(memory.buffer, p >>> 0, n).slice());
  const send = message => postMessage({ horizonWindow: message });
  const events = [];
  let yieldChannel;
  const state = { width: canvas?.width || 1, height: canvas?.height || 1, scale: 1, focused: true };
  if (canvas) {
    addEventListener('message', ({ data }) => {
      const msg = data?.horizonWindow;
      if (!msg) return;
      if (msg.event) {
        const last = events.at(-1);
        if (msg.event.cursor && last?.cursor) last.cursor = msg.event.cursor;
        else if (msg.event.motion && last?.motion) {
          last.motion[0] += msg.event.motion[0];
          last.motion[1] += msg.event.motion[1];
        } else events.push(msg.event);
      } else {
        if (state.width !== msg.width || state.height !== msg.height || state.scale !== msg.scale)
          events.push({ resize: [msg.width, msg.height] });
        if (state.focused !== msg.focused) events.push({ focus: msg.focused });
        Object.assign(state, msg);
      }
    });
    send({ ready: true });
  }
  return {
    get vsync() { return state.vsync; },
    window_width: () => state.width, window_height: () => state.height,
    window_focused: () => state.focused, window_hidden: () => state.hidden,
    window_fullscreen: () => state.fullscreen, window_scale: () => state.scale,
    window_capture: capture => send({ capture: Boolean(capture) }),
    window_expand: full => send({ fullscreen: Boolean(full) }),
    window_cursor_visible: visible => send({ visible: Boolean(visible) }),
    window_cursor_icon: (p, n) => send({ cursor: text(p, n) }),
    window_title: (p, n) => send({ title: text(p, n) }),
    window_shortcuts: (p, n) => send({ shortcuts: JSON.parse(text(p, n)) }),
    window_copy: (p, n) => send({ copy: text(p, n) }),
    window_rumble: (duration, strongMagnitude, weakMagnitude) =>
      send({ rumble: { duration, strongMagnitude, weakMagnitude } }),
    window_wait_for_page: suspend(() => pageReady),
    window_frame: suspend(async (ptr, capacity, vsync = true) => {
      state.vsync = Boolean(vsync || !state.focused || state.hidden);
      await new Promise(resolve => {
        // Yield to an overdue repaint before producing more frames for it.
        // This leaves the user's VSync and frame cap settings alone.
        if (!state.vsync && !renderer.repaintOverdue()) {
          // Rust caps FPS and present bounds the GPU queue. Yield one task
          // for input and device events without waiting for another repaint.
          yieldChannel ??= new MessageChannel();
          yieldChannel.port1.onmessage = resolve;
          yieldChannel.port2.postMessage(null);
          return;
        }
        // Hidden tabs may stop delivering rAF. Wake for saves and shutdown.
        // In active, uncapped play check for input again within one 120 Hz
        // interval even when the compositor itself has stopped responding.
        const timer = setTimeout(() => { cancelAnimationFrame(frame); resolve(); }, state.vsync ? 200 : 8);
        const frame = requestAnimationFrame(() => { clearTimeout(timer); resolve(); });
      });
      if (renderer.failure) return -1;
      if (!events.length) return 0;
      let count = events.length, bytes;
      for (;;) {
        bytes = encoder.encode(JSON.stringify(events.slice(0, count)));
        if (bytes.length <= capacity) break;
        if (count === 1) throw new Error('Oversized input event');
        count = Math.ceil(count / 2);
      }
      new Uint8Array(memory.buffer, ptr >>> 0, bytes.length).set(bytes);
      events.splice(0, count);
      return bytes.length;
    }),
  };
}
