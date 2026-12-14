# Horizon in a browser

Horizon runs its Rust client and integrated world simulation as WebAssembly in
browser workers. WebGPU renders the game. One static site serves the
launcher, client and resources for both modes. The optional multiplayer
bridge handles account requests and game connections. A singleplayer
world keeps running even if you stop both services after it loads.
Restart the site before opening a new tab or reloading.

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

## Multiplayer

### Play

1. Open the web launcher. Choose **Sign in with Microsoft**. If it shows
   a code, use **Copy** and **Open Microsoft sign-in**, then enter the code
   on Microsoft's page. Check the account and application before confirming.
2. Return to the launcher. When your player name appears, press **Play**.
   On a new profile, complete the game's accessibility prompt.
3. From the title screen choose **Multiplayer → Add Server**. Give the
   server a name, enter its Java address (for example, `mc.hypixel.net`)
   and choose **Done**. Select it and press **Join Server**. **Direct
   Connection** also works without saving a visible entry.

The game owns the server list, status pings and [version selection](native-client.md#older-servers).
It saves `servers.dat` alongside the other game files in IndexedDB for this
browser and origin. A successful ping alone does not establish that the
server accepts the account or game version. **Quit Game** returns to the
launcher. **Sign out** disconnects the game and forgets the saved sign-in.
**Play offline** starts a singleplayer session without an account.

### Server resource packs

When you accept a server pack, the client checks its download cache first.
The multiplayer bridge fetches missing ZIP files from public HTTP or HTTPS
addresses, including redirects. The pack host receives the normal Minecraft
version, username and UUID headers. Private and loopback pack URLs are
blocked, even for a game server on the allowlist. The client checks the
server's SHA-1 when provided and applies the usual 250 MiB download limit.

### Enable multiplayer on the same site

Build the [browser client](#build-from-source) once. If you already have
a build from before the split, use `python3 tools/browser.py install` to
add the launcher to it. Build the bridge separately.

```sh
cargo build --locked --release --manifest-path web/bridge/Cargo.toml
```

Start the bridge with one of the sign-in methods below. Run the same
static host as for singleplayer, with the bridge's loopback port.

```sh
python3 tools/browser.py serve --bridge-port 3001
```

Open [localhost:3000](http://localhost:3000/). The front page now shows
the launcher. **Play** and **Play offline** use the same game files.
If the bridge stops, the launcher still offers **Play offline**. Without
`--bridge-port`, the site opens the game directly and makes no sign-in
request.

The site listens on port 3000 and forwards account requests, server pack
downloads and the game WebSocket to the bridge on `127.0.0.1:3001`. The
bridge needs no site directory, JavaScript, WASM or game resources. It
resolves Java server addresses, checks the profile and multiplayer
privileges, and authorizes encrypted login. Packet compression, world
rendering and input stay in the browser. Keep both services running for
multiplayer.

For a different site port, use `--port` on the static host and set
`HORIZON_BROWSER_ORIGIN` on the bridge to the exact front-end URL
(e.g. `http://localhost:4000`, without a trailing slash). For a different
internal port, match `HORIZON_BROWSER_PORT` on the bridge to
`--bridge-port` on the static host. Changing the internal port leaves
the browser's saved worlds and account cookie at their original address.

#### Personal game through Horizon Launcher

On Linux, point the bridge at a trusted Horizon Launcher configured
for Microsoft sign-in.

```sh
web/bridge/target/release/horizon-browser-bridge --launcher /path/to/horizon-launcher
```

Without server arguments the player can enter public server addresses in
the game. To restrict destinations
or reach a private server, list the allowed addresses after the launcher
path. The browser never selects an executable or a file on the host.

The bridge starts Horizon Launcher on demand. It shows the launcher's
Microsoft prompt on the web page and uses its [game handoff](microsoft-account.md#account-status-and-renewal)
to obtain a fresh Java session. Each browser gets a separate private
launcher profile. The launcher manages the account in its own encrypted
store and renews it as needed. Existing desktop accounts are left alone.

A different launcher can also use the [Launch API](api/launch.md#the-session-json)
with `--session-stdin` or `--session-file PATH` and an explicit server list.
Pass the private URL on stdout directly to the player's browser. Keep it
out of logs. The one-use key expires after two minutes. This mode can only
use the supplied session and cannot renew it.

#### Shared browser sign-in

Use an application with [Minecraft Services access](microsoft-account.md#what-ludovic-registers-needs-his-accounts)
for this deployment. The [native launcher and bridge](../crates/horizon-protocol/src/minecraft_auth.rs)
share the Xbox Live, XSTS and Minecraft exchanges. Players use only their
browser.

* **Microsoft device code** uses `HORIZON_BROWSER_CLIENT_ID` alone. The
  application must support public client flows and personal accounts.
* **Microsoft web redirect** uses `HORIZON_BROWSER_CLIENT_ID` and
  `HORIZON_BROWSER_CLIENT_SECRET` in the bridge environment. Register
  `http://localhost:3000/callback` or the external HTTPS origin plus
  `/callback` as the web redirect URI. This uses authorization code with PKCE.

Start the configured bridge with the allowed addresses as separate arguments.

```sh
web/bridge/target/release/horizon-browser-bridge mc.hypixel.net
```

#### Staying signed in

Keep the same browser profile, origin and private state directory across
restarts. The default is `.local/browser-sessions`. To change it, set
`HORIZON_BROWSER_STATE` to an owner-only directory outside the web root.
Use a separate directory per deployment. Never publish it.

The browser receives an HttpOnly session cookie. A visit renews it for
one year when the account can be refreshed. The bridge keeps the current
Minecraft token in memory and renews it when needed. A configured OAuth
application requests `offline_access` and keeps the rotating refresh grant
encrypted with the random cookie key. The personal launcher uses its own
credential store. Clearing browser cookies or [Microsoft revoking access](https://learn.microsoft.com/en-us/entra/identity-platform/refresh-tokens)
requires signing in again. Use **Sign out** before clearing cookies to
remove the corresponding saved profile from the host.

### Private servers

For guest and invitation sign-in, use a private offline-mode
backend that trusts the bridge. **Restrict the game port to the bridge**
so players cannot connect directly under another name. These servers can
derive their own UUIDs from names. Keep existing public servers' authentication
enabled. Choose one login method per bridge.

* **Local testing** uses `--guest`. Anyone on that machine can choose a name.
  For example, run `web/bridge/target/release/horizon-browser-bridge --guest 127.0.0.1:25565`.
  Use a localhost HTTP origin in this mode. Never forward this
  listener or use guest names for privileges.
* **Private invitations** work locally or behind HTTPS with no external
  service. Set `HORIZON_BROWSER_INVITES` to a private file outside the web
  root. Each line holds a player name, a space and a unique random code.
  Give each player just their code. The browser form accepts that code
  and the bridge assigns the name. These are reusable credentials for this
  server only. Edit the file and restart the bridge to revoke access.

To use invitations, run this from the checkout and keep the generated file
private.

```sh
export HORIZON_BROWSER_INVITES="$(mktemp)"
for player in Alex Sam; do
  printf '%s %s\n' "$player" "$(openssl rand -hex 24)" >> "$HORIZON_BROWSER_INVITES"
done
web/bridge/target/release/horizon-browser-bridge 127.0.0.1:25565
```

Guest and invitation sessions last up to eight hours and end on restart.
Realms, LAN discovery, signed chat and custom server login flows are
outside the current bridge.

### HTTPS reverse proxies

The local static host and the bridge can run behind one TLS proxy. Set
`HORIZON_BROWSER_ORIGIN` on **both** processes to the exact external origin,
such as `https://play.example.org`, with no trailing slash. Route the proxy
to the static host's loopback port. Preserve the Host and Origin headers
and allow WebSocket upgrades. The bridge still checks the origin of
sign-in requests and sockets. With `--launcher`, each browser gets an
isolated Microsoft sign-in.

**Play offline** and game files are available without a Microsoft account.
Anyone who can reach the endpoint can download the prepared files.
Control access at the proxy. Worlds and settings stay in that browser
profile at that origin. Changing from localhost to HTTPS gives the game
separate storage.

### Separate static hosting

Place a private HTTPS endpoint in front of the static directory or CDN
and the bridge. The local Rust static host is optional here. One hostname
keeps cookies, saves and browser requests on the same origin. Match the
exact path before the query string.

| Browser path | Destination | Cache policy |
| --- | --- | --- |
| `/` | Static `launcher.html` for multiplayer or `index.html` for singleplayer only | Revalidate |
| `/session`, `/login`, `/device`, `/callback`, `/logout`, `/pack` | Bridge on `127.0.0.1:3001` | Bypass |
| `/socket` | Bridge with WebSocket upgrade and original query | Bypass |
| All other paths | Private static build, including launcher scripts and game files | Revalidate except hashed media |

Keep the site private at the edge. Strip cookies before forwarding to
static storage and keep credentials, session files and invitation lists
outside that directory. Only the bridge needs account configuration.
Set its `HORIZON_BROWSER_ORIGIN` to the exact external origin
(e.g. `https://game.example.org`). Preserve the browser's Host, Origin,
cookies, query strings, redirects and all Set-Cookie headers for bridge
requests. Exclude callback queries, cookies and POST bodies from logs.
An active game session can request one ZIP at a time through `/pack`.
The client supplies the URL, which may include a signed download link.
Apply any additional outbound traffic restrictions at the bridge. Route each
browser to the same instance throughout sign-in and play. Separate
instances do not coordinate account renewal or sign-out.

`HORIZON_BROWSER_LIMIT` sets the number of in-memory sessions per instance.
The default is 128, or eight with a personal launcher. When full, the bridge
can reclaim an idle saved account and restore it on its next visit. An open
connection keeps its slot. Guest, invitation and one-use sessions need their
slot until sign-out or expiry because they have no saved account.

Each session has room for a connection and a simultaneous version check.
Server-list pings wait for shared capacity within the connection timeout.
Up to six additional sockets per session use this pool, whose size is the
session limit clamped to 6–128. Allow two file
descriptors per live socket, plus room for HTTP, DNS and open files. The
bridge coalesces lookups for configured servers for 15 seconds. It limits
concurrent sign-in and renewal requests to the smaller of the session
limit and 32. Existing play does not wait for these requests.

Serve the static build with `Cross-Origin-Opener-Policy: same-origin`,
`Cross-Origin-Embedder-Policy: require-corp` and the correct MIME types,
including `application/wasm`. Supply `ETag` or `Last-Modified` and honor
conditional requests for the WASM and resource pack. The browser
revalidates these two large files in Cache Storage on each launch when
space permits. It can run without a cache.

Release builds precompress the WASM, resource pack, manifest and translation
files once with Brotli when installed, or gzip otherwise. Serve the matching
`.br` or `.gz` file when accepted, with its original MIME type, the matching
`Content-Encoding` and `Vary: Accept-Encoding`. The local static host
does this automatically. Keep the original files for clients
without that encoding.
Files under `/media/` have content hashes in their names and can use
`Cache-Control: private, max-age=31536000, immutable`. Keep older hashes
available to running games when replacing a build. Multiplayer fetches
these sound groups and translations on demand. Singleplayer downloads
missing groups while the game prepares the title screen. Once the
loading page disappears, the host can be stopped. When storage is available,
the game keeps immutable groups in Cache Storage and reads them on first use.
If a world save runs out of space, the game keeps the remaining offline
sounds and translations in memory, drops its downloadable cache entries
and retries the save once.

The browser shares the downloaded `resources.bin` across the game workers.
The client indexes the read-only mount once, so looking up a bundled texture
or model does not require a round trip to the filesystem worker. That worker
still handles deferred media, downloaded server packs and saved worlds.

## Fullscreen and shortcuts

Use Horizon's fullscreen key (**F11** by default) or its video setting.
The browser's own fullscreen command cannot enable the game's keyboard lock.
In game fullscreen, tap **Esc** to pause, resume or go back. Hold **Esc**
to leave fullscreen, or use your fullscreen key. On the main title screen
a single **Esc** leaves fullscreen.

With the default controls, hold **W** and **Left Ctrl** to sprint and tap
**Space** to jump. This works in a window and in game fullscreen. In a
window, press **W** first if the browser reserves **Ctrl+W** for closing
the tab. Changing Sprint or Forward under **Options → Controls → Key Binds**
changes which keys the game takes. Movement shortcuts stop applying in
chat, inventory and menus.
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
**Edit → Make Backup**. Horizon offers the completed ZIP as a download before
storing a copy in the browser. If you see a backup error because the browser
ran out of space, check your downloads for the ZIP.
Keep the ZIP somewhere safe before clearing site data or changing profiles.

To launch a particular local world, open
[localhost:3000/index.html?world=Lab&creative&seed=42](http://localhost:3000/index.html?world=Lab&creative&seed=42).
This opens the named world or creates it. Omit `creative` for Survival.
Use `/index.html` for a direct game link on either setup. When multiplayer
is enabled, `/` opens the launcher.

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

If you installed a separate compiler in `.local/web-sdk/bin`, the build
uses it unless you set `RUSTC`. Put that directory first on `PATH` to use
the same toolchain for the component tests.

The default command builds and serves. For playing or measuring performance,
use `python3 tools/browser.py --release`. Release builds enable WebAssembly
SIMD and thin link-time optimization, which takes longer to compile.
Use `build` to only build, `install`
to refresh the web scripts after a JavaScript or CSS edit, or `pack` to
refresh only the resources. Use `--resources PATH` to point at a different
prepared directory and `--port NUMBER` to change the port. To update an
existing installation, run `python3 tools/browser.py pack --precompress`
and `python3 tools/browser.py install` together before serving it.
Set `HORIZON_BROWSER_SITE` to an absolute path to build, test or serve a
separate copy. The build tool and local static host default to `.local/browser`.
For a running site, stage the complete build in a separate directory and
switch between launches. Each launch needs matching scripts, WASM and
resources. In particular, `resources.json` defines the file boundaries in
`resources.bin`. Even packs of the same size can have different boundaries.
`serve` runs the [Rust static host](../web/browser/host/) with Cargo.
For an existing binary, set `HORIZON_BROWSER_HOST` to its absolute path
or run it directly with the same port flags. The first build needs Cargo's
dependencies.
The build tool applies target-specific compatibility changes to verified
dependency sources inside `.local/browser-deps/`.

The generated `.local/browser/` contains private game resources. Keep it
local. Do not publish it or commit it. The default static server binds only
to loopback and supplies the cross-origin isolation headers required by
shared WebAssembly memory. Opening the HTML from disk will not work.

## Browser support

Horizon needs WebGPU in a dedicated worker, WebAssembly JavaScript Promise
Integration (JSPI), shared memory and a cross-origin isolated page. JSPI lets
the game wait for browser work such as a GPU upload without blocking the worker
that completes it. Saving worlds requires IndexedDB and Web Locks. The game
can run without sound if Web Audio is unavailable.

If JSPI is unavailable, update the browser or operating system. For graphics
startup failures, check hardware acceleration and, on Chromium, `chrome://gpu`.
On Linux, some browser builds expose no WebGPU adapter until Vulkan is
enabled. A separate Chromium profile lets you test it without changing the
settings of your regular browser.

```sh
chromium-browser --enable-features=Vulkan --user-data-dir="$PWD/.local/browser-profile" http://localhost:3000/
```

If the browser loses the WebGPU device during play, Horizon tries to save
and close the world. Choose **Reload** to start with a fresh device.

### Frame rate and display

Horizon prefers direct WebGPU presentation on the high-performance adapter.
On Linux it tests a canvas before loading the game. If neither GPU preference
produces the expected pixel, Horizon copies finished frames into a 2D canvas.
Browsers that cannot transfer a canvas to the rendering worker also use this path.
This works around device resets and black output on some multi-GPU systems.
Look for `Horizon WebGPU` in the browser console to check the rendering GPU
and whether the game chose `direct` or `copy`. A dedicated GPU can still need
the copy path when another GPU drives the display.
Use `/index.html?display=copy` to force that fallback or `/index.html?display=direct`
to skip the test. If the game URL already has options, append `&display=copy`
or `&display=direct`, for example `/index.html?online&display=copy`.

With **VSync** on, Horizon waits for browser repaints. To render faster than
the display refresh rate, open **Options → Video Settings → General**.
Under **Display**, turn **VSync** off and set **Max Framerate** to
**Unlimited**. Leave **Advanced → Present Mode** on **Auto**. During focused
play, Horizon can render between repaints and send the latest complete frame
to the browser on each repaint. The FPS overlay counts rendered frames.
The browser and monitor determine how many reach the screen. Higher render
rates can increase power use.

For less GPU work and smaller frame copies, add `?scale=0.75` to the game
URL (or `&scale=0.75` after other options). This scales the entire canvas,
including menus and screenshots, to 75% of its normal width and height.
Values from 0.5 through 1 are supported. The default is 1.

Singleplayer uses the existing developer launch path. It needs no
launcher session, native server, remote API, Microsoft sign-in or Java runtime
during play. Native mods and desktop integrations such as
system narration are outside this build. The WASM heap is limited to 4 GiB.
Large render distances, heavy resource packs and long sessions can
increase memory pressure.

## Verify

Use a version of Node.js with `import.meta.dirname` support and a Chromium
executable with WebGPU. Run these commands from the checkout after a build.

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
audio and input bridges independently. The keyboard probe needs no Rust build.

```sh
node tools/browser-tests/window.mjs
node tools/browser-tests/gpu.mjs --hardware
node tools/browser-tests/keyboard.mjs
```

To test multiplayer on Linux, build the bridge in debug mode and use a
native `target/debug/horizon-client` or set `HORIZON_TEST_CLIENT` to its absolute
path. The test opens an isolated loopback world, uses the in-game server
list to add and join it, checks movement on the host and signs a player out.
With `--pair` it also verifies that a second browser profile stays
connected. Add `--hosted` to exercise invitations, HTTPS, WSS and direct
path routing at a simulated HTTPS edge. This needs the OpenSSL
command-line tool. Both variants stop the bridge and start an offline game
through the surviving static site. The Rust tests use local identity and
game fixtures.

```sh
cargo test --locked --manifest-path web/browser/host/Cargo.toml
cargo test --locked --manifest-path web/bridge/Cargo.toml
cargo build --locked --manifest-path web/bridge/Cargo.toml
node tools/browser-tests/multiplayer.mjs --pair
node tools/browser-tests/multiplayer.mjs --pair --hosted
cargo test --locked --manifest-path web/bridge/Cargo.toml -- --ignored --test-threads=1 tests::browser_
```

The last command drives WASM clients through a local OAuth redirect,
two separate simulated Microsoft device sign-ins behind an HTTPS reverse
proxy and a one-use launcher session. The Linux test starts a fixture
launcher. The native host independently verifies each player's username,
profile and server hash against the test session service. Signing out one
player leaves the second connected. These tests use local accounts and
game servers.

On Linux, measure an isolated release bridge with
`uv run tools/browser-tests/bridge_load.py --players 512 --rounds 96`.
This loopback probe checks that every simulated player gets their own
ordered responses and reports process memory, CPU time and payload volume.
It uses guest sessions and a small TCP fixture. TLS termination, account
services, encryption, browser downloads and a real game server are
outside this measurement. Use the browser tests above to verify those
paths separately with local fixtures.
