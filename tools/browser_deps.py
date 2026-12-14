"""Prepare pinned WASI build dependencies without editing Cargo's registry cache."""

from functools import cache
import hashlib
import io
import os
from pathlib import Path
import shutil
import tarfile
import tempfile
import tomllib
import urllib.request

ROOT = Path(__file__).resolve().parents[1]


def patch(root, file, before, after, count=1):
    path = root / file
    text = path.read_text(encoding="utf-8")
    if text.count(before) != count:
        raise ValueError(
            f"{root.name}/{file}: expected {count} occurrences of {before!r}. "
            "Check the browser patch against Cargo.lock."
        )
    path.write_text(text.replace(before, after), encoding="utf-8", newline="\n")


@cache
def locked_packages(lockfile):
    with lockfile.open("rb") as f:
        return tomllib.load(f)["package"]


def source(name, *edits):
    (item,) = (p for p in locked_packages(ROOT / "Cargo.lock") if p["name"] == name)
    folder = f"{name}-{item['version']}"
    base = ROOT / ".local/browser-deps"
    base.mkdir(parents=True, exist_ok=True)
    dest = base / name
    stamp = dest / ".horizon-source"
    key = (
        item["checksum"] + ":" + hashlib.sha256(Path(__file__).read_bytes()).hexdigest()
    )
    if stamp.is_file() and stamp.read_text(encoding="utf-8") == key:
        return
    if dest.exists() and not stamp.is_file():
        raise RuntimeError(f"Not a managed browser dependency: {dest}")
    archive = f"{folder}.crate"
    cargo = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    cache = next((cargo / "registry/cache").glob(f"*/{archive}"), None)
    if cache:
        content = cache.read_bytes()
    else:
        with urllib.request.urlopen(
            f"https://static.crates.io/crates/{name}/{archive}", timeout=90
        ) as response:
            content = response.read()
    if hashlib.sha256(content).hexdigest() != item["checksum"]:
        raise ValueError(f"Checksum mismatch for {folder}")
    # Patch a fresh copy and mark it ready only after every edit has matched.
    # A failing dependency update leaves the last working version intact.
    with tempfile.TemporaryDirectory(dir=base) as temp:
        with tarfile.open(fileobj=io.BytesIO(content)) as package:
            package.extractall(temp, filter="data")
        staged = Path(temp) / folder
        for edit in edits:
            patch(staged, *edit)
        (staged / stamp.name).write_text(key, encoding="utf-8")
        if dest.exists():
            shutil.rmtree(dest)
        staged.rename(dest)


def prepare():
    source("winit")
    # Rust removed the WASI-only MetadataExt timestamps and OpenOptions::directory.
    metadata = "src/rustix/fs/metadata_ext.rs"
    source(
        "cap-primitives",
        (
            "src/rustix/fs/dir_utils.rs",
            "options.directory(true);",
            "options.custom_flags(OFlags::DIRECTORY.bits() as i32);",
        ),
        (metadata, "size: std.size(),", "size: std.len(),"),
        *[
            (
                metadata,
                f"{field}: std.{field}(),",
                f"{field}: std.{method}().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as u64),",
            )
            for field, method in [
                ("atim", "accessed"),
                ("mtim", "modified"),
                ("ctim", "created"),
            ]
        ],
    )
    source(
        "cap-std",
        *[
            (
                "src/fs/file.rs",
                f"std::os::wasi::fs::FileExt::{method}(&self.std, {args})",
                f"{{ let _ = ({args}); Err(io::ErrorKind::Unsupported.into()) }}",
            )
            for method, args in [
                ("read_link", "path"),
                ("metadata_at", "lookup_flags, path"),
            ]
        ],
    )
    source(
        "cap-fs-ext",
        (
            "src/lib.rs",
            "#![deny(missing_docs)]",
            "#![feature(wasi_ext)]\n#![deny(missing_docs)]",
        ),
        ("src/lib.rs", "mod file_type_ext;", ""),
        ("src/lib.rs", "pub use file_type_ext::FileTypeExt;", ""),
        *[
            (
                "src/metadata_ext.rs",
                f"std::os::unix::fs::MetadataExt::{method}(self)",
                f"std::os::wasi::fs::MetadataExt::{method}(self)",
            )
            for method in ("dev", "ino", "nlink")
        ],
        (
            "src/dir_ext.rs",
            "open_dir_nofollow, set_symlink_permissions,",
            "open_dir_nofollow,",
        ),
        (
            "src/dir_ext.rs",
            """        set_symlink_permissions(
            &self.as_filelike_view::<std::fs::File>(),
            path.as_ref(),
            perm,
        )""",
            """        let _ = (path, perm);
        Err(io::ErrorKind::Unsupported.into())""",
        ),
    )
    # The WASI backend passes numeric handles between threads. The actual JS
    # objects stay on the renderer's worker, so enforce native Send + Sync.
    source(
        "wgpu",
        (
            "build.rs",
            "send_sync: { any(",
            'send_sync: { any(\n            all(target_os = "wasi", feature = "custom"),',
        ),
    )
    source(
        "wgpu-types",
        (
            "src/send_sync.rs",
            'not(target_arch = "wasm32"),',
            'not(target_arch = "wasm32"),\n    target_os = "wasi",',
            8,
        ),
    )


if __name__ == "__main__":
    prepare()
