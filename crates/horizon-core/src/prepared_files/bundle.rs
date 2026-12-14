//! The browser already has the prepared files in a shared byte buffer. Index
//! them once in shared WASM memory so reading one does not park a game thread.
use super::{Arc, Entry, MountedPath, Offset, Path, PathBuf, PreparedFiles, Source};
use std::sync::OnceLock;

static BUNDLE: OnceLock<Arc<PreparedFiles>> = OnceLock::new();

/// Install the browser's immutable mount. The file worker supplies the names
/// it mounted, offsets (null for on-demand media), and lengths in bytes.
pub fn install(root: PathBuf, index: &[u8], copy: fn(usize, &mut [u8])) {
    #[derive(serde::Deserialize)]
    struct Asset<'a>(#[serde(borrow)] std::borrow::Cow<'a, str>, Option<u32>, u32);
    let mut files: Vec<Asset<'_>> =
        serde_json::from_slice(index).expect("valid browser resource index");
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut names = String::with_capacity(files.iter().map(|f| f.0.len()).sum());
    let entries = files
        .into_iter()
        .map(|Asset(name, offset, len)| {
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

/// Resolve a path inside the resource mount, including absent entries.
pub fn mounted(path: &Path) -> Option<MountedPath<'_>> {
    let files = BUNDLE.get()?;
    let Source::Bundle { root, .. } = &files.source else {
        unreachable!()
    };
    let name = path.strip_prefix(root).ok()?.to_str()?;
    #[cfg(windows)]
    let name = name.replace('\\', "/");
    Some(MountedPath {
        files,
        name: name.into(),
    })
}
