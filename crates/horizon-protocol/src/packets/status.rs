//! Status state: server list ping.
use crate::{
    buf::{Long, Str},
    packet, packet_enum,
    packets::Empty,
};

packet!(StatusResponse { json: String => Str });
packet!(Ping { time: i64 => Long });

packet_enum!(Clientbound, crate::ids::status::clientbound {
    StatusResponse(StatusResponse) = STATUS_RESPONSE,
    PongResponse(Ping) = PONG_RESPONSE,
});
packet_enum!(Serverbound, crate::ids::status::serverbound {
    StatusRequest(Empty) = STATUS_REQUEST,
    PingRequest(Ping) = PING_REQUEST,
});

pub const LEGACY_PING_PREFIX: [u8; 3] = [0xfe, 0x01, 0xfa];

/// `LegacyProtocolUtils.writeLegacyString`: the UTF-16 length, then UTF-16BE.
fn write_legacy_string(out: &mut Vec<u8>, s: &str) {
    let units: Vec<u16> = s.encode_utf16().collect();
    out.extend_from_slice(&(units.len() as u16).to_be_bytes());
    for unit in units {
        out.extend_from_slice(&unit.to_be_bytes());
    }
}

/// `LegacyServerPinger.channelActive`: the 1.6 `0xFE 0x01 0xFA MC|PingHost` request.
pub fn legacy_ping_request(host: &str, port: u16) -> Vec<u8> {
    let mut out = LEGACY_PING_PREFIX.to_vec();
    write_legacy_string(&mut out, "MC|PingHost");
    let mut payload = vec![127];
    write_legacy_string(&mut payload, host);
    payload.extend_from_slice(&i32::from(port).to_be_bytes());
    out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    out.extend_from_slice(&payload);
    out
}

// Generated retained-allocation traversals; regenerate with protocol-retained-gen.

// End generated retained traversals.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packets::round_trip;

    #[test]
    fn status_round_trips() {
        round_trip(
            Clientbound::StatusResponse(StatusResponse {
                json: "{\"version\":{}}".into(),
            }),
            Clientbound::encode,
            Clientbound::decode,
        );
        round_trip(
            Clientbound::PongResponse(Ping { time: 123 }),
            Clientbound::encode,
            Clientbound::decode,
        );
        round_trip(
            Serverbound::StatusRequest(Empty),
            Serverbound::encode,
            Serverbound::decode,
        );
        round_trip(
            Serverbound::PingRequest(Ping { time: -5 }),
            Serverbound::encode,
            Serverbound::decode,
        );
    }
}
