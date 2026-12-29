//! Valve Steam Datagram Relay (SDR) + Wintun point-to-point tunnel for Dead Space 3.
//!
//! Uses RFC 2544 (`198.18.233.0/30`) so the tunnel never collides with home LANs,
//! corporate VPNs, Docker, Tailscale, or Radmin.

pub mod steam_api;
pub mod tunnel;
pub mod wintun;

use std::net::Ipv4Addr;

/// Dead Space 3 Steam AppID (used to highlight friends currently in-game).
pub const DS3_APP_ID: u32 = 1238060;

/// Steamworks SDK public AppID (Spacewar) used for the SDR transport so Steam
/// does not think Dead Space 3 (`1238060`) is already running when launching the game.
pub const TUNNEL_APP_ID: u32 = 480;

/// Steam P2P virtual port used for the tunnel.
pub const VIRTUAL_PORT: i32 = 3659;

/// RFC 2544 point-to-point subnet (`198.18.233.0/30`):
/// `.1` is the host, `.2` is the guest.
pub const HOST_IP: Ipv4Addr = Ipv4Addr::new(198, 18, 233, 1);
pub const GUEST_IP: Ipv4Addr = Ipv4Addr::new(198, 18, 233, 2);
pub const SUBNET_MASK: &str = "255.255.255.252";
pub const SUBNET_CIDR: &str = "198.18.233.0/30";

/// Virtual adapter name (contains "tun", so `ds3_blaze_core::vpn::is_vpn` picks it first).
pub const ADAPTER_NAME: &str = "DS3 Steam Tunnel";

/// Firewall rule name created for the lifetime of the tunnel.
pub const FIREWALL_RULE_NAME: &str = "ds3-blaze: Steam Tunnel";

/// MTU kept at 1200 so every IPv4 packet fits in a single Valve SDR datagram.
pub const TUNNEL_MTU: u32 = 1200;

/// Returns whether `pkt` is an IPv4 packet addressed to either endpoint of `198.18.233.0/30`.
pub fn is_tunnel_ipv4_packet(pkt: &[u8]) -> bool {
    if pkt.len() < 20 {
        return false;
    }
    if (pkt[0] >> 4) != 4 {
        return false;
    }
    pkt[16] == 198 && pkt[17] == 18 && pkt[18] == 233 && (pkt[19] == 1 || pkt[19] == 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_only_tunnel_ipv4_endpoints() {
        let mut pkt = [0u8; 20];
        pkt[0] = 0x45; // IPv4
        pkt[16..20].copy_from_slice(&[198, 18, 233, 1]);
        assert!(is_tunnel_ipv4_packet(&pkt));
        pkt[19] = 2;
        assert!(is_tunnel_ipv4_packet(&pkt));
        pkt[19] = 3; // broadcast
        assert!(!is_tunnel_ipv4_packet(&pkt));
        pkt[16..20].copy_from_slice(&[224, 0, 0, 251]); // mDNS
        assert!(!is_tunnel_ipv4_packet(&pkt));
        pkt[0] = 0x60; // IPv6
        pkt[16..20].copy_from_slice(&[198, 18, 233, 1]);
        assert!(!is_tunnel_ipv4_packet(&pkt));
    }
}
