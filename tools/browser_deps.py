"""Prepare the browser build's local Rust dependencies without changing the registry cache."""

import hashlib
import io
from pathlib import Path
import os
import shutil
import tarfile
import tempfile
import tomllib
import urllib.request

ROOT = Path(__file__).resolve().parents[1]


def source(name):
    (item,) = (
        p
        for p in tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]
        if p["name"] == name
    )
    folder = f"{name}-{item['version']}"
    base = ROOT / ".local/browser-deps"
    base.mkdir(parents=True, exist_ok=True)
    dest = base / name
    stamp = dest / ".horizon-source"
    key = (
        item["checksum"] + ":" + hashlib.sha256(Path(__file__).read_bytes()).hexdigest()
    )
    if stamp.exists() and stamp.read_text() == key:
        return dest
    archive = f"{folder}.crate"
    cache = next(
        (
            Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
            / "registry/cache"
        ).glob(f"*/{archive}"),
        None,
    )
    if cache:
        content = cache.read_bytes()
    else:
        with urllib.request.urlopen(
            f"https://static.crates.io/crates/{name}/{archive}", timeout=90
        ) as response:
            content = response.read()
    if hashlib.sha256(content).hexdigest() != item["checksum"]:
        raise ValueError(f"Checksum mismatch for {folder}")
    with tempfile.TemporaryDirectory(dir=base) as temp:
        with tarfile.open(fileobj=io.BytesIO(content)) as package:
            package.extractall(temp, filter="data")
        if dest.exists():
            if not stamp.exists():
                raise RuntimeError(f"Not a managed browser dependency: {dest}")
            shutil.rmtree(dest)
        (Path(temp) / folder).rename(dest)
    stamp.write_text(key)
    return dest


def write_changed(path, contents):
    if path.read_text() != contents:
        path.write_text(contents)


def adapt_cap():
    # Rust removed the old WASI-only MetadataExt timestamps and OpenOptions::directory.
    fs = source("cap-primitives") / "src/rustix/fs"
    path = fs / "dir_utils.rs"
    write_changed(
        path,
        path.read_text().replace(
            "options.directory(true);",
            "options.custom_flags(OFlags::DIRECTORY.bits() as i32);",
        ),
    )
    path = fs / "metadata_ext.rs"
    text = path.read_text().replace("size: std.size(),", "size: std.len(),")
    for field, method in [
        ("atim", "accessed"),
        ("mtim", "modified"),
        ("ctim", "created"),
    ]:
        text = text.replace(
            f"{field}: std.{field}(),",
            f"{field}: std.{method}().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as u64),",
        )
    write_changed(path, text)


def prepare():
    adapt_cap()
    path = source("cap-std") / "src/fs/file.rs"
    text = path.read_text()
    for method, args in [("read_link", "path"), ("metadata_at", "lookup_flags, path")]:
        text = text.replace(
            f"std::os::wasi::fs::FileExt::{method}(&self.std, {args})",
            f"{{ let _ = ({args}); Err(io::ErrorKind::Unsupported.into()) }}",
        )
    write_changed(path, text)
    source("winit")
    fs = source("cap-fs-ext") / "src"
    for file, before, after in [
        ("lib.rs", "mod file_type_ext;", ""),
        ("lib.rs", "pub use file_type_ext::FileTypeExt;", ""),
        (
            "metadata_ext.rs",
            "std::os::unix::fs::MetadataExt",
            "std::os::wasi::fs::MetadataExt",
        ),
        (
            "dir_ext.rs",
            "open_dir_nofollow, set_symlink_permissions,",
            "open_dir_nofollow,",
        ),
        (
            "dir_ext.rs",
            """        set_symlink_permissions(
            &self.as_filelike_view::<std::fs::File>(),
            path.as_ref(),
            perm,
        )""",
            """        let _ = (path, perm);
        Err(io::ErrorKind::Unsupported.into())""",
        ),
    ]:
        path = fs / file
        write_changed(path, path.read_text().replace(before, after))
    lib = fs / "lib.rs"
    if "#![feature(wasi_ext)]" not in lib.read_text():
        write_changed(lib, "#![feature(wasi_ext)]\n" + lib.read_text())
    # On WASI only our own numeric handle backend is linked. Enforce native Send + Sync
    # bounds on backend implementors without making WebGPU JS values cross threads.
    for crate, file, before, after in [
        (
            "wgpu",
            "build.rs",
            "send_sync: { any(",
            'send_sync: { any(\n            all(target_os = "wasi", feature = "custom"),',
        ),
        (
            "wgpu-types",
            "src/send_sync.rs",
            'not(target_arch = "wasm32"),',
            'not(target_arch = "wasm32"),\n    target_os = "wasi",',
        ),
    ]:
        path = source(crate) / file
        text = path.read_text()
        if after not in text:
            path.write_text(text.replace(before, after))


if __name__ == "__main__":
    prepare()
