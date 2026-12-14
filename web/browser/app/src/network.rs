//! The browser owns one WebSocket for all clones of a connection. Reads and
//! writes may come from different WASI threads. The host waits only on the
//! calling worker and never retains a slice after an import returns.
use horizon_protocol::connection::browser::Socket;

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
    fn connect(host: *const u8, len: usize, port: u32, timeout: u32) -> i32;
    fn receive(id: i32, buf: *mut u8, len: usize, timeout: u32) -> i32;
    fn send(id: i32, buf: *const u8, len: usize) -> i32;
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
        n if n < 0 => Err(ErrorKind::ConnectionRefused.into()),
        n => Ok(n as usize),
    }
}

pub fn open(host: &str, port: u16, timeout: Duration) -> io::Result<Arc<dyn Socket>> {
    // SAFETY: host stays readable until connect returns.
    let id = unsafe { connect(host.as_ptr(), host.len(), port.into(), millis(timeout)) };
    result(id)?;
    Ok(Arc::new(Handle {
        id,
        timeout: 0.into(),
    }))
}

impl Socket for Handle {
    fn set_read_timeout(&self, timeout: Option<Duration>) {
        self.timeout
            .store(timeout.map_or(0, millis), Ordering::Relaxed);
    }

    fn shutdown(&self) {
        // SAFETY: all clones share the handle until the last one drops.
        unsafe { close(self.id) }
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
