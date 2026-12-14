//! The browser already has the prepared files in a shared byte buffer. Index
//! them once in shared WASM memory so reading one does not park a game thread.
use super::{Arc, Entry, Offset, Path, PathBuf, PreparedFiles, Source};
use std::sync::OnceLock;

static BUNDLE: OnceLock<Arc<PreparedFiles>> = OnceLock::new();

/// Install the browser's immutable mount. The file worker supplies the names
/// it mounted, offsets (null for on-demand media), and lengths in bytes.
pub fn install(root: PathBuf, index: &[u8], copy: fn(usize, &mut [u8])) {
    let mut files: Vec<(String, Option<u32>, u32)> =
        serde_json::from_slice(index).expect("valid browser resource index");
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut names = String::new();
    let entries = files
        .into_iter()
        .map(|(name, offset, len)| {
            let start = names.len();
            names.push_str(&name);
            Entry {
                name: (start as u32, name.len() as u32),
                offset: offset.map_or(Offset::Deferred, |pos| Offset::Packed(pos.into())),
                len: len.into(),
            }
        })
        .collect();
    let files = PreparedFiles {
        source: Source::Bundle { root, copy },
        names: names.into(),
        entries,
    };
    assert!(BUNDLE.set(Arc::new(files)).is_ok(), "one resource mount");
}

pub(super) fn mounted() -> Option<(&'static Path, &'static Arc<PreparedFiles>)> {
    let files = BUNDLE.get()?;
    let Source::Bundle { root, .. } = &files.source else {
        unreachable!()
    };
    Some((root, files))
}

pub(super) fn open(root: &Path) -> Option<Arc<PreparedFiles>> {
    let (mount, files) = mounted()?;
    (root == mount).then(|| files.clone())
}

/// List a directory layer, including deferred media, without walking WASI.
/// Paths outside the mount (user packs, saves) keep their filesystem semantics.
pub fn list(root: &Path, dir: &Path) -> Option<Vec<String>> {
    let (mount, files) = mounted()?;
    let relative = dir.strip_prefix(root).ok()?.to_str()?;
    #[cfg(windows)]
    let relative = &relative.replace('\\', "/");
    let mut prefix = root
        .strip_prefix(mount)
        .ok()?
        .to_str()?
        .trim_end_matches(std::path::MAIN_SEPARATOR)
        .replace(std::path::MAIN_SEPARATOR, "/");
    if !prefix.is_empty() {
        prefix.push('/');
    }
    let start = prefix.len();
    if !relative.is_empty() {
        prefix.push_str(relative.trim_end_matches('/'));
        prefix.push('/');
    }
    Some(
        files
            .with_prefix(&prefix)
            .map(|n| n[start..].to_owned())
            .collect(),
    )
}
