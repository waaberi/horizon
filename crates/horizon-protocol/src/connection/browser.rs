//! The WASI host supplies a blocking byte stream shared by the connection's
//! reader, writer, and shutdown handle. Native builds use TcpStream directly.
use std::{
    io,
    sync::{Arc, OnceLock},
    time::Duration,
};

pub trait Socket: Send + Sync {
    fn read(&self, out: &mut [u8]) -> io::Result<usize>;
    fn write(&self, data: &[u8]) -> io::Result<usize>;
    fn set_read_timeout(&self, timeout: Option<Duration>);
    fn shutdown(&self);
}

type Connect = fn(&str, u16, Duration) -> io::Result<Arc<dyn Socket>>;
static CONNECT: OnceLock<Connect> = OnceLock::new();

pub fn install(connect: Connect) {
    CONNECT.set(connect).expect("one socket host");
}

pub(super) fn open(host: &str, port: u16, timeout: Duration) -> io::Result<Arc<dyn Socket>> {
    let connect = CONNECT.get().ok_or(io::ErrorKind::Unsupported)?;
    connect(host, port, timeout)
}
