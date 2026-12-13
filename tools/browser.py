#!/usr/bin/env python3
"""Build and serve a private static copy of Horizon for local single-player."""

import argparse
import base64
import http.server
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import urllib.parse

import browser_deps
import lab

ROOT = lab.ROOT
SOURCE = ROOT / "web/browser"
SITE = ROOT / ".local/browser"
TARGET = "wasm32-wasip1-threads"


def files(root):
    # Never package a game directory, account data, logs, jars or native caches.
    if (
        not (root / "horizon-resources.json").is_file()
        or not (root / "assets").is_dir()
    ):
        raise SystemExit(f"Expected prepared Horizon resources in {root}")
    for path in sorted(root.iterdir()):
        if path.is_symlink():
            continue
        if path.is_file() and (
            path.suffix in {".json", ".nbt"} or path.name == "pack.png"
        ):
            yield path
        elif path.name in {"assets", "data", "worldgen", "biome-parameters"}:
            for item in sorted(path.rglob("*")):
                if item.is_file() and not item.is_symlink():
                    yield item


def pack(root):
    paths = list(files(root))
    index = [(path.relative_to(root).as_posix(), path.stat().st_size) for path in paths]
    binary = SITE / "resources.bin"
    manifest = SITE / "resources.json"
    # The manifest is also the completion marker. Don't make a partial pack visible.
    encoded = json.dumps(index, separators=(",", ":"))
    if (
        manifest.exists()
        and binary.exists()
        and binary.stat().st_size == sum(size for _, size in index)
        and binary.stat().st_mtime_ns >= max(p.stat().st_mtime_ns for p in paths)
        and manifest.read_text() == encoded
    ):
        return
    with tempfile.NamedTemporaryFile(dir=SITE.parent, delete=False) as tmp:
        try:
            for path in paths:
                with path.open("rb") as src:
                    shutil.copyfileobj(src, tmp)
            tmp.close()
            Path(tmp.name).replace(binary)
        finally:
            Path(tmp.name).unlink(missing_ok=True)
    manifest.write_text(encoded)
    print(f"Packed {len(paths):,} resources ({binary.stat().st_size / 2**20:.1f} MiB)")


def cargo(release):
    browser_deps.prepare()
    env = os.environ.copy()
    sdk = ROOT / ".local/web-sdk/bin"
    if (sdk / "rustc").is_file() and not env.get("RUSTC"):
        env["RUSTC"] = str(sdk / "rustc")
        env["PATH"] = str(sdk) + os.pathsep + env["PATH"]
    env.setdefault("CARGO_TARGET_DIR", str(ROOT / ".local/browser-target"))
    env["WINIT_SOURCE"] = str(ROOT / ".local/browser-deps/winit")
    env["RUSTFLAGS"] = (
        "-C link-arg=--max-memory=4294967296 -C link-arg=-zstack-size=16777216"
    )
    flags = ["--release"] if release else []
    subprocess.run(
        [
            "cargo",
            "build",
            "--locked",
            "--manifest-path",
            SOURCE / "app/Cargo.toml",
            "--target",
            TARGET,
            *flags,
        ],
        env=env,
        cwd=ROOT,
        check=True,
    )
    return (
        Path(env["CARGO_TARGET_DIR"])
        / TARGET
        / ("release" if release else "debug")
        / "horizon-browser.wasm"
    )


def install(wasm):
    # Keep serving intact files while Bun builds the worker and the large WASM
    # file is being copied. A failed build leaves the running site alone.
    with tempfile.TemporaryDirectory(dir=SITE.parent) as temp:
        staging = Path(temp)
        bundle(staging, wasm)
        for source in staging.rglob("*"):
            if source.is_file():
                dest = SITE / source.relative_to(staging)
                dest.parent.mkdir(parents=True, exist_ok=True)
                source.replace(dest)


def bundle(staging, wasm):
    # Chrome reloads the favicon when a game's title changes. Keep the
    # project's mark inline so that even that request stays offline.
    icon = (ROOT / "docs/media/brand/web/favicon.svg").read_bytes()
    template = (SOURCE / "index.html").read_text()
    (staging / "index.html").write_text(
        template.replace(
            "./favicon.svg",
            "data:image/svg+xml;base64," + base64.b64encode(icon).decode(),
        )
    )
    for name in [
        "styles.css",
        "main.js",
        "wasi",
        "window",
        "gpu",
        "audio",
    ]:
        path = SOURCE / name
        for src in path.glob("*.js") if path.is_dir() else [path]:
            dst = staging / src.relative_to(SOURCE)
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(src, dst)
    # Workers can spawn even after the static host disappears. The browser
    # loads this self-contained script once and retains its Blob URL.
    subprocess.run(
        [
            "bun",
            "build",
            SOURCE / "game-worker.js",
            "--target=browser",
            "--outfile",
            staging / "game-worker.js",
        ],
        cwd=ROOT,
        check=True,
    )
    if wasm:
        shutil.copyfile(wasm, staging / "horizon.wasm")


class Static(http.server.SimpleHTTPRequestHandler):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, directory=str(SITE), **kwargs)

    def end_headers(self):
        self.send_header("Cross-Origin-Opener-Policy", "same-origin")
        self.send_header("Cross-Origin-Embedder-Policy", "require-corp")
        self.send_header("Cross-Origin-Resource-Policy", "same-origin")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Cache-Control", "private, no-cache")
        self.send_header(
            "Content-Security-Policy",
            "default-src 'self'; img-src 'self' data:; script-src 'self' 'wasm-unsafe-eval'; "
            "worker-src 'self' blob:; frame-ancestors 'none'; object-src 'none'",
        )
        super().end_headers()

    def send_head(self):
        port = self.server.server_port
        if self.headers.get("Host") not in {f"localhost:{port}", f"127.0.0.1:{port}"}:
            return self.send_error(403)
        path = Path(
            self.translate_path(urllib.parse.urlsplit(self.path).path)
        ).resolve()
        if not path.is_relative_to(SITE) or (path != SITE and not path.is_file()):
            return self.send_error(404)
        return super().send_head()

    def list_directory(self, path):
        return self.send_error(404)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "command",
        choices=["run", "build", "serve", "pack", "install"],
        nargs="?",
        default="run",
    )
    parser.add_argument("--port", default=3000, type=int)
    parser.add_argument("--resources", type=Path, default=lab.RESOURCES)
    parser.add_argument("--wasm", type=Path, help="install an existing WASI build")
    parser.add_argument("--release", action="store_true")
    args = parser.parse_args()
    SITE.mkdir(parents=True, exist_ok=True)
    if args.command in ("pack", "build", "run"):
        pack(args.resources)
    if args.command in ("build", "run", "install"):
        install(
            args.wasm or (cargo(args.release) if args.command != "install" else None)
        )
    if args.command in ("serve", "run"):
        for name in ["index.html", "resources.bin", "resources.json", "horizon.wasm"]:
            if not (SITE / name).is_file():
                sys.exit(f"Missing {name}. Run python3 tools/browser.py build first.")
        with http.server.ThreadingHTTPServer(
            ("127.0.0.1", args.port), Static
        ) as server:
            print(
                f"Horizon ready at http://localhost:{server.server_port}/", flush=True
            )
            try:
                server.serve_forever()
            except KeyboardInterrupt:
                pass


if __name__ == "__main__":
    main()
