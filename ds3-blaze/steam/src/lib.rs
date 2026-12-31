//! Valve Steam Datagram Relay (SDR) + Wintun point-to-point tunnel for Dead Space 3.
//!
//! Uses a private RFC 1918 `/30` subnet (`172.31.233.0/30`), checked against
//! existing adapters before starting.

pub mod flow;
pub mod steam_api;
pub mod tunnel;
pub mod win32;
pub mod wintun;

use std::net::Ipv4Addr;

/// Steam P2P virtual port used for the tunnel.
pub const VIRTUAL_PORT: i32 = 3659;

/// Host endpoint on the private `/30` tunnel subnet (`172.31.233.0/30`).
pub const HOST_IP: Ipv4Addr = Ipv4Addr::new(172, 31, 233, 1);

/// Guest endpoint on the private `/30` tunnel subnet (`172.31.233.0/30`).
pub const GUEST_IP: Ipv4Addr = Ipv4Addr::new(172, 31, 233, 2);

/// CIDR notation of the point-to-point tunnel subnet.
pub const SUBNET_CIDR: &str = "172.31.233.0/30";

/// MTU kept at 1200 so every IPv4 packet fits in a single Valve SDR datagram.
pub const TUNNEL_MTU: u32 = 1200;

/// Magic control payload sent by the elevated Wintun bridge once the adapter is up.
pub const MAGIC_READY: &[u8; 4] = b"RDY!";

/// Magic control payload sent by the worker to stop the elevated Wintun bridge.
pub const MAGIC_STOP: &[u8; 4] = b"STOP";

/// Returns whether `ip` is one of the two valid tunnel endpoints ([`HOST_IP`] or [`GUEST_IP`]).
pub fn is_tunnel_address(ip: Ipv4Addr) -> bool {
    ip == HOST_IP || ip == GUEST_IP
}

/// Returns the opposite endpoint for a valid tunnel address, or `None` otherwise.
pub fn peer_ip(own: Ipv4Addr) -> Option<Ipv4Addr> {
    if own == HOST_IP {
        Some(GUEST_IP)
    } else if own == GUEST_IP {
        Some(HOST_IP)
    } else {
        None
    }
}

/// Returns whether `pkt` is a valid IPv4 packet within [`TUNNEL_MTU`] addressed
/// from `peer` to `own`.
///
/// Rejects non-IPv4 packets, oversized packets, packets with foreign source or
/// destination addresses, and short control payloads such as [`MAGIC_STOP`].
pub fn is_peer_packet(pkt: &[u8], own: Ipv4Addr, peer: Ipv4Addr) -> bool {
    (20..=TUNNEL_MTU as usize).contains(&pkt.len())
        && pkt[0] >> 4 == 4
        && pkt[12..16] == peer.octets()
        && pkt[16..20] == own.octets()
}

/// Returns the first address in `existing` that falls inside [`SUBNET_CIDR`].
pub fn subnet_conflict(existing: &[Ipv4Addr]) -> Option<Ipv4Addr> {
    let base = HOST_IP.octets();
    existing.iter().copied().find(|ip| {
        let o = ip.octets();
        o[0] == base[0] && o[1] == base[1] && o[2] == base[2] && (o[3] & 0xFC) == (base[3] & 0xFC)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_exact_peer_to_own_ipv4_packets() {
        let mut pkt = [0u8; 20];
        pkt[0] = 0x45;
        pkt[12..16].copy_from_slice(&GUEST_IP.octets());
        pkt[16..20].copy_from_slice(&HOST_IP.octets());
        assert!(is_peer_packet(&pkt, HOST_IP, GUEST_IP));
        assert!(!is_peer_packet(&pkt, GUEST_IP, HOST_IP));

        // Short control payload must be rejected.
        assert!(!is_peer_packet(MAGIC_STOP, HOST_IP, GUEST_IP));

        // Oversized packet must be rejected.
        let mut big = vec![0u8; TUNNEL_MTU as usize + 1];
        big[0] = 0x45;
        big[12..16].copy_from_slice(&GUEST_IP.octets());
        big[16..20].copy_from_slice(&HOST_IP.octets());
        assert!(!is_peer_packet(&big, HOST_IP, GUEST_IP));

        // Foreign destination / loopback / IPv6 must be rejected.
        pkt[16..20].copy_from_slice(&[127, 0, 0, 1]);
        assert!(!is_peer_packet(&pkt, HOST_IP, GUEST_IP));
        pkt[16..20].copy_from_slice(&HOST_IP.octets());
        pkt[0] = 0x60;
        assert!(!is_peer_packet(&pkt, HOST_IP, GUEST_IP));
    }

    #[test]
    fn validates_tunnel_addresses_and_conflicts() {
        assert!(is_tunnel_address(HOST_IP));
        assert!(is_tunnel_address(GUEST_IP));
        assert!(!is_tunnel_address(Ipv4Addr::new(192, 168, 1, 50)));
        assert_eq!(peer_ip(HOST_IP), Some(GUEST_IP));
        assert_eq!(peer_ip(GUEST_IP), Some(HOST_IP));
        assert_eq!(peer_ip(Ipv4Addr::LOCALHOST), None);

        assert_eq!(
            subnet_conflict(&[
                Ipv4Addr::new(192, 168, 1, 10),
                Ipv4Addr::new(172, 31, 233, 4)
            ]),
            None
        );
        assert_eq!(
            subnet_conflict(&[Ipv4Addr::new(172, 31, 233, 2)]),
            Some(Ipv4Addr::new(172, 31, 233, 2))
        );
    }
}
