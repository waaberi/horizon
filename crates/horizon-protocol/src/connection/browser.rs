//! The WASI host supplies both kinds of streams used by a server connection.
//! Its socket is shared by the reader, writer and shutdown handle. A server
//! pack has one reader and an optional content length.
use super::{Connection, Stream};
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

#[derive(Clone, Copy)]
pub enum Purpose {
    Join,
    ServerList,
}

type Connect = fn(&str, u16, Duration, Purpose) -> io::Result<Arc<dyn Socket>>;
pub type Pack = (Option<u64>, Box<dyn io::Read>);
type FetchPack = fn(&str, Duration) -> io::Result<Pack>;
static NETWORK: OnceLock<(Connect, FetchPack)> = OnceLock::new();

pub fn install(connect: Connect, fetch_pack: FetchPack) {
    NETWORK
        .set((connect, fetch_pack))
        .expect("one network host");
}

fn network() -> io::Result<&'static (Connect, FetchPack)> {
    NETWORK
        .get()
        .ok_or_else(|| io::ErrorKind::Unsupported.into())
}

pub(super) fn open(
    host: &str,
    port: u16,
    timeout: Duration,
    purpose: Purpose,
) -> crate::Result<Connection> {
    let (connect, _) = network()?;
    Connection::over(Stream::Browser(connect(host, port, timeout, purpose)?))
}

pub fn fetch_pack(url: &str, timeout: Duration) -> io::Result<Pack> {
    let (_, fetch) = network()?;
    fetch(url, timeout)
}
