//! Parse the operator's list once. Only those fixed destinations have a cache
//! entry. Addresses typed into a personal launcher cannot grow the cache.
use super::{Address, StatusCode, TcpStream};
use horizon_protocol::servers::parse_address;
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

pub struct Servers(HashMap<Address, Mutex<Option<Resolved>>>);

#[derive(Clone)]
struct Resolved {
    handshake: Address,
    addresses: Arc<[SocketAddr]>,
    at: Instant,
}

impl Servers {
    pub fn new(names: impl IntoIterator<Item = String>) -> Option<Self> {
        let mut servers = HashMap::new();
        for name in names {
            let (host, port) = parse_address(&name)?;
            if host.is_empty() || port == 0 || name.starts_with('-') || name.len() > 255 {
                return None;
            }
            servers.insert((host.to_ascii_lowercase(), port), Mutex::new(None));
        }
        Some(Self(servers))
    }

    pub async fn dial(&self, address: &Address) -> Result<(TcpStream, Address), StatusCode> {
        let (host, port) = address;
        if host.is_empty() || host.len() > 255 || *port == 0 {
            return Err(StatusCode::FORBIDDEN);
        }
        let resolved = if self.0.is_empty() {
            // The personal launcher can connect to public destinations only.
            resolve(address, true).await?
        } else {
            let entry = self
                .0
                .get(&(host.to_ascii_lowercase(), *port))
                .ok_or(StatusCode::FORBIDDEN)?;
            // Coalesce a group of simultaneous pings and logins. Release the
            // lock before connecting so a slow server can't serialize users.
            let mut cached = entry.lock().await;
            if let Some(value) = cached
                .as_ref()
                .filter(|v| v.at.elapsed() < Duration::from_secs(15))
            {
                value.clone()
            } else {
                let value = resolve(address, false).await?;
                *cached = Some(value.clone());
                value
            }
        };
        let stream = TcpStream::connect(&*resolved.addresses)
            .await
            .map_err(|_| StatusCode::BAD_GATEWAY)?;
        stream
            .set_nodelay(true)
            .map_err(|_| StatusCode::BAD_GATEWAY)?;
        Ok((stream, resolved.handshake))
    }
}

async fn resolve(address: &Address, public_only: bool) -> Result<Resolved, StatusCode> {
    let (host, port) = address;
    let handshake = if *port == 25565 && host != "localhost" && host.parse::<IpAddr>().is_err() {
        let host = host.clone();
        tokio::task::spawn_blocking(move || horizon_protocol::server_redirect(&host, 25565))
            .await
            .map_err(|_| StatusCode::BAD_GATEWAY)?
    } else {
        address.clone()
    };
    // Filter the actual addresses *after* SRV and connect to that exact set.
    let addresses: Arc<[_]> = tokio::net::lookup_host((handshake.0.as_str(), handshake.1))
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?
        .filter(|addr| !public_only || horizon_protocol::is_public(addr.ip()))
        .collect();
    if addresses.is_empty() {
        return Err(StatusCode::BAD_GATEWAY);
    }
    Ok(Resolved {
        handshake,
        addresses,
        at: Instant::now(),
    })
}
