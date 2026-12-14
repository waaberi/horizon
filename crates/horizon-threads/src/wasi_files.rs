//! File operations provided by the shared browser filesystem worker.
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::path::Path;

#[link(wasm_import_module = "horizon_files")]
unsafe extern "C" {
    #[link_name = "download"]
    fn offer(fd: RawFd) -> i32;
    fn session_lock(fd: RawFd, probe: bool) -> i32;
    #[link_name = "wait_for_resources"]
    fn wait_for_downloads();
}

/// Finish the initial offline download before the game can open a world.
pub fn wait_for_resources() {
    // SAFETY: Called on the game worker. The host suspends this call without
    // accessing guest memory and resumes it once all files are available.
    unsafe { wait_for_downloads() }
}

fn result(code: i32) -> io::Result<()> {
    match code {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code)),
    }
}

/// Offer a finished screenshot or world backup without copying it into WASM.
pub fn download(path: &Path) -> io::Result<()> {
    let file = File::open(path)?;
    // SAFETY: The descriptor stays open until the host snapshots the file.
    result(unsafe { offer(file.as_raw_fd()) })
}

/// Hold the session lock until this descriptor closes. The browser already
/// holds a Web Lock on the save database across tabs.
pub fn try_lock_session(file: &File) -> io::Result<()> {
    // SAFETY: The borrowed descriptor is valid throughout the call.
    result(unsafe { session_lock(file.as_raw_fd(), false) })
}

/// Listing worlds must not start a session or flush the save database.
pub fn session_locked(file: &File) -> bool {
    // SAFETY: The borrowed descriptor is valid throughout the call.
    let probe = result(unsafe { session_lock(file.as_raw_fd(), true) });
    matches!(probe, Err(e) if e.kind() == io::ErrorKind::WouldBlock)
}
