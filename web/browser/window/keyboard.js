// Chromium reserves these tab/window shortcuts before dispatching keydown.
// Other combinations (e.g. Ctrl+S) only need preventDefault. On Wayland any
// lock beyond Escape can inhibit *all* compositor shortcuts, so only extend
// it for the duration of a matching physical modifier press.
const reservedControl = ['KeyW', 'KeyT', 'KeyN', 'Tab'];
const modifier = /^(Control|Shift|Alt|Meta)(Left|Right)$/;
const editNavigation = ['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End', 'Backspace', 'Delete'];

export function attachKeyboard(canvas, on, focused, input) {
  const keyboard = navigator.keyboard;
  const selective = typeof keyboard?.lock === 'function' && typeof keyboard.unlock === 'function';
  const fullscreen = () => document.fullscreenElement === canvas;
  const held = new Set();
  let shortcuts = { plain: ['Escape'], combinable: [], control: [] };
  let requested, denied = false;

  function playCombo(modifier, code) {
    return shortcuts.combinable.includes(code) &&
      shortcuts.combinable.some(key => key.startsWith(modifier) && held.has(key));
  }
  function controlAction(code) {
    // Sprint + jump, strafe, etc. work whenever the page receives the keys.
    // Only fullscreen can ask the browser for reserved shortcuts.
    return playCombo('Control', code) || (fullscreen() && shortcuts.control.includes(code));
  }

  function release() {
    if (!requested) return;
    requested = undefined;
    keyboard.unlock();
  }
  async function lock(codes) {
    requested = codes;
    try {
      await keyboard.lock(codes);
    } catch (error) {
      // Replacing a pending request aborts it. A permission refusal should
      // not cause more prompts while the player stays in fullscreen.
      if (requested !== codes) return;
      denied = error.name !== 'AbortError';
      release();
    }
  }
  function sync(active = focused()) {
    if (!active) held.clear();
    if (!fullscreen()) denied = false;
    if (!selective || !active || !fullscreen() || denied) return release();
    const codes = shortcuts.plain.includes('Escape') ? ['Escape'] : [];
    if (held.has('ControlLeft') || held.has('ControlRight')) {
      codes.push(...reservedControl.filter(controlAction));
    }
    // An empty lock request means *every* key.
    if (!codes.length) return release();
    if (requested?.join() !== codes.join()) lock(codes);
  }

  async function expand() {
    if (!selective) {
      // Firefox and WebKit expose keyboard lock as a fullscreen option.
      // Older engines ignore the option or reject an unsupported mode.
      try {
        await canvas.requestFullscreen({ keyboardLock: 'browser' });
        return;
      } catch (error) {
        if (error.name !== 'NotSupportedError' && error.name !== 'TypeError') throw error;
      }
    }
    await canvas.requestFullscreen();
  }

  function takes(event) {
    const { code, ctrlKey, altKey, metaKey, shiftKey } = event;
    if (modifier.test(code)) return true;
    if (code === 'Escape') return shortcuts.plain.includes(code);
    if (shortcuts.editing) {
      if (event.getModifierState('AltGraph')) return true;
      if ((ctrlKey || metaKey) && !altKey) {
        // Paste must take the browser's normal path to supply clipboardData.
        const letter = /^[a-z]$/i.test(event.key) ? event.key.toUpperCase() : code.replace(/^Key/, '');
        return (!shiftKey && ['A', 'C', 'X'].includes(letter)) || editNavigation.includes(code);
      }
    }
    if (metaKey) return false;
    if (ctrlKey || altKey) {
      if (altKey && (!fullscreen() || !playCombo('Alt', code))) return false;
      return !ctrlKey || controlAction(code);
    }
    if (/^F\d+$/.test(code)) return shortcuts.rebinding || shortcuts.plain.includes(code);
    return !/^(Browser|Media|AudioVolume|Launch|PrintScreen)/.test(code);
  }

  function key(event) {
    const down = event.type === 'keydown';
    if (!focused() || (down && event.isComposing)) return;
    const code = event.code;
    // Pair releases with delivered presses, even across a menu transition,
    // a key rebind or releasing Ctrl before the other key.
    if (down && !event.repeat) {
      if (!takes(event)) {
        if (code === 'Escape' && fullscreen()) {
          document.exitFullscreen().catch(() => {});
        }
        return;
      }
      held.add(code);
    } else if (!held.has(code)) return;
    if (!down) held.delete(code);
    if (code.startsWith('Control')) sync();
    if (!modifier.test(code) || shortcuts.rebinding || shortcuts.plain.includes(code)) event.preventDefault();
    if (event.repeat && code === 'Escape') return;
    // WASI uses Ctrl as its edit modifier, including for macOS Command edits.
    const ctrl = event.ctrlKey || (event.metaKey && shortcuts.editing && !modifier.test(code));
    const mods = Number(event.shiftKey) | ctrl << 1 | event.altKey << 2 | event.metaKey << 3;
    input({ key: [code, event.key, down, event.repeat, event.location, mods] });
  }
  on(window, 'keydown', key);
  on(window, 'keyup', key);
  on(window, 'paste', event => {
    if (!focused() || !shortcuts.editing || !event.clipboardData) return;
    event.preventDefault();
    input({ paste: event.clipboardData.getData('text/plain').slice(0, 8192).toWellFormed() });
  });
  on(canvas, 'compositionend', event => {
    if (focused() && event.data) input({ text: event.data.slice(0, 8192).toWellFormed() });
  });
  on(window, 'pagehide', () => sync(false));
  return {
    expand, sync, release,
    update(value) { shortcuts = value; sync(); },
    get escapeDown() { return held.has('Escape'); },
  };
}
