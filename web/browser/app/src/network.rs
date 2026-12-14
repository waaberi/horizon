//! The browser owns one WebSocket for all clones of a connection. Reads and
//! writes may come from different WASI threads. The host waits only on the
//! calling worker and never retains a slice after an import returns.
use horizon_protocol::connection::browser::{Pack, Purpose, Socket};

use std::{
    io::{self, ErrorKind},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

#[link(wasm_import_module = "horizon_net")]
unsafe extern "C" {
    fn connect(host: *const u8, len: usize, port: u32, timeout: u32, list: u32) -> i32;
    fn pack_open(url: *const u8, len: usize, timeout: u32, size: *mut i32) -> i32;
    fn receive(id: i32, buf: *mut u8, len: usize, timeout: u32) -> i32;
    fn send(id: i32, buf: *const u8, len: usize) -> i32;
    fn shutdown(id: i32);
    fn close(id: i32);
}

struct Handle {
    id: i32,
    timeout: AtomicU32,
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle belongs to this connection. Close is idempotent.
        unsafe { close(self.id) }
    }
}

fn millis(timeout: Duration) -> u32 {
    timeout.as_millis().clamp(1, i32::MAX as u128) as u32
}

fn result(value: i32) -> io::Result<usize> {
    match value {
        -2 => Err(ErrorKind::TimedOut.into()),
        status @ -599..=-400 => Err(io::Error::other(format!("HTTP {}", -status))),
        n if n < 0 => Err(ErrorKind::ConnectionRefused.into()),
        n => Ok(n as usize),
    }
}

pub fn open(
    host: &str,
    port: u16,
    timeout: Duration,
    purpose: Purpose,
) -> io::Result<Arc<dyn Socket>> {
    let list = matches!(purpose, Purpose::ServerList);
    // SAFETY: host stays readable until connect returns.
    let id = unsafe {
        connect(
            host.as_ptr(),
            host.len(),
            port.into(),
            millis(timeout),
            list.into(),
        )
    };
    result(id)?;
    Ok(Arc::new(Handle {
        id,
        timeout: 0.into(),
    }))
}

/// A pack's body uses the same bounded reads and close as a socket.
pub fn pack(url: &str, timeout: Duration) -> io::Result<Pack> {
    let mut size = -1;
    let timeout = millis(timeout);
    // SAFETY: the URL and size slot remain live until the blocking call returns.
    let id = unsafe { pack_open(url.as_ptr(), url.len(), timeout, &mut size) };
    result(id)?;
    let stream = Handle {
        id,
        timeout: timeout.into(),
    };
    Ok((size.try_into().ok(), Box::new(stream)))
}

impl io::Read for Handle {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        Socket::read(self, out)
    }
}

impl Socket for Handle {
    fn set_read_timeout(&self, timeout: Option<Duration>) {
        self.timeout
            .store(timeout.map_or(0, millis), Ordering::Relaxed);
    }

    fn shutdown(&self) {
        // SAFETY: all clones share the handle until the last one drops.
        // A writer can stop the transport while the reader drains a disconnect.
        unsafe { shutdown(self.id) }
    }

    fn read(&self, out: &mut [u8]) -> io::Result<usize> {
        // SAFETY: receive fills at most out.len() bytes synchronously.
        result(unsafe {
            receive(
                self.id,
                out.as_mut_ptr(),
                out.len(),
                self.timeout.load(Ordering::Relaxed),
            )
        })
    }

    fn write(&self, data: &[u8]) -> io::Result<usize> {
        // SAFETY: send copies data before returning.
        result(unsafe { send(self.id, data.as_ptr(), data.len()) })
    }
}
