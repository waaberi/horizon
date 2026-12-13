# Local single-player in a browser

Horizon runs its Rust client and integrated world simulation as WebAssembly in
browser workers. WebGPU renders the game. The localhost process serves static
files. Once the game appears, you can stop that process and keep playing.
Start it again before opening a new tab or reloading.

## Play an existing build

Run this from the checkout.

```sh
python3 tools/browser.py serve
```

Open [localhost:3000](http://localhost:3000/) and choose **Singleplayer**.
Sound starts automatically, or on the first click or keypress if the browser
blocks autoplay. A new profile shows the accessibility welcome screen first.
Click in the world to capture the mouse. Escape pauses the game. Keyboard,
mouse and standard browser gamepads work through Horizon's input system.
To wake a gamepad, press a button while the tab has focus.

Open **Options → Video Settings → General** to change the render distance.
New profiles start at up to 8 chunks for rendering and simulation. For a
longer view, try 16 chunks for rendering while leaving simulation at 8.
Horizon remembers these settings across launches.

## Fullscreen and shortcuts

Use Horizon's fullscreen key (**F11** by default) or its video setting.
The browser's own fullscreen command cannot enable the game's keyboard lock.
In game fullscreen, tap **Esc** to pause, resume or go back. Hold **Esc**
to leave fullscreen, or use your fullscreen key. On the main title screen
a single **Esc** leaves fullscreen.

With the default controls, **Left Ctrl+W** sprints forward. Changing Sprint
or Forward under **Options → Controls → Key Binds** changes which keys the
game takes. Movement shortcuts stop applying in chat, inventory and menus.
**Ctrl** plus the configured Drop key still drops a stack in an inventory.
Text fields keep their editing shortcuts, including normal clipboard paste.

Chromium can request specific physical keys. On Wayland it can also block
unrelated browser and desktop shortcuts while any key beyond Esc is locked.
Horizon only requests those extra keys while the relevant modifier is down.
Use **Right Ctrl** for browser shortcuts with the default controls, or pause
first. For example, **Right Ctrl+T** opens a tab while playing.

Firefox and Safari versions that implement the fullscreen keyboard lock
option decide which shortcuts reach the page. If locking is unavailable
or permission is denied, the browser may still handle Esc or close a tab
before Horizon receives the key. Keyboard lock support alone does not
guarantee the browser supports the game's graphics and WebAssembly features.

## Saves and screenshots

Choose **Save and Quit to Title** before closing the tab. Worlds and settings
live in IndexedDB in that browser profile. Use the same hostname and port
each time. A different browser, profile, port or `127.0.0.1` has separate
saves. Keep one game tab open per profile and origin. Private browsing and
clearing site data can erase worlds. While a world is open, Horizon asks
the browser to warn before leaving. Closing the tab mid-game can still
lose changes since the last save.

Press **F2** to download a PNG screenshot. To keep a copy of a world outside
the browser, choose **Singleplayer**, select the world, then choose
**Edit → Make Backup**. Horizon offers the completed ZIP as a local download.
Keep the ZIP somewhere safe before clearing site data or changing profiles.

To launch a particular local world, use a URL like
[localhost:3000/?world=Lab&creative&seed=42](http://localhost:3000/?world=Lab&creative&seed=42).
This opens the named world or creates it. Omit `creative` for Survival.

## Build from source

Use the [normal preparation workflow](native-client.md#run-from-a-checkout)
with your own Java Edition files, including the sounds. You need the prepared
resource directory under `.local/horizon-client/`, Rust with the threaded
WASI target, Cargo, Python 3.12 or later and Bun. This port was tested with
Rust 1.100.1. With rustup, install the target once.

```sh
rustup target add wasm32-wasip1-threads
python3 tools/browser.py
```

The default command builds and serves. For playing or measuring performance,
use `python3 tools/browser.py --release`. Use `build` to only build, `install`
to refresh the web scripts after a JavaScript or CSS edit, or `pack` to
refresh only the resources. Use `--resources PATH` to point at a different
prepared directory and `--port NUMBER` to change the port.
The first build needs Cargo's dependencies.
The build tool applies target-specific compatibility changes to verified
dependency sources inside `.local/browser-deps/`.

The generated `.local/browser/` contains private game resources. Keep it
local. Do not publish it or commit it. The default static server binds only
to loopback and supplies the cross-origin isolation headers required by
shared WebAssembly memory. Opening the HTML from disk will not work.

## Browser support

Use a current desktop Chrome or Chromium-based browser with WebGPU,
WebAssembly JavaScript Promise Integration (JSPI), shared memory and Web Audio.
If graphics startup fails, check hardware acceleration and `chrome://gpu`.
On Linux, some browser builds expose no WebGPU adapter until Vulkan is
enabled. A separate Chromium profile lets you test it without changing the
settings of your regular browser.

```sh
chromium-browser --enable-features=Vulkan --user-data-dir="$PWD/.local/browser-profile" http://localhost:3000/
```

On Linux, the default display path sends the finished WebGPU frame to a
2D canvas. This avoids graphics device resets when the browser compositor
and the game use different GPUs. On other systems the worker presents to
the WebGPU canvas directly. Use `?display=direct` or `?display=copy` to
test either path. Both paths render the entire world with WebGPU.

The port uses the existing developer single-player launch path. It needs no
launcher session, native server, remote API, Microsoft sign-in or Java runtime
during play. Multiplayer, native mods and desktop integrations such as
system narration are outside this build. The WASM heap is limited to 4 GiB.
Large render distances, heavy resource packs and long sessions can
increase memory pressure.

## Verify

Install the test dependencies and choose a Chromium executable with WebGPU.
Run the commands below from the checkout after a build.

```sh
npm ci --prefix tools/browser-tests
export CHROME_BINARY=/path/to/chromium
node tools/browser-tests/game.mjs
```

The test starts a temporary static server and a fresh headless browser
profile, stops the server, takes the browser offline, and verifies canvas
pixels, player movement and audio samples. It saves, restarts the static
server to load a new instance, goes offline again and checks the restored
position and a downloaded screenshot. Pass `--copy` or `--direct` to test
that display path explicitly.

The component probes in `tools/browser-tests/` check the filesystem, GPU,
audio and input bridges independently. Run `node tools/browser-tests/keyboard.mjs`
to check shortcut routing without building the game.
