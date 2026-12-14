#!/usr/bin/env python3
"""Build and serve one private Horizon site with optional multiplayer."""

import argparse
import base64
import filecmp
import gzip
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

import browser_deps
import lab

ROOT = lab.ROOT
SOURCE = ROOT / "web/browser"
SITE = Path(os.environ.get("HORIZON_BROWSER_SITE") or ROOT / ".local/browser").resolve()
TARGET = "wasm32-wasip1-threads"
STARTUP = ("horizon.wasm", "resources.bin", "resources.json")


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


def replace_asset(source, destination):
    # Unchanged builds keep their Last-Modified validators and compressed
    # copies, even if only one optional language or sound group changed.
    if destination.is_file() and filecmp.cmp(source, destination, shallow=False):
        return
    # Do not let ServeDir send a compressed copy from an older build.
    for suffix in (".br", ".gz"):
        Path(str(destination) + suffix).unlink(missing_ok=True)
    source.replace(destination)


def precompress():
    # Compress once at build time, never in response to a player joining.
    brotli = shutil.which("brotli")
    main = [SITE / name for name in STARTUP]
    for source in [*main, *(SITE / "media").glob("*.json")]:
        if not source.is_file():
            continue
        dest = source.with_name(source.name + (".br" if brotli else ".gz"))
        if dest.exists() and dest.stat().st_mtime_ns >= source.stat().st_mtime_ns:
            continue
        with tempfile.TemporaryDirectory(dir=SITE.parent) as temp:
            staged = Path(temp) / dest.name
            if brotli:
                with staged.open("wb") as output:
                    subprocess.run(
                        [brotli, "-q", "4", "-c", source], stdout=output, check=True
                    )
            else:
                with (
                    source.open("rb") as src,
                    gzip.open(staged, "wb", compresslevel=5) as out,
                ):
                    shutil.copyfileobj(src, out)
            staged.replace(dest)
        if source in main:
            print(
                f"Precompressed {source.name} to {dest.stat().st_size / 2**20:.1f} MiB"
            )


def optional_asset(name, size):
    # Keep English, UI and common player sounds in the startup pack. The
    # client lists other languages by metadata and decodes sounds on workers.
    if name.startswith("assets/minecraft/lang/"):
        return name.endswith(".json") and not name.endswith(
            ("/en_us.json", "/deprecated.json")
        )
    return name.endswith(".ogg") and (
        size >= 512 * 1024
        or name.startswith(
            (
                "assets/minecraft/sounds/ambient/",
                "assets/minecraft/sounds/block/",
                "assets/minecraft/sounds/mob/",
            )
        )
    )


def media_pack(group):
    # Adjacent sound variants share a download. A language or a large music
    # track gets its own file. The digest allows independent HTTP caching.
    data = b"".join(path.read_bytes() for path, _, _ in group)
    extension = ".json" if group[0][0].suffix == ".json" else ".bin"
    name = hashlib.sha256(data).hexdigest() + extension
    dest = SITE / "media" / name
    if not dest.is_file() or dest.stat().st_size != len(data):
        with tempfile.TemporaryDirectory(dir=SITE.parent) as temp:
            staged = Path(temp) / name
            staged.write_bytes(data)
            replace_asset(staged, dest)
    return name, len(data), [(name, size) for _, name, size in group]


def pack_chunks(paths):
    for path in paths:
        with path.open("rb") as source:
            while chunk := source.read(256 * 1024):
                yield chunk


def pack(root):
    paths, index = [], []
    binary = SITE / "resources.bin"
    manifest = SITE / "resources.json"
    (SITE / "media").mkdir(exist_ok=True)
    group, grouped = [], 0
    for path in files(root):
        size = path.stat().st_size
        name = path.relative_to(root).as_posix()
        if not optional_asset(name, size):
            paths.append(path)
            index.append((name, size))
            continue
        if group and (
            grouped + size > 512 * 1024
            or path.parent != group[0][0].parent
            or path.suffix == ".json"
        ):
            index.append(media_pack(group))
            group, grouped = [], 0
        group.append((path, name, size))
        grouped += size
    if group:
        index.append(media_pack(group))
    # --resources may select an older tree with identical file names and
    # sizes. Compare the bytes before deciding to reuse a compressed pack.
    unchanged = False
    if binary.is_file():
        with binary.open("rb") as current:
            unchanged = all(
                current.read(len(chunk)) == chunk for chunk in pack_chunks(paths)
            ) and not current.read(1)
    encoded = json.dumps(index, separators=(",", ":")).encode()
    if unchanged and manifest.is_file() and manifest.read_bytes() == encoded:
        return
    # The manifest is the completion marker. Don't expose a partial pack.
    with tempfile.TemporaryDirectory(dir=SITE.parent) as temp:
        if not unchanged:
            staged = Path(temp) / binary.name
            with staged.open("wb") as out:
                out.writelines(pack_chunks(paths))
            replace_asset(staged, binary)
        staged = Path(temp) / manifest.name
        staged.write_bytes(encoded)
        replace_asset(staged, manifest)
    print(
        f"Packed {len(paths):,} resources ({binary.stat().st_size / 2**20:.1f} MiB), {len(index) - len(paths)} optional downloads"
    )


def cargo(release):
    browser_deps.prepare()
    env = os.environ.copy()
    rustc = lab.binary(ROOT / ".local/web-sdk/bin", "rustc")
    if rustc.is_file() and not env.get("RUSTC"):
        env["RUSTC"] = str(rustc)
        env["PATH"] = str(rustc.parent) + os.pathsep + env["PATH"]
    env.setdefault("CARGO_TARGET_DIR", str(ROOT / ".local/browser-target"))
    env["WINIT_SOURCE"] = str(ROOT / ".local/browser-deps/winit")
    env["RUSTFLAGS"] = (
        "-C link-arg=--max-memory=4294967296 -C link-arg=-zstack-size=16777216"
    )
    if release:
        env["RUSTFLAGS"] += " -C target-feature=+simd128"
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
        ROOT
        / env["CARGO_TARGET_DIR"]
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
                replace_asset(source, dest)


def bundle(staging, wasm):
    # Chrome reloads the favicon when a game's title changes. Keep the
    # project's mark inline so that even that request stays offline.
    icon = (ROOT / "docs/media/brand/web/favicon.svg").read_bytes()
    (staging / "mark.svg").write_bytes(icon)
    template = (SOURCE / "index.html").read_bytes()
    (staging / "index.html").write_bytes(
        template.replace(
            b"./favicon.svg",
            b"data:image/svg+xml;base64," + base64.b64encode(icon),
        )
    )
    for name in [
        "launcher.html",
        "launcher.js",
        "launcher.css",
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


def serve(args):
    host = os.environ.get("HORIZON_BROWSER_HOST")
    command = (
        [host]
        if host
        else [
            "cargo",
            "run",
            "--quiet",
            "--locked",
            "--manifest-path",
            str(SOURCE / "host/Cargo.toml"),
            "--",
        ]
    )
    command.extend(["--port", str(args.port)])
    if args.bridge_port is not None:
        command.extend(["--bridge-port", str(args.bridge_port)])
    os.environ["HORIZON_BROWSER_SITE"] = str(SITE)
    os.execvp(command[0], command)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "command",
        choices=["run", "build", "serve", "pack", "install"],
        nargs="?",
        default="run",
    )
    parser.add_argument("--port", default=3000, type=int)
    parser.add_argument(
        "--bridge-port",
        type=int,
        help="enable the launcher and route multiplayer to this loopback port",
    )
    parser.add_argument("--resources", type=Path, default=lab.RESOURCES)
    parser.add_argument("--wasm", type=Path, help="install an existing WASI build")
    parser.add_argument("--release", action="store_true")
    parser.add_argument(
        "--precompress",
        action="store_true",
        help="precompress the static game files",
    )
    args = parser.parse_args()
    SITE.mkdir(parents=True, exist_ok=True)
    if args.command in ("pack", "build", "run"):
        pack(args.resources)
    if args.command in ("build", "run", "install"):
        install(
            args.wasm or (cargo(args.release) if args.command != "install" else None)
        )
    if args.precompress or (args.release and args.command in ("build", "run")):
        precompress()
    if args.command in ("serve", "run"):
        serve(args)


if __name__ == "__main__":
    main()
