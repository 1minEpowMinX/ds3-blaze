//! What the network check both modes run found: this PC's settings and the
//! route to the other player.

use ds3_blaze_diag::netcheck::Finding;

/// Result of a network check.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Network {
    /// Findings about this PC.
    pub local: Vec<Finding>,
    /// Findings about the route to the other player, empty without one.
    pub route: Vec<Finding>,
    /// Name of the adapter the route takes, or without another player the
    /// adapter holding this PC's address.
    pub adapter: Option<String>,
    /// Names of the VPN adapters that are up besides this PC's own.
    pub other_vpn: Vec<String>,
    /// Whether a VPN adapter holds this PC's address.
    pub vpn: bool,
}
