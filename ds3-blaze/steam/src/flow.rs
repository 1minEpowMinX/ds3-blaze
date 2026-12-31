//! Pure state machine for the Steam SDR tunnel.
//!
//! Holds all connection decisions (host friend gating, guest reconnects, bridge
//! startup timeout, bridge exit handling, UI status text) without touching
//! Steamworks, sockets, or Win32 handles, so every transition has unit tests.

use crate::steam_api::{
    CONN_STATE_CLOSED_BY_PEER, CONN_STATE_CONNECTED, CONN_STATE_CONNECTING,
    CONN_STATE_PROBLEM_LOCALLY, ConnectionEvent, INVALID_CONNECTION,
};
use crate::{GUEST_IP, HOST_IP};
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

/// Time to wait for the elevated Wintun bridge to report `RDY!` before failing.
pub const BRIDGE_STARTUP_TIMEOUT: Duration = Duration::from_secs(20);

/// Delay between guest P2P reconnect attempts after a disconnect.
pub const GUEST_RECONNECT_INTERVAL: Duration = Duration::from_secs(3);

/// Which side of the point-to-point tunnel this PC takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TunnelRole {
    Host,
    Guest,
}

impl TunnelRole {
    /// Returns this role's IPv4 address on the tunnel subnet.
    pub fn own_ip(self) -> Ipv4Addr {
        match self {
            TunnelRole::Host => HOST_IP,
            TunnelRole::Guest => GUEST_IP,
        }
    }

    /// Returns the peer's IPv4 address on the tunnel subnet.
    pub fn peer_ip(self) -> Ipv4Addr {
        match self {
            TunnelRole::Host => GUEST_IP,
            TunnelRole::Guest => HOST_IP,
        }
    }
}

/// Inputs fed into [`TunnelFlow::apply`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TunnelInput {
    Start {
        role: TunnelRole,
        peer_id: u64,
        peer_name: String,
    },
    Stop,
    BridgeSpawnFailed(String),
    BridgeReady,
    BridgeExited(Option<String>),
    RelayChanged(bool),
    SteamEvent {
        event: ConnectionEvent,
        remote_name: String,
    },
    Tick,
}

/// Side effects requested by [`TunnelFlow::apply`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TunnelAction {
    SpawnBridge(Ipv4Addr),
    StopBridge,
    StartListen,
    ConnectP2P(u64),
    AcceptConnection(u32),
    CloseConnection(u32),
    CloseListenSocket,
}

/// Pure tunnel state machine.
#[derive(Clone, Debug)]
pub struct TunnelFlow {
    pub relay_ready: bool,
    pub role: Option<TunnelRole>,
    pub target_peer: Option<u64>,
    pub target_name: String,
    pub adapter_ready: bool,
    pub connected: bool,
    pub peer_name: String,
    pub conn: u32,
    pub status: String,
    pub error: Option<String>,
    started_at: Option<Instant>,
    last_reconnect: Option<Instant>,
}

impl Default for TunnelFlow {
    fn default() -> Self {
        Self {
            relay_ready: false,
            role: None,
            target_peer: None,
            target_name: String::new(),
            adapter_ready: false,
            connected: false,
            peer_name: String::new(),
            conn: INVALID_CONNECTION,
            status: "Connecting to Valve SDR...".into(),
            error: None,
            started_at: None,
            last_reconnect: None,
        }
    }
}

impl TunnelFlow {
    /// Applies `input` at `now` and returns the side effects the worker should run.
    pub fn apply(&mut self, input: TunnelInput, now: Instant) -> Vec<TunnelAction> {
        let mut actions = Vec::new();
        match input {
            TunnelInput::RelayChanged(ready) => {
                self.relay_ready = ready;
                if ready && self.role.is_none() {
                    self.status = "Valve SDR ready".into();
                }
            }

            TunnelInput::Start {
                role,
                peer_id,
                peer_name,
            } => {
                actions.extend(self.teardown(None));
                self.role = Some(role);
                self.target_peer = Some(peer_id);
                self.target_name = peer_name;
                self.adapter_ready = false;
                self.connected = false;
                self.peer_name.clear();
                self.error = None;
                self.started_at = Some(now);
                self.last_reconnect = Some(now);
                self.status = "Starting Wintun adapter (approve UAC prompt)...".into();

                actions.push(TunnelAction::SpawnBridge(role.own_ip()));
                match role {
                    TunnelRole::Host => actions.push(TunnelAction::StartListen),
                    TunnelRole::Guest => actions.push(TunnelAction::ConnectP2P(peer_id)),
                }
            }

            TunnelInput::Stop => {
                actions.extend(self.teardown(None));
            }

            TunnelInput::BridgeSpawnFailed(err) => {
                if self.role.is_some() {
                    actions.extend(self.teardown(Some(err)));
                }
            }

            TunnelInput::BridgeReady => {
                if let Some(role) = self.role {
                    self.adapter_ready = true;
                    if !self.connected {
                        self.status = match role {
                            TunnelRole::Host => {
                                format!("Waiting for {} ({})...", self.target_name, role.own_ip())
                            }
                            TunnelRole::Guest => {
                                format!("Connecting to {} ({})...", self.target_name, role.own_ip())
                            }
                        };
                    }
                }
            }

            TunnelInput::BridgeExited(reason) => {
                if self.role.is_some() {
                    let msg = reason
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| "Wintun bridge exited unexpectedly".into());
                    actions.extend(self.teardown(Some(msg)));
                }
            }

            TunnelInput::SteamEvent { event, remote_name } => {
                let Some(role) = self.role else {
                    if event.state == CONN_STATE_CONNECTING {
                        actions.push(TunnelAction::CloseConnection(event.conn));
                    }
                    return actions;
                };

                if role == TunnelRole::Host && event.state == CONN_STATE_CONNECTING {
                    if self.target_peer == Some(event.remote_steam_id) {
                        if self.conn != INVALID_CONNECTION && self.conn != event.conn {
                            actions.push(TunnelAction::CloseConnection(self.conn));
                        }
                        self.conn = event.conn;
                        actions.push(TunnelAction::AcceptConnection(event.conn));
                        self.status = format!("Incoming connection from {remote_name}...");
                    } else {
                        actions.push(TunnelAction::CloseConnection(event.conn));
                    }
                    return actions;
                }

                if event.conn != self.conn {
                    return actions;
                }

                match event.state {
                    CONN_STATE_CONNECTED => {
                        self.connected = true;
                        self.peer_name = remote_name.clone();
                        self.status = format!("Connected to {remote_name}");
                    }
                    CONN_STATE_CLOSED_BY_PEER | CONN_STATE_PROBLEM_LOCALLY => {
                        actions.push(TunnelAction::CloseConnection(self.conn));
                        self.conn = INVALID_CONNECTION;
                        self.connected = false;
                        self.peer_name.clear();
                        self.last_reconnect = Some(now);
                        self.status = match role {
                            TunnelRole::Host => {
                                format!("{} disconnected. Waiting...", self.target_name)
                            }
                            TunnelRole::Guest => "Disconnected. Reconnecting...".into(),
                        };
                    }
                    _ => {}
                }
            }

            TunnelInput::Tick => {
                let Some(role) = self.role else {
                    return actions;
                };

                if !self.adapter_ready
                    && let Some(started) = self.started_at
                    && now.saturating_duration_since(started) >= BRIDGE_STARTUP_TIMEOUT
                {
                    actions
                        .extend(self.teardown(Some("Wintun adapter did not start in time".into())));
                    return actions;
                }

                if role == TunnelRole::Guest
                    && self.conn == INVALID_CONNECTION
                    && let Some(peer_id) = self.target_peer
                    && self.last_reconnect.is_none_or(|t| {
                        now.saturating_duration_since(t) >= GUEST_RECONNECT_INTERVAL
                    })
                {
                    self.last_reconnect = Some(now);
                    actions.push(TunnelAction::ConnectP2P(peer_id));
                }
            }
        }
        actions
    }

    /// Records the connection handle returned by `ConnectP2P`.
    pub fn set_connection(&mut self, conn: u32) {
        self.conn = conn;
    }

    fn teardown(&mut self, error: Option<String>) -> Vec<TunnelAction> {
        let mut actions = Vec::new();
        if self.role.is_some() {
            actions.push(TunnelAction::StopBridge);
        }
        if self.conn != INVALID_CONNECTION {
            actions.push(TunnelAction::CloseConnection(self.conn));
            self.conn = INVALID_CONNECTION;
        }
        if self.role == Some(TunnelRole::Host) {
            actions.push(TunnelAction::CloseListenSocket);
        }
        self.role = None;
        self.target_peer = None;
        self.target_name.clear();
        self.adapter_ready = false;
        self.connected = false;
        self.peer_name.clear();
        self.started_at = None;
        self.last_reconnect = None;
        self.error = error;
        self.status = if self.relay_ready {
            "Valve SDR ready".into()
        } else {
            "Connecting to Valve SDR...".into()
        };
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRIEND_A: u64 = 76561198000000001;
    const FRIEND_B: u64 = 76561198000000002;

    #[test]
    fn host_accepts_only_selected_friend_and_rejects_others() {
        let t0 = Instant::now();
        let mut flow = TunnelFlow::default();
        flow.apply(TunnelInput::RelayChanged(true), t0);

        let actions = flow.apply(
            TunnelInput::Start {
                role: TunnelRole::Host,
                peer_id: FRIEND_A,
                peer_name: "Carver".into(),
            },
            t0,
        );
        assert_eq!(
            actions,
            vec![
                TunnelAction::SpawnBridge(HOST_IP),
                TunnelAction::StartListen
            ]
        );
        flow.apply(TunnelInput::BridgeReady, t0);
        assert!(flow.adapter_ready);

        // Another Steam friend tries to connect: must be rejected.
        let actions = flow.apply(
            TunnelInput::SteamEvent {
                event: ConnectionEvent {
                    conn: 10,
                    remote_steam_id: FRIEND_B,
                    state: CONN_STATE_CONNECTING,
                },
                remote_name: "Stranger".into(),
            },
            t0,
        );
        assert_eq!(actions, vec![TunnelAction::CloseConnection(10)]);
        assert_eq!(flow.conn, INVALID_CONNECTION);

        // Selected friend connects: accepted.
        let actions = flow.apply(
            TunnelInput::SteamEvent {
                event: ConnectionEvent {
                    conn: 11,
                    remote_steam_id: FRIEND_A,
                    state: CONN_STATE_CONNECTING,
                },
                remote_name: "Carver".into(),
            },
            t0,
        );
        assert_eq!(actions, vec![TunnelAction::AcceptConnection(11)]);

        flow.apply(
            TunnelInput::SteamEvent {
                event: ConnectionEvent {
                    conn: 11,
                    remote_steam_id: FRIEND_A,
                    state: CONN_STATE_CONNECTED,
                },
                remote_name: "Carver".into(),
            },
            t0,
        );
        assert!(flow.connected);

        // Same friend reconnects: old connection closed, new one accepted.
        let actions = flow.apply(
            TunnelInput::SteamEvent {
                event: ConnectionEvent {
                    conn: 12,
                    remote_steam_id: FRIEND_A,
                    state: CONN_STATE_CONNECTING,
                },
                remote_name: "Carver".into(),
            },
            t0,
        );
        assert_eq!(
            actions,
            vec![
                TunnelAction::CloseConnection(11),
                TunnelAction::AcceptConnection(12),
            ]
        );
    }

    #[test]
    fn guest_reconnects_after_disconnect_and_stops_on_bridge_exit() {
        let t0 = Instant::now();
        let mut flow = TunnelFlow::default();
        flow.apply(TunnelInput::RelayChanged(true), t0);

        let actions = flow.apply(
            TunnelInput::Start {
                role: TunnelRole::Guest,
                peer_id: FRIEND_A,
                peer_name: "Isaac".into(),
            },
            t0,
        );
        assert_eq!(
            actions,
            vec![
                TunnelAction::SpawnBridge(GUEST_IP),
                TunnelAction::ConnectP2P(FRIEND_A),
            ]
        );
        flow.set_connection(20);
        flow.apply(TunnelInput::BridgeReady, t0);
        flow.apply(
            TunnelInput::SteamEvent {
                event: ConnectionEvent {
                    conn: 20,
                    remote_steam_id: FRIEND_A,
                    state: CONN_STATE_CONNECTED,
                },
                remote_name: "Isaac".into(),
            },
            t0,
        );
        assert!(flow.connected);

        // Peer disconnects.
        let actions = flow.apply(
            TunnelInput::SteamEvent {
                event: ConnectionEvent {
                    conn: 20,
                    remote_steam_id: FRIEND_A,
                    state: CONN_STATE_CLOSED_BY_PEER,
                },
                remote_name: "Isaac".into(),
            },
            t0,
        );
        assert_eq!(actions, vec![TunnelAction::CloseConnection(20)]);
        assert!(!flow.connected);

        // Too early to reconnect.
        assert!(
            flow.apply(TunnelInput::Tick, t0 + Duration::from_secs(1))
                .is_empty()
        );

        // After reconnect interval, tries again.
        let actions = flow.apply(TunnelInput::Tick, t0 + GUEST_RECONNECT_INTERVAL);
        assert_eq!(actions, vec![TunnelAction::ConnectP2P(FRIEND_A)]);
        flow.set_connection(21);

        // Bridge dies unexpectedly: tunnel tears down and surfaces error immediately.
        let actions = flow.apply(
            TunnelInput::BridgeExited(Some("wintun.dll not found".into())),
            t0 + GUEST_RECONNECT_INTERVAL,
        );
        assert_eq!(
            actions,
            vec![TunnelAction::StopBridge, TunnelAction::CloseConnection(21),]
        );
        assert_eq!(flow.role, None);
        assert!(!flow.connected);
        assert_eq!(flow.error.as_deref(), Some("wintun.dll not found"));
    }

    #[test]
    fn startup_times_out_if_bridge_never_reports_ready() {
        let t0 = Instant::now();
        let mut flow = TunnelFlow::default();
        flow.apply(
            TunnelInput::Start {
                role: TunnelRole::Host,
                peer_id: FRIEND_A,
                peer_name: "Carver".into(),
            },
            t0,
        );
        assert!(
            flow.apply(TunnelInput::Tick, t0 + Duration::from_secs(5))
                .is_empty()
        );
        let actions = flow.apply(TunnelInput::Tick, t0 + BRIDGE_STARTUP_TIMEOUT);
        assert_eq!(
            actions,
            vec![TunnelAction::StopBridge, TunnelAction::CloseListenSocket]
        );
        assert!(flow.error.is_some());
    }
}
