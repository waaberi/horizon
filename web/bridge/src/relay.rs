//! Bind the handshake and login to the selected destination and signed-in
//! identity. Pass the remaining traffic through in Horizon's wire format,
//! including compression.
use super::{Shared, auth::Account};
use axum::{
    body::Bytes,
    extract::{
        Query, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    response::Response,
};
use horizon_protocol::{
    adapter::ServerVersion,
    buf::Reader,
    crypto::{self, Cfb8},
    frame,
    ids::login::clientbound,
    packets::{handshake, login, status},
    rsa::RsaPublicKey,
};
use serde::Deserialize;
use std::{
    cell::RefCell,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
mod servers;
pub use servers::Servers;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::{Semaphore, watch},
    time::timeout,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
type Address = (String, u16);
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const BUFFER_SIZE: usize = 16 << 10;
// ConnWriter sends one encoded Minecraft frame, including its VarInt21
// length, per WebSocket message. The uncompressed packet can be larger.
const MAX_CLIENT_MESSAGE: usize = frame::MAX_FRAME + 3;
const RESERVED: usize = 2;
const PER_PLAYER: usize = 8;

pub fn extra_sockets(players: usize) -> Arc<Semaphore> {
    Arc::new(Semaphore::new(players.clamp(PER_PLAYER - RESERVED, 128)))
}

#[derive(Default)]
pub struct Sockets {
    foreground: usize,
    list: usize,
    pub games: usize,
    pub downloading: bool,
}

// List pings always use the shared pool. Unmarked connections (including
// older clients) can borrow capacity above their two reserved slots.
struct Slot {
    logout: watch::Receiver<Mutex<Sockets>>,
    pool: Arc<Semaphore>,
    list: bool,
    playing: bool,
}

impl Slot {
    fn take(
        sockets: &watch::Sender<Mutex<Sockets>>,
        pool: &Arc<Semaphore>,
        list: bool,
    ) -> Option<Self> {
        let count = sockets.borrow();
        let mut active = count.lock().unwrap();
        if active.foreground + active.list >= PER_PLAYER {
            return None;
        }
        if list {
            if active.list >= PER_PLAYER - RESERVED {
                return None;
            }
            active.list += 1;
        } else {
            if active.foreground >= RESERVED {
                pool.try_acquire().ok()?.forget();
            }
            active.foreground += 1;
        }
        Some(Self {
            logout: sockets.subscribe(),
            pool: pool.clone(),
            list,
            playing: false,
        })
    }

    fn enter_game(&mut self) {
        self.logout.borrow().lock().unwrap().games += 1;
        self.playing = true;
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let count = self.logout.borrow();
        let mut active = count.lock().unwrap();
        if self.list {
            active.list -= 1;
        } else {
            active.foreground -= 1;
            if active.foreground >= RESERVED {
                self.pool.add_permits(1);
            }
        }
        if self.playing {
            active.games -= 1;
        }
    }
}

#[test]
fn ending_an_early_ping_returns_capacity_while_the_game_stays_connected() {
    let pool = Arc::new(Semaphore::new(1));
    let first = watch::channel(Mutex::default()).0;
    let other = watch::channel(Mutex::default()).0;
    let connect = |session| Slot::take(session, &pool, false);
    let ping = connect(&first).unwrap();
    let _version = connect(&first).unwrap();
    let _game = connect(&first).unwrap();
    let _other_game = connect(&other).unwrap();
    let _other_version = connect(&other).unwrap();
    assert!(connect(&other).is_none());
    drop(ping);
    let _other_ping = connect(&other).unwrap();
    assert!(connect(&first).is_none());
}

#[derive(Deserialize)]
pub struct Target {
    host: String,
    port: u16,
    #[serde(default)]
    list: bool,
}

pub async fn socket(
    State(app): State<Shared>,
    headers: HeaderMap,
    Query(target): Query<Target>,
    upgrade: WebSocketUpgrade,
) -> std::result::Result<Response, StatusCode> {
    let (account, mut slot) = app
        .reserve(&headers, |session| {
            let slot = Slot::take(&session.sockets, &app.extra_sockets, target.list)
                .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
            Ok((session.player.clone(), slot))
        })
        .await?;
    let address = (target.host, target.port);
    // Queue only after reserving a slot in the session. Count the wait
    // against the dial deadline and cancel it on logout.
    let dial = async {
        let permit = if slot.list {
            Some(
                app.extra_sockets
                    .clone()
                    .acquire_owned()
                    .await
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
            )
        } else {
            None
        };
        let (tcp, resolved) = app.servers.dial(&address).await?;
        Ok::<_, StatusCode>((tcp, resolved, permit))
    };
    let (tcp, resolved, permit) = tokio::select! {
        _ = slot.logout.changed() => return Err(StatusCode::UNAUTHORIZED),
        result = timeout(Duration::from_secs(8), dial) =>
            result.map_err(|_| StatusCode::GATEWAY_TIMEOUT)??,
    };
    Ok(upgrade
        // Client writes are usually movement packets, while chunk data
        // travels in the other direction. Grow only for larger messages.
        .read_buffer_size(1024)
        .write_buffer_size(0)
        .max_write_buffer_size(64 << 10)
        .max_frame_size(MAX_CLIENT_MESSAGE)
        .max_message_size(MAX_CLIENT_MESSAGE)
        .on_upgrade(move |mut ws| async move {
            let _permit = permit;
            let mut logout = slot.logout.clone();
            tokio::select! {
                _ = logout.changed() => (),
                _ = run(&mut ws, tcp, address, resolved, &account, &app.http, &mut slot) => (),
            }
            let _ = timeout(Duration::from_secs(1), ws.send(Message::Close(None))).await;
        }))
}

async fn message(ws: &mut WebSocket) -> Result<Bytes> {
    // ConnWriter sends the entire frame in one write before entering play.
    let Some(Ok(Message::Binary(bytes))) = ws.recv().await else {
        return Err("missing packet".into());
    };
    Ok(bytes)
}

fn packet(bytes: Bytes, limit: usize) -> Result<Bytes> {
    let (offset, length) = frame::header(&bytes)?.ok_or("incomplete header")?;
    if bytes.len() != offset + length || length > limit {
        return Err("invalid login frame".into());
    }
    Ok(bytes.slice(offset..))
}

fn decode(body: &[u8]) -> Result<(i32, &[u8])> {
    let mut reader = Reader::new(body);
    Ok((reader.varint()?, &body[reader.position()..]))
}

// Keep the wire frame intact so even a large plugin query can be forwarded
// in WebSocket-sized slices without copying and re-prefixing the payload.
async fn server_packet(tcp: &mut TcpStream) -> Result<(Bytes, usize)> {
    let mut prefix = [0; 3];
    for i in 0..3 {
        prefix[i] = tcp.read_u8().await?;
        if let Some((offset, size)) = frame::header(&prefix[..=i])? {
            let mut packet = vec![0; offset + size];
            packet[..offset].copy_from_slice(&prefix[..offset]);
            tcp.read_exact(&mut packet[offset..]).await?;
            return Ok((packet.into(), offset));
        }
    }
    Err("invalid frame".into())
}

enum Relay {
    LegacyPing,
    Plain,
    Encrypted([u8; 16]),
}

async fn negotiate(
    ws: &mut WebSocket,
    tcp: &mut TcpStream,
    address: Address,
    resolved: Address,
    account: &Account,
    http: &super::auth::Services,
    slot: &mut Slot,
) -> Result<Relay> {
    let opening = message(ws).await?;
    if opening.starts_with(&status::LEGACY_PING_PREFIX) {
        // This is one complete, unframed request. The first two bytes also
        // happen to encode a valid modern frame length.
        if opening != status::legacy_ping_request(&address.0, address.1) {
            return Err("invalid legacy ping".into());
        }
        tcp.write_all(&opening).await?;
        return Ok(Relay::LegacyPing);
    }
    let body = packet(opening, 1024)?;
    let (id, payload) = decode(&body)?;
    let mut hello = handshake::decode_intention(id, payload, 255)?;
    if (hello.host.as_str(), hello.port) != (address.0.as_str(), address.1) {
        return Err("wrong destination".into());
    }
    match hello.intent {
        handshake::STATUS => {
            tcp.write_all(&frame::prefixed(&body)).await?;
            return Ok(Relay::Plain);
        }
        handshake::LOGIN | handshake::TRANSFER if !slot.list => {}
        _ => return Err("invalid intention".into()),
    }
    let login = packet(message(ws).await?, 1024)?;
    let (id, payload) = decode(&login)?;
    let login::Serverbound::Hello(player) = login::Serverbound::decode(id, payload)? else {
        return Err("expected login".into());
    };
    if player.name != account.name {
        return Err("wrong player".into());
    }
    let legacy = hello.protocol <= ServerVersion::V1_20_3.protocol();
    (hello.host, hello.port) = resolved;
    tcp.write_all(&frame::prefixed(
        &handshake::Serverbound::Intention(hello).encode(),
    ))
    .await?;
    tcp.write_all(&frame::prefixed(
        &login::Serverbound::Hello(login::ServerHello {
            uuid: account.uuid,
            name: account.name.clone(),
        })
        .encode(),
    ))
    .await?;

    let Some(challenge) = encryption_request(ws, tcp, legacy).await? else {
        slot.enter_game();
        return Ok(Relay::Plain);
    };
    // Derive the session hash here, from this TCP peer's challenge. The
    // browser can never supply a hash for a different connection.
    let public = RsaPublicKey::from_der(&challenge.public_key)?;
    let secret = crypto::generate_secret()?;
    let hash = crypto::server_hash(&challenge.server_id, &secret, &challenge.public_key);
    if let Err(reason) = account.join(http, &hash).await {
        let disconnect = login::Clientbound::Disconnect(login::Disconnect {
            reason_json: serde_json::json!({"translate": reason}).to_string(),
        });
        ws.send(Message::Binary(
            frame::prefixed(&disconnect.encode()).into(),
        ))
        .await?;
        return Err("session authorization denied".into());
    }
    let key = login::Serverbound::Key(login::Key {
        key: public.encrypt(&secret)?,
        challenge: public.encrypt(&challenge.challenge)?,
    });
    tcp.write_all(&frame::prefixed(&key.encode())).await?;
    slot.enter_game();
    Ok(Relay::Encrypted(secret))
}

/// Login plugins may ask a question before the encryption request. Pass
/// those exchanges through to the game. Once compression or configuration
/// starts the bridge no longer needs to read individual packets.
async fn encryption_request(
    ws: &mut WebSocket,
    tcp: &mut TcpStream,
    legacy: bool,
) -> Result<Option<login::Hello>> {
    loop {
        let (mut reply, offset) = server_packet(tcp).await?;
        let (id, payload) = decode(&reply[offset..])?;
        if id == clientbound::HELLO {
            // Before 1.20.5 every encryption challenge required a join.
            let legacy_payload = legacy.then(|| [payload, &[1]].concat());
            let payload = legacy_payload.as_deref().unwrap_or(payload);
            let login::Clientbound::Hello(challenge) = login::Clientbound::decode(id, payload)?
            else {
                return Err("invalid encryption request".into());
            };
            if challenge.should_authenticate {
                return Ok(Some(challenge));
            }
        }
        while !reply.is_empty() {
            let part = reply.split_to(reply.len().min(BUFFER_SIZE));
            ws.send(Message::Binary(part)).await?;
        }
        // Deliver the server's reason, but never count a refusal as a game.
        if id == clientbound::LOGIN_DISCONNECT {
            return Err("login rejected".into());
        }
        if !matches!(id, clientbound::CUSTOM_QUERY | clientbound::COOKIE_REQUEST) {
            return Ok(None);
        }
        let answer = packet(message(ws).await?, frame::MAX_FRAME)?;
        let (answer_id, payload) = decode(&answer)?;
        if !matches!(
            (id, login::Serverbound::decode(answer_id, payload)?),
            (
                clientbound::CUSTOM_QUERY,
                login::Serverbound::CustomQueryAnswer(_)
            ) | (
                clientbound::COOKIE_REQUEST,
                login::Serverbound::CookieResponse(_)
            )
        ) {
            return Err("unexpected login response".into());
        }
        tcp.write_all(&frame::prefixed(&answer)).await?;
    }
}

// A socket spends most of its life waiting. Keep scratch space per runtime
// worker, never across an await. Only queued data belongs to the connection.
thread_local! {
    static BUFFER: RefCell<[u8; BUFFER_SIZE]> = const { RefCell::new([0; BUFFER_SIZE]) };
}

fn receive(tcp: &TcpStream, decrypt: &mut Option<Cfb8>) -> io::Result<Bytes> {
    BUFFER.with_borrow_mut(|buffer| {
        let n = tcp.try_read(buffer)?;
        if let Some(cipher) = decrypt {
            cipher.decrypt(&mut buffer[..n]);
        }
        Ok(Bytes::copy_from_slice(&buffer[..n]))
    })
}

async fn send(tcp: &mut TcpStream, encrypt: &mut Option<Cfb8>, data: Bytes) -> io::Result<()> {
    let Some(cipher) = encrypt else {
        return tcp.write_all(&data).await;
    };
    for chunk in data.chunks(BUFFER_SIZE) {
        let pending = BUFFER.with_borrow_mut(|buffer| -> io::Result<Bytes> {
            let bytes = &mut buffer[..chunk.len()];
            bytes.copy_from_slice(chunk);
            cipher.encrypt(bytes);
            let written = match tcp.try_write(bytes) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => 0,
                Err(e) => return Err(e),
            };
            // A short write must retain the already encrypted suffix. The
            // cipher state has advanced and can never process it a second time.
            Ok(Bytes::copy_from_slice(&bytes[written..]))
        })?;
        if !pending.is_empty() {
            tcp.write_all(&pending).await?;
        }
    }
    Ok(())
}

async fn run(
    ws: &mut WebSocket,
    mut tcp: TcpStream,
    address: Address,
    resolved: Address,
    account: &Account,
    http: &super::auth::Services,
    slot: &mut Slot,
) -> Result<()> {
    let relay = timeout(
        Duration::from_secs(25),
        negotiate(ws, &mut tcp, address, resolved, account, http, slot),
    )
    .await??;
    let (mut encrypt, legacy_ping) = match relay {
        Relay::Encrypted(secret) => (Some(Cfb8::new(&secret, &secret)), false),
        Relay::Plain => (None, false),
        Relay::LegacyPing => (None, true),
    };
    let mut decrypt = encrypt.clone();
    loop {
        tokio::select! {
            message = ws.recv() => match message {
                Some(Ok(Message::Binary(data))) if !legacy_ping => {
                    timeout(WRITE_TIMEOUT, send(&mut tcp, &mut encrypt, data)).await??;
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                _ => break,
            },
            ready = tcp.readable() => {
                ready?;
                let bytes = match receive(&tcp, &mut decrypt) {
                    Ok(bytes) if bytes.is_empty() => break,
                    Ok(bytes) => bytes,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                    Err(e) => return Err(e.into()),
                };
                timeout(WRITE_TIMEOUT, ws.send(Message::Binary(bytes))).await??;
            }
            _ = tokio::time::sleep(Duration::from_secs(60)) => break,
        }
    }
    Ok(())
}
