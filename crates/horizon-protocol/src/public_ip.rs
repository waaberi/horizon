use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Whether `ip` is a public unicast address. IPv4 is not public in
/// "this network" and unspecified, loopback, private, link-local, shared (100.64/10), benchmarking, IETF,
/// documentation, multicast, reserved and broadcast. An IPv4 address carried in IPv6 (mapped, compatible, NAT64 or
/// 6to4) is judged as that IPv4 address; any other IPv6 address is public only in global unicast space (2000::/3)
/// outside the IANA special-purpose blocks that are not globally reachable.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => public_v6(v6),
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || (a == 100 && (b & 0xc0) == 64)
        || (a == 198 && (b & 0xfe) == 18)
        || (a == 192 && b == 0 && c == 0)
        || ip.is_documentation()
        || ip.is_multicast()
        || a >= 240)
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    let tail = |hi: u16, lo: u16| {
        let ([a, b], [c, d]) = (hi.to_be_bytes(), lo.to_be_bytes());
        Ipv4Addr::new(a, b, c, d)
    };
    let carried = match s {
        // Mapped and compatible (`::` and `::1` included, as 0.0.0.0 and 0.0.0.1).
        [0, 0, 0, 0, 0, 0xffff | 0, ..] => Some(tail(s[6], s[7])),
        [0x64, 0xff9b, 0, 0, 0, 0, ..] => Some(tail(s[6], s[7])),
        [0x2002, hi, lo, ..] => Some(tail(hi, lo)),
        _ => None,
    };
    if let Some(v4) = carried {
        return public_v4(v4);
    }
    // Global unicast only: this leaves out ::/8, 100::/64, 64:ff9b:1::/48, 5f00::/16, unique-local, link-local,
    // site-local and multicast, and every block not yet allocated.
    if s[0] & 0xe000 != 0x2000 {
        return false;
    }
    // IETF protocol assignments, 2001::/23: not globally reachable (Teredo, benchmarking 2001:2::/48, ORCHID
    // 2001:10::/28 among them) except the entries the registry marks so.
    if s[0] == 0x2001 && s[1] < 0x0200 {
        return matches!(s, [_, 1, 0, 0, 0, 0, 0, 1..=3])
            || s[1] == 3
            || (s[1] == 4 && s[2] == 0x112)
            || (s[1] & 0xfff0) == 0x20
            || (s[1] & 0xfff0) == 0x30;
    }
    // Documentation: 2001:db8::/32 and 3fff::/20.
    !((s[0] == 0x2001 && s[1] == 0x0db8) || (s[0] == 0x3fff && s[1] < 0x1000))
}
