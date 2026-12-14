//! `horizon-data.bin`: the prepared folder's small files in one file.
//!
//! A start reads about 22,000 files of the prepared folder (recipes, tags,
//! models, textures...). Each costs a path lookup and an open, a seek on a hard
//! disk and, on Windows, a Defender scan: about 1 ms a file after a signature
//! update, over a minute at the first start (#1961). This file holds the same
//! bytes, written from the folder itself on the owner's machine (never
//! published), and is read through one open handle.
//!
//! A reader asks it first and falls back to the folder for what it doesn't hold
//! (sounds, the top-level tables), and for everything when it is missing,
//! written for another root (a resource pack's or a content mod's mirror of
//! this one), from another preparation (its copy of `horizon-resources.json`
//! differs), or damaged. `HORIZON_NO_DATA_FILE=1` turns it off.
//!
//! Layout, little-endian, every part 8-aligned:
//! - `HZDATA\0\0`, the version (u32), the file count (u32), the lengths (u64)
//!   of the root's path, of `horizon-resources.json` and of the name pool;
//! - the root's canonical path and the bytes of `horizon-resources.json`;
//! - the entries, in name order: name offset (u32) and length (u32) in the
//!   pool, data offset (u64, from the start of the file) and length (u64);
//! - the name pool: `/`-separated paths from the root;
//! - the files' bytes.
use std::{
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
};

/// The file, in the prepared folder's root.
pub const FILE_NAME: &str = "horizon-data.bin";
/// The file it checks its preparation against.
const SOURCE: &str = "horizon-resources.json";
/// The folders it holds, with their subfolders: the resources, and the
/// structure templates world generation loads one by one.
const FOLDERS: [&str; 3] = ["data", "assets", "worldgen/structure"];
const MAGIC: [u8; 8] = *b"HZDATA\0\0";
/// 2: `worldgen/structure` joined the folders (a version 1 file lacks it).
const VERSION: u32 = 2;
const HEADER: usize = 40;
const ENTRY: usize = 24;

/// Whether `name` (from the root) is a file this holds: under its folders,
/// and not a sound (hundreds of MB, read one at a time while playing).
fn holds_file(name: &str) -> bool {
    holds_folder(name) && !name.ends_with(".ogg")
}

/// Whether `dir` (from the root) is one of the folders this holds, or under one.
fn holds_folder(dir: &str) -> bool {
    FOLDERS
        .iter()
        .any(|f| dir == *f || dir.strip_prefix(f).is_some_and(|r| r.starts_with('/')))
}

struct Entry {
    name: (u32, u32),
    offset: Offset,
    len: u64,
}

#[derive(Clone, Copy)]
enum Offset {
    Packed(u64),
    #[cfg(any(target_os = "wasi", test))]
    Deferred,
}

enum Source {
    Disk(File),
    #[cfg(any(target_os = "wasi", test))]
    Bundle {
        root: PathBuf,
        copy: fn(usize, &mut [u8]),
    },
}

/// An open `horizon-data.bin` or its read-only browser equivalent.
pub struct PreparedFiles {
    source: Source,
    names: Box<str>,
    entries: Box<[Entry]>,
}

impl PreparedFiles {
    fn name(&self, entry: &Entry) -> &str {
        &self.names[entry.name.0 as usize..][..entry.name.1 as usize]
    }
    fn entry(&self, name: &str) -> Option<&Entry> {
        let i = self
            .entries
            .binary_search_by(|e| self.name(e).cmp(name))
            .ok()?;
        Some(&self.entries[i])
    }
    /// The bytes of `name` (`/`-separated, from the root); `None` when this
    /// doesn't hold it (read it from the folder).
    pub fn read(&self, name: &str) -> Option<io::Result<Vec<u8>>> {
        self.read_head(name, u64::MAX)
    }
    /// At most the first `max` bytes of `name`, as [`PreparedFiles::read`].
    pub fn read_head(&self, name: &str, max: u64) -> Option<io::Result<Vec<u8>>> {
        Some(self.read_entry(self.entry(name)?, max))
    }
    /// The caller has already established this index owns the path.
    fn read_indexed(&self, name: &str, max: u64) -> io::Result<Vec<u8>> {
        self.read_head(name, max)
            .unwrap_or_else(|| Err(io::ErrorKind::NotFound.into()))
    }
    fn read_entry(&self, entry: &Entry, max: u64) -> io::Result<Vec<u8>> {
        let mut bytes = vec![0; entry.len.min(max) as usize];
        if bytes.is_empty() {
            return Ok(bytes);
        }
        let result = match (&self.source, entry.offset) {
            (Source::Disk(file), Offset::Packed(offset)) => read_at(file, &mut bytes, offset),
            #[cfg(any(target_os = "wasi", test))]
            (Source::Bundle { copy, .. }, Offset::Packed(offset)) => {
                copy(offset as usize, &mut bytes);
                Ok(())
            }
            #[cfg(any(target_os = "wasi", test))]
            (Source::Bundle { root, .. }, Offset::Deferred) => {
                File::open(root.join(self.name(entry)))
                    .and_then(|mut file| file.read_exact(&mut bytes))
            }
            #[cfg(any(target_os = "wasi", test))]
            (Source::Disk(_), Offset::Deferred) => {
                unreachable!("disk entries always have an offset")
            }
        };
        result.map(|()| bytes)
    }
    /// The files under `dir` (`/`-separated, from the root) and its
    /// subfolders, in name order, by their names from the root; `None` when
    /// this doesn't hold that folder or has no file in it (list the folder).
    pub fn list(&self, dir: &str) -> Option<Vec<&str>> {
        if matches!(self.source, Source::Disk(_)) && !holds_folder(dir) {
            return None;
        }
        let names = self.with_prefix(&directory_prefix(dir)).collect::<Vec<_>>();
        (!names.is_empty()).then_some(names)
    }
    fn at_or_after(&self, prefix: &str) -> &[Entry] {
        let start = self.entries.partition_point(|e| self.name(e) < prefix);
        &self.entries[start..]
    }
    fn with_prefix<'a>(&'a self, prefix: &str) -> impl Iterator<Item = &'a str> {
        self.at_or_after(prefix)
            .iter()
            .map(|e| self.name(e))
            .take_while(move |n| n.starts_with(prefix))
    }
    fn open(root: &Path) -> io::Result<Option<Self>> {
        let path = root.join(FILE_NAME);
        // A mirror's link to another root's file.
        if fs::symlink_metadata(&path)?.file_type().is_symlink() {
            return Ok(None);
        }
        let mut file = File::open(&path)?;
        let size = file.metadata()?.len();
        let mut header = [0; HEADER];
        file.read_exact(&mut header)?;
        let u32_at = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().unwrap());
        let u64_at = |at: usize| u64::from_le_bytes(header[at..at + 8].try_into().unwrap());
        if header[..8] != MAGIC || u32_at(8) != VERSION {
            return Ok(None);
        }
        let (count, root_len, source_len, pool_len) =
            (u32_at(12) as u64, u64_at(16), u64_at(24), u64_at(32));
        let index_len = count * ENTRY as u64;
        let index_end = HEADER as u64 + pad(root_len) + pad(source_len) + index_len + pad(pool_len);
        if index_end > size {
            return Ok(None);
        }
        let mut index = vec![0; (index_end - HEADER as u64) as usize];
        file.read_exact(&mut index)?;
        let (written_root, rest) = index.split_at(pad(root_len) as usize);
        let (source, rest) = rest.split_at(pad(source_len) as usize);
        let (raw_entries, pool) = rest.split_at(index_len as usize);
        if written_root[..root_len as usize]
            != *fs::canonicalize(root)?.as_os_str().as_encoded_bytes()
            || source[..source_len as usize] != *fs::read(root.join(SOURCE))?
        {
            return Ok(None);
        }
        let Ok(names) = std::str::from_utf8(&pool[..pool_len as usize]) else {
            return Ok(None);
        };
        let entries: Box<[Entry]> = raw_entries
            .as_chunks::<ENTRY>()
            .0
            .iter()
            .map(|e| {
                let at = |i: usize, n: usize| {
                    let mut b = [0; 8];
                    b[..n].copy_from_slice(&e[i..i + n]);
                    u64::from_le_bytes(b)
                };
                Entry {
                    name: (at(0, 4) as u32, at(4, 4) as u32),
                    offset: Offset::Packed(at(8, 8)),
                    len: at(16, 8),
                }
            })
            .collect();
        let files = Self {
            source: Source::Disk(file),
            names: names.into(),
            entries,
        };
        // Every name in the pool, in strict order; every file's bytes inside the file.
        let mut last: Option<&str> = None;
        for e in files.entries.iter() {
            let (at, len) = (e.name.0 as usize, e.name.1 as usize);
            let name = files.names.get(at..at + len);
            let in_file = match e.offset {
                Offset::Packed(offset) => offset.checked_add(e.len).is_some_and(|end| end <= size),
                #[cfg(any(target_os = "wasi", test))]
                Offset::Deferred => false,
            };
            if name.is_none_or(|n| last.is_some_and(|l| l >= n)) || !in_file {
                return Ok(None);
            }
            last = name;
        }
        Ok(Some(files))
    }
}

#[cfg(any(target_os = "wasi", test))]
mod bundle;
#[cfg(any(target_os = "wasi", test))]
pub use bundle::{install as install_bundle, mounted};

/// A path in a complete, immutable resource tree. Unlike a prepared disk
/// file, it also covers the top-level tables and deferred media. Loose
/// folders, user packs and saves never use this shortcut.
pub struct MountedPath<'a> {
    files: &'static Arc<PreparedFiles>,
    name: std::borrow::Cow<'a, str>,
}

#[cfg(not(any(target_os = "wasi", test)))]
#[inline]
pub fn mounted(_: &Path) -> Option<MountedPath<'_>> {
    None
}

impl MountedPath<'_> {
    /// Size in the index, including files that have yet to be fetched.
    pub fn file_size(&self) -> Option<u64> {
        Some(self.files.entry(&self.name)?.len)
    }

    /// Bytes resident in the shared pack. A cache lookup must not fetch media.
    pub fn packed_bytes(&self) -> Option<Vec<u8>> {
        let entry = self.files.entry(&self.name)?;
        match entry.offset {
            Offset::Packed(_) => self.files.read_entry(entry, u64::MAX).ok(),
            #[cfg(any(target_os = "wasi", test))]
            Offset::Deferred => None,
        }
    }

    /// Sorted file names relative to this directory, with a partial prefix.
    pub fn list(&self, prefix: &str) -> Vec<String> {
        indexed_files(self.files, &self.name, prefix)
    }

    pub fn subfolders(&self) -> Vec<String> {
        let mut folders = indexed_subfolders(self.files, &self.name);
        folders.sort();
        folders
    }
}

/// `root`'s file, opened once per process; `None` when it has no usable one.
pub fn open(root: &Path) -> Option<Arc<PreparedFiles>> {
    if let Some(path) = mounted(root) {
        return path.name.is_empty().then(|| path.files.clone());
    }
    type Opened = Vec<(PathBuf, Option<Arc<PreparedFiles>>)>;
    static OPENED: Mutex<Opened> = Mutex::new(Vec::new());
    let mut opened = OPENED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, files)) = opened.iter().find(|(r, _)| r == root) {
        return files.clone();
    }
    let files = if std::env::var_os("HORIZON_NO_DATA_FILE").is_some() {
        None
    } else {
        match PreparedFiles::open(root) {
            Ok(files) => files.map(Arc::new),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => {
                eprintln!("Horizon: {} not used: {e}", root.join(FILE_NAME).display());
                None
            }
        }
    };
    opened.push((root.to_owned(), files.clone()));
    files
}

/// The file holding `path` (a file or folder under a prepared root) and
/// `path` from that root; `None` when no root above it has a usable file.
pub fn find(path: &Path) -> Option<(Arc<PreparedFiles>, String)> {
    if let Some(path) = mounted(path) {
        return Some((path.files.clone(), path.name.into_owned()));
    }
    find_on_disk(path)
}

fn find_on_disk(path: &Path) -> Option<(Arc<PreparedFiles>, String)> {
    path.ancestors().skip(1).find_map(|root| {
        // Only a root holding one of the folders: no lookup for other paths.
        let rel = path.strip_prefix(root).ok()?;
        let rel = rel.to_str()?.replace(std::path::MAIN_SEPARATOR, "/");
        holds_folder(&rel).then_some(())?;
        Some((open(root)?, rel))
    })
}

/// The browser index covers its entire resource tree, including sounds and
/// top-level tables. A disk pack owns only its prepared subset.
fn lookup<T>(path: &Path, get: impl FnOnce(&PreparedFiles, &str) -> T) -> Option<T> {
    if let Some(path) = mounted(path) {
        return Some(get(path.files, &path.name));
    }
    let (files, name) = find_on_disk(path)?;
    holds_file(&name).then(|| get(&files, &name))
}

/// Check a resource without opening a file or downloading on-demand media.
pub fn is_file(path: &Path) -> bool {
    lookup(path, |files, name| files.entry(name).is_some()).unwrap_or_else(|| path.is_file())
}

fn read_prepared(path: &Path, max: u64) -> Option<io::Result<Vec<u8>>> {
    lookup(path, |files, name| files.read_indexed(name, max))
}

/// The original resource, bypassing the optional disk index. Snapshot
/// writers must hash the same loose files whose metadata they checked.
pub fn read_source(path: &Path) -> io::Result<Vec<u8>> {
    if let Some(file) = mounted(path) {
        return file.files.read_indexed(&file.name, u64::MAX);
    }
    fs::read(path)
}

/// `path`'s bytes: from its prepared root's data file when that holds it,
/// where a file the data file doesn't have is missing (`NotFound`, without
/// asking the disk: a texture's `.mcmeta` or LabPBR maps, mostly absent);
/// else from the disk.
pub fn read(path: &Path) -> io::Result<Vec<u8>> {
    read_prepared(path, u64::MAX).unwrap_or_else(|| fs::read(path))
}

/// The files under `dir` (a folder of a prepared root) and its subfolders, as
/// `/`-separated paths from `dir` in name order, from the root's data file
/// without listing the disk: empty when it holds none there. `None` when no
/// data file holds `dir` (walk the folder).
pub fn files_under(dir: &Path) -> Option<Vec<String>> {
    let (files, rel) = find(dir)?;
    Some(indexed_files(&files, &rel, ""))
}

fn directory_prefix(dir: &str) -> String {
    if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    }
}

fn indexed_files(files: &PreparedFiles, dir: &str, prefix: &str) -> Vec<String> {
    let mut key = directory_prefix(dir);
    let start = key.len();
    key.push_str(prefix);
    files
        .with_prefix(&key)
        .map(|name| name[start..].to_owned())
        .collect()
}

/// Direct subfolders contributed by the prepared file, to merge with the
/// folders on disk. Skip each subtree in the sorted index: a single namespace
/// can contain thousands of files.
pub fn subfolders(dir: &Path) -> Vec<String> {
    let Some((files, rel)) = find(dir) else {
        return Vec::new();
    };
    indexed_subfolders(&files, &rel)
}

fn indexed_subfolders(files: &PreparedFiles, dir: &str) -> Vec<String> {
    let prefix = directory_prefix(dir);
    let mut entries = files.at_or_after(&prefix);
    let mut folders = Vec::new();
    while let Some((first, rest)) = entries.split_first() {
        let name = files.name(first);
        let Some(relative) = name.strip_prefix(&prefix) else {
            break;
        };
        entries = rest;
        if let Some((folder, _)) = relative.split_once('/') {
            folders.push(folder.to_owned());
            let subtree = &name[..prefix.len() + folder.len() + 1];
            let end = rest.partition_point(|e| files.name(e).starts_with(subtree));
            entries = &rest[end..];
        }
    }
    folders
}

/// At most the first `max` bytes of `path`, from where [`read`] takes them:
/// a header, without reading the whole file.
pub fn read_head(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    read_prepared(path, max).unwrap_or_else(|| {
        let mut bytes = Vec::new();
        io::Read::read_to_end(&mut io::Read::take(File::open(path)?, max), &mut bytes)?;
        Ok(bytes)
    })
}

/// [`read`] as UTF-8 text.
pub fn read_to_string(path: &Path) -> io::Result<String> {
    String::from_utf8(read(path)?).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Write `root`'s file from its folders: through a temporary file renamed
/// into place, so a reader sees the old file or the new one. Nothing is
/// written for a root without `horizon-resources.json`.
pub fn write(root: &Path) -> io::Result<()> {
    write_with_readers(root, 1)
}

/// [`write`], reading the folders' files on `readers` threads: a virus scanner
/// delays each file's first open, and scans several at once when several are
/// asked for. The threads run at normal priority: not for a game being played.
pub fn write_with_readers(root: &Path, readers: usize) -> io::Result<()> {
    let source = fs::read(root.join(SOURCE))?;
    let canonical = fs::canonicalize(root)?;
    let root_bytes = canonical.as_os_str().as_encoded_bytes();
    let mut files = Vec::new();
    for folder in FOLDERS {
        walk(&root.join(folder), folder, &mut files)?;
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let pool_len: usize = files.iter().map(|(n, _, _)| n.len()).sum();
    let data_start = HEADER as u64
        + pad(root_bytes.len() as u64)
        + pad(source.len() as u64)
        + (files.len() * ENTRY) as u64
        + pad(pool_len as u64);
    let tmp = root.join(format!("{FILE_NAME}.{}.tmp", std::process::id()));
    remove_abandoned(root);
    let result = (|| {
        let mut out = BufWriter::new(File::create(&tmp)?);
        out.write_all(&MAGIC)?;
        out.write_all(&VERSION.to_le_bytes())?;
        out.write_all(
            &u32::try_from(files.len())
                .map_err(io::Error::other)?
                .to_le_bytes(),
        )?;
        for len in [root_bytes.len(), source.len(), pool_len] {
            out.write_all(&(len as u64).to_le_bytes())?;
        }
        write_padded(&mut out, root_bytes)?;
        write_padded(&mut out, &source)?;
        let (mut name_at, mut data_at) = (0u32, data_start);
        for (name, _, len) in &files {
            out.write_all(&name_at.to_le_bytes())?;
            out.write_all(&(name.len() as u32).to_le_bytes())?;
            out.write_all(&data_at.to_le_bytes())?;
            out.write_all(&len.to_le_bytes())?;
            name_at += name.len() as u32;
            data_at += len;
        }
        write_padded(
            &mut out,
            files
                .iter()
                .flat_map(|(n, _, _)| n.bytes())
                .collect::<Vec<_>>()
                .as_slice(),
        )?;
        for batch in files.chunks(READ_BATCH) {
            for bytes in read_listed(batch, readers)? {
                out.write_all(&bytes)?;
            }
        }
        out.into_inner()
            .map_err(io::IntoInnerError::into_error)?
            .sync_all()?;
        fs::rename(&tmp, root.join(FILE_NAME))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// How many files [`write_with_readers`] holds in memory at once.
const READ_BATCH: usize = 512;

/// `files`' bytes in their order, read on `readers` threads.
fn read_listed(files: &[(String, PathBuf, u64)], readers: usize) -> io::Result<Vec<Vec<u8>>> {
    if readers <= 1 {
        return files.iter().map(read_listed_file).collect();
    }
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..readers)
            .map(|_| {
                scope.spawn(|| -> io::Result<Vec<(usize, Vec<u8>)>> {
                    let mut read = Vec::new();
                    loop {
                        let at = next.fetch_add(1, Ordering::Relaxed);
                        let Some(file) = files.get(at) else {
                            return Ok(read);
                        };
                        read.push((at, read_listed_file(file)?));
                    }
                })
            })
            .collect();
        let mut bytes = vec![Vec::new(); files.len()];
        for worker in workers {
            let read = worker
                .join()
                .map_err(|_| io::Error::other("a reader stopped"))??;
            for (at, file) in read {
                bytes[at] = file;
            }
        }
        Ok(bytes)
    })
}

fn read_listed_file((_, path, len): &(String, PathBuf, u64)) -> io::Result<Vec<u8>> {
    let bytes = fs::read(path)?;
    // Changed since it was listed: the offsets would be wrong.
    if bytes.len() as u64 != *len {
        return Err(io::Error::other(format!("{} changed", path.display())));
    }
    Ok(bytes)
}

/// Removes the temporary files of writers that stopped midway (the game or the
/// launcher closed). One still being written on Windows can't be removed; on
/// Unix its writer's rename fails, and a later start writes the file.
fn remove_abandoned(root: &Path) {
    let prefix = format!("{FILE_NAME}.");
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        let name = entry.file_name();
        if name
            .to_str()
            .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".tmp"))
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The files under `dir` (named `name` from the root) this holds, with their
/// paths and sizes.
fn walk(dir: &Path, name: &str, out: &mut Vec<(String, PathBuf, u64)>) -> io::Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let Some(file_name) = entry.file_name().to_str().map(str::to_owned) else {
            // A name a reader of the file couldn't ask for: list the folder instead.
            return Err(io::Error::other(format!("{} is not UTF-8", path.display())));
        };
        let child = format!("{name}/{file_name}");
        let meta = fs::metadata(&path)?;
        if meta.is_dir() {
            walk(&path, &child, out)?;
        } else if holds_file(&child) {
            out.push((child, path, meta.len()));
        }
    }
    Ok(())
}

fn pad(len: u64) -> u64 {
    len.next_multiple_of(8)
}

fn write_padded(out: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    out.write_all(bytes)?;
    out.write_all(&[0; 8][..(pad(bytes.len() as u64) as usize - bytes.len())])
}

#[cfg(unix)]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
}
#[cfg(windows)]
fn read_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        match std::os::windows::fs::FileExt::seek_read(file, buf, offset) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                buf = &mut buf[n..];
                offset += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
#[cfg(not(any(unix, windows)))]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    use std::io::Seek;
    static LOCK: Mutex<()> = Mutex::new(());
    let _held = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut file = file;
    file.seek(io::SeekFrom::Start(offset))?;
    file.read_exact(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A prepared root with a few files, as `horizon-prepare` leaves it.
    fn root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("hz-prepared-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (name, bytes) in [
            (SOURCE, &b"{\"client_sha256\":\"a\"}"[..]),
            ("data/minecraft/recipe/stick.json", b"{\"stick\":1}"),
            ("data/minecraft/recipe/brewing/awkward.json", b"{}"),
            ("data/minecraft/tags/item/logs.json", b"[1,2,3]"),
            ("assets/minecraft/textures/block/stone.png", b"\x89PNG..."),
            ("assets/minecraft/sounds/ambient/cave1.ogg", b"OggS"),
            (
                "worldgen/structure/minecraft/fossil/spine_1.nbt",
                b"\x1f\x8b",
            ),
            ("worldgen/biomes.json", b"{}"),
            ("facts.json", b"{}"),
        ] {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        root
    }

    #[test]
    fn bundled_files_share_the_prepared_lookup_and_keep_deferred_media() {
        let root = root("bundle");
        let assets = root.join("assets");
        let sounds = assets.join("minecraft/sounds");
        let locale = assets.join("minecraft/lang/fr_ca.json");
        fs::create_dir_all(locale.parent().unwrap()).unwrap();
        fs::write(&locale, b"lang").unwrap();
        install_bundle(
            root.clone(),
            br#"[
                ["assets/minecraft/sounds/ambient/cave1.ogg",null,4],
                ["data/test/recipes/\u0061.json",3,2],
                ["assets/minecraft/lang/fr_ca.json",null,4],
                ["assets/minecraft/sounds.json",0,3],
                ["assets/empty",5,0],
                ["assets/minecraft/sounds/click.ogg",5,4],
                ["worldgen/noises.json",3,2],
                ["facts.json",3,2]
            ]"#,
            |start, out| out.copy_from_slice(&b"[1]{}OggS"[start..start + out.len()]),
        );
        assert_eq!(read(&root.join("data/test/recipes/a.json")).unwrap(), b"{}");
        assert_eq!(
            read_head(&assets.join("minecraft/sounds.json"), 2).unwrap(),
            b"[1"
        );
        assert!(read(&assets.join("empty")).unwrap().is_empty());
        assert_eq!(read(&locale).unwrap(), b"lang");
        assert_eq!(read_source(&locale).unwrap(), b"lang");
        // This loose fixture exists outside the mounted index.
        assert_eq!(
            read_source(&root.join("worldgen/biomes.json"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(read_head(&locale, 2).unwrap(), b"la");
        assert_eq!(
            mounted(&assets).unwrap().list("minecraft/sounds/"),
            [
                "minecraft/sounds/ambient/cave1.ogg",
                "minecraft/sounds/click.ogg"
            ]
        );
        assert!(is_file(&sounds.join("ambient/cave1.ogg")));
        assert!(!is_file(&assets.join("missing")));
        assert_eq!(read(&sounds.join("click.ogg")).unwrap(), b"OggS");
        assert!(mounted(root.parent().unwrap()).is_none());
        assert_eq!(mounted(&assets).unwrap().subfolders(), ["minecraft"]);
        assert_eq!(mounted(&sounds).unwrap().subfolders(), ["ambient"]);
        assert_eq!(mounted(&sounds).unwrap().list("cl"), ["click.ogg"]);
        assert_eq!(mounted(&locale).unwrap().file_size(), Some(4));
        assert!(mounted(&locale).unwrap().packed_bytes().is_none());
        assert_eq!(
            mounted(&root.join("facts.json"))
                .unwrap()
                .packed_bytes()
                .unwrap(),
            b"{}"
        );
        assert_eq!(read(&root.join("facts.json")).unwrap(), b"{}");
        let worldgen = root.join("worldgen");
        assert_eq!(files_under(&worldgen).unwrap(), ["noises.json"]);
        let (files, dir) = find(&worldgen).unwrap();
        assert_eq!(files.list(&dir).unwrap(), ["worldgen/noises.json"]);
        fs::remove_dir_all(root).unwrap();
    }

    /// A writer that stopped midway leaves its temporary file: the next write
    /// removes it, and nothing else.
    #[test]
    fn a_write_removes_what_a_stopped_writer_left() {
        let root = root("abandoned");
        let left = root.join(format!("{FILE_NAME}.1.tmp"));
        let other = root.join("other.tmp");
        fs::write(&left, b"cut short").unwrap();
        fs::write(&other, b"not ours").unwrap();
        write(&root).unwrap();
        assert!(!left.exists());
        assert!(other.exists());
        assert!(PreparedFiles::open(&root).unwrap().is_some());
        fs::remove_dir_all(&root).unwrap();
    }

    /// Several readers write the same file as one, past a batch's worth of files.
    #[test]
    fn readers_write_the_file_one_reader_writes() {
        let root = root("readers");
        for at in 0..READ_BATCH + 3 {
            let name = root.join(format!("data/minecraft/recipe/r{at}.json"));
            fs::write(name, format!("{{\"at\":{at}}}")).unwrap();
        }
        write(&root).unwrap();
        let one = fs::read(root.join(FILE_NAME)).unwrap();
        write_with_readers(&root, 4).unwrap();
        assert!(one == fs::read(root.join(FILE_NAME)).unwrap());
        fs::remove_dir_all(&root).unwrap();
    }

    /// A file that can't be read is an error however many readers there are.
    #[test]
    fn a_reader_error_stops_the_write() {
        let root = root("reader-error");
        let gone = root.join("gone");
        let listed = [("gone".to_owned(), gone, 1)];
        assert!(read_listed(&listed, 1).is_err());
        assert!(read_listed(&listed, 4).is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    /// Every file of its folders reads back as the folder has it; the sounds
    /// and the top-level tables are left to the folder.
    #[test]
    fn the_file_reads_and_lists_what_the_folders_hold() {
        let root = root("reads");
        write(&root).unwrap();
        let files = PreparedFiles::open(&root).unwrap().unwrap();
        for name in [
            "data/minecraft/recipe/stick.json",
            "data/minecraft/recipe/brewing/awkward.json",
            "data/minecraft/tags/item/logs.json",
            "assets/minecraft/textures/block/stone.png",
        ] {
            assert_eq!(
                files.read(name).unwrap().unwrap(),
                fs::read(root.join(name)).unwrap()
            );
        }
        assert!(
            files
                .read("assets/minecraft/sounds/ambient/cave1.ogg")
                .is_none()
        );
        assert!(files.read("facts.json").is_none());
        assert!(files.read("worldgen/biomes.json").is_none());
        assert_eq!(
            files
                .read("worldgen/structure/minecraft/fossil/spine_1.nbt")
                .unwrap()
                .unwrap(),
            b"\x1f\x8b"
        );
        assert!(files.read("data/minecraft/recipe/missing.json").is_none());
        assert_eq!(
            files.list("data/minecraft/recipe").unwrap(),
            [
                "data/minecraft/recipe/brewing/awkward.json",
                "data/minecraft/recipe/stick.json"
            ]
        );
        // `recipe` is not a prefix of `recipes`.
        assert!(files.list("data/minecraft/recipes").is_none());
        assert!(files.list("worldgen").is_none());
        let _ = fs::remove_dir_all(&root);
    }

    /// A file from another preparation, damaged, or a link from another
    /// root's mirror is not used: the folder is read instead.
    #[test]
    fn a_file_that_does_not_match_its_root_is_not_used() {
        let root = root("stale");
        write(&root).unwrap();
        fs::write(root.join(SOURCE), b"{\"client_sha256\":\"b\"}").unwrap();
        assert!(
            PreparedFiles::open(&root).unwrap().is_none(),
            "another preparation"
        );

        write(&root).unwrap();
        let bin = root.join(FILE_NAME);
        let bytes = fs::read(&bin).unwrap();
        fs::write(&bin, &bytes[..bytes.len() - 3]).unwrap();
        assert!(PreparedFiles::open(&root).unwrap().is_none(), "cut short");

        write(&root).unwrap();
        // A mirror of the root (a resource pack's, a content mod's) holding a
        // copy of its file and its horizon-resources.json.
        let mirror =
            std::env::temp_dir().join(format!("hz-prepared-mirror-{}", std::process::id()));
        let _ = fs::remove_dir_all(&mirror);
        fs::create_dir_all(&mirror).unwrap();
        fs::copy(&bin, mirror.join(FILE_NAME)).unwrap();
        fs::copy(root.join(SOURCE), mirror.join(SOURCE)).unwrap();
        assert!(
            PreparedFiles::open(&mirror).unwrap().is_none(),
            "another root's copy"
        );
        #[cfg(unix)]
        {
            fs::remove_file(mirror.join(FILE_NAME)).unwrap();
            std::os::unix::fs::symlink(&bin, mirror.join(FILE_NAME)).unwrap();
            assert!(
                PreparedFiles::open(&mirror).unwrap().is_none(),
                "another root's link"
            );
        }
        let _ = fs::remove_dir_all(&mirror);
        let _ = fs::remove_dir_all(&root);
    }

    /// A folder's files come from the file, without the disk: one added since
    /// isn't listed (as `read` doesn't find it), and a folder it holds nothing
    /// in is empty. Outside its folders, the disk is walked.
    #[test]
    fn files_under_lists_a_folder_from_the_file() {
        let root = root("under");
        write(&root).unwrap();
        fs::write(root.join("assets/minecraft/textures/block/added.png"), b"x").unwrap();
        assert_eq!(
            files_under(&root.join("assets/minecraft/textures")).unwrap(),
            ["block/stone.png"]
        );
        assert_eq!(
            files_under(&root.join("worldgen/structure")).unwrap(),
            ["minecraft/fossil/spine_1.nbt"]
        );
        assert!(
            files_under(&root.join("assets/minecraft/textures/entity"))
                .unwrap()
                .is_empty()
        );
        assert_eq!(files_under(&root.join("worldgen")), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn subfolders_skip_loose_files_and_keep_adjacent_namespaces() {
        let root = root("folders");
        let data = root.join("data");
        fs::write(data.join("pack.json"), b"{}").unwrap();
        for name in ["mine", "mine-extra", "mod"] {
            let dir = data.join(name).join("recipe");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("item.json"), b"{}").unwrap();
        }
        write(&root).unwrap();
        fs::remove_dir_all(&data).unwrap();
        let mut names = subfolders(&data);
        names.sort();
        assert_eq!(names, ["mine", "mine-extra", "minecraft", "mod"]);
        let _ = fs::remove_dir_all(&root);
    }

    /// `find` gives the file and the path from its root for a folder under a
    /// root that has one, and nothing elsewhere.
    #[test]
    fn find_walks_up_to_the_root_with_a_file() {
        let root = root("find");
        write(&root).unwrap();
        let (_, rel) = find(&root.join("data/minecraft/recipe")).unwrap();
        assert_eq!(rel, "data/minecraft/recipe");
        let (_, rel) = find(&root.join("worldgen/structure/minecraft")).unwrap();
        assert_eq!(rel, "worldgen/structure/minecraft");
        // The top-level tables beside the structures stay on the disk.
        assert!(find(&root.join("worldgen")).is_none());
        assert!(find(&root.join("worldgen/biomes.json")).is_none());
        let _ = fs::remove_dir_all(&root);
    }

    /// Under a root with a file, a file it holds reads from it and a file it
    /// doesn't is missing even when the disk has one now; a file outside its
    /// folders, or a sound, reads from the disk.
    #[test]
    fn read_takes_the_file_for_what_it_holds() {
        let root = root("read");
        write(&root).unwrap();
        let stick = root.join("data/minecraft/recipe/stick.json");
        fs::write(&stick, b"changed on disk").unwrap();
        assert_eq!(read(&stick).unwrap(), b"{\"stick\":1}");
        let added = root.join("assets/minecraft/textures/block/stone_n.png");
        fs::write(&added, b"added after").unwrap();
        assert_eq!(read(&added).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(read(&root.join("facts.json")).unwrap(), b"{}");
        let sound = root.join("assets/minecraft/sounds/ambient/cave1.ogg");
        assert_eq!(read(&sound).unwrap(), b"OggS");
        assert_eq!(read_to_string(&stick).unwrap(), "{\"stick\":1}");
        // A header: from the file for what it holds, from the disk for the rest.
        assert_eq!(read_head(&stick, 4).unwrap(), b"{\"st");
        assert_eq!(read_head(&stick, 100).unwrap(), b"{\"stick\":1}");
        assert_eq!(read_head(&sound, 2).unwrap(), b"Og");
        assert_eq!(
            read_head(&added, 2).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        let _ = fs::remove_dir_all(&root);
    }
}
