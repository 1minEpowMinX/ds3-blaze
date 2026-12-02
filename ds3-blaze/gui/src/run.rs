//! Carrying out the work the steps ask for, off the window's thread.

use crate::elevate;
use crate::flow::guest::{GuestAction, GuestInput};
use crate::flow::host::{HostAction, HostInput};
use crate::flow::network::Network;
use ds3_blaze_core::hosts;
use ds3_blaze_core::players::Roster;
use ds3_blaze_core::server::{Config, Ports, Server, ServerHandle};
use ds3_blaze_diag::netcheck::{self, Own, Setup};
use ds3_blaze_diag::p2p::{self, Outcome, Progress, Timing};
use ds3_blaze_diag::reach;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use tokio::sync::mpsc;

/// Returns the result of `work` run on a blocking thread.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(io::Error::other)
}

/// Reads this PC's settings and checks them for the adapter holding `own`,
/// with the route to `peer` when one is given; `server` is the executable
/// that runs the server on this PC, `None` on a guest's.
///
/// # Errors
///
/// Returns the error of reading the settings through PowerShell.
fn check_network(
    own: Ipv4Addr,
    peer: Option<Ipv4Addr>,
    server: Option<PathBuf>,
) -> io::Result<Network> {
    let records = netcheck::read(peer)?;
    let holder = records
        .adapters
        .iter()
        .find(|adapter| adapter.ipv4.contains(&own));
    let vpn = holder.is_some_and(|adapter| adapter.is_vpn());
    let holder = holder.map(|adapter| adapter.name.clone());
    let own = Own::Address(own);
    let setup = Setup {
        own,
        server,
        // The window runs the direct link check itself.
        checker: std::env::current_exe().ok(),
    };
    Ok(Network {
        local: netcheck::local(&records, &setup),
        route: peer
            .map(|peer| netcheck::route(&records, peer, &own, netcheck::source_ip(peer)))
            .unwrap_or_default(),
        adapter: match peer {
            Some(_) => records.route.as_ref().map(|route| route.alias.clone()),
            None => holder,
        },
        other_vpn: netcheck::other_vpn_adapters(&records, &own)
            .into_iter()
            .map(|adapter| adapter.name.clone())
            .collect(),
        vpn,
    })
}

/// Points the game back at the EA servers through the command line, elevated.
///
/// # Errors
///
/// Returns the error [`elevate::run_cli`] gives.
pub async fn restore_hosts() -> io::Result<()> {
    elevate::run_cli(elevate::hosts_args(None)).await
}

/// Starts the server for the players in `roster`, listening on and
/// advertising `advertise`.
///
/// # Errors
///
/// Returns the error of the first listener that cannot be bound.
pub async fn start_server(advertise: Ipv4Addr, roster: Roster) -> io::Result<ServerHandle> {
    Server::start(Config {
        // Strangers on this PC's other networks find nothing; the host's own
        // redirector lookup still reaches loopback (see `Config::bind`).
        bind: advertise,
        advertise,
        ports: Ports::default(),
        players: roster,
    })
    .await
}

/// Runs the exchange with `peer` on the game's port, handing each progress
/// report to `progress`, and returns its outcome.
///
/// # Errors
///
/// Returns the error of binding the game's port.
pub async fn exchange(peer: Ipv4Addr, progress: impl Fn(Progress)) -> io::Result<Outcome> {
    let socket = p2p::bind(p2p::GAME_PORT).await?;
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let peer = SocketAddr::from((peer, p2p::GAME_PORT));
    let forward = async {
        while let Some(report) = receiver.recv().await {
            progress(report);
        }
    };
    let (outcome, ()) = tokio::join!(
        p2p::exchange(socket, peer, Timing::default(), sender),
        forward
    );
    Ok(outcome)
}

/// Carries out `action` for the guest's steps and hands each result to
/// `send`.
pub async fn guest(action: GuestAction, send: impl Fn(GuestInput) + Send + Sync) {
    let input = match action {
        GuestAction::CheckNetwork { own, peer } => GuestInput::Network(
            blocking(move || check_network(own, Some(peer), None))
                .await
                .and_then(|result| result),
        ),
        GuestAction::ReadHosts => {
            GuestInput::Hosts(blocking(hosts::status).await.and_then(|result| result))
        }
        GuestAction::Prepare { hosts, program } => GuestInput::Elevated(
            elevate::run_cli(elevate::prepare_args(hosts, program.as_deref())).await,
        ),
        GuestAction::RestoreHosts => GuestInput::Elevated(restore_hosts().await),
        GuestAction::ApplyFixes(fixes) => {
            GuestInput::Elevated(elevate::run_cli(elevate::fixes_args(&fixes)).await)
        }
        GuestAction::Reach { host, name } => {
            GuestInput::Reach(reach::run(host, host, Ports::default(), Some(&name)).await)
        }
        GuestAction::Exchange { peer } => {
            // The request starts the host's side; a host that does not take
            // it started its side on this PC's first connection, and the
            // check shows whether one runs.
            let qos = SocketAddr::from((peer, Ports::default().qos.http));
            let _ = reach::request_link(qos).await;
            GuestInput::Exchange(exchange(peer, |report| send(GuestInput::Progress(report))).await)
        }
    };
    send(input);
}

/// Carries out the host's `action` and hands each result to `send`; the
/// actions on the server and the settings are left to the window, which
/// holds them.
pub async fn host(action: HostAction, send: impl Fn(HostInput) + Send + Sync) {
    // The server runs inside the window's process, so its firewall rules are
    // the rules of the running executable.
    let server = std::env::current_exe().ok();
    let input = match action {
        HostAction::CheckNetwork { own } => HostInput::Network(
            blocking(move || check_network(own, None, server))
                .await
                .and_then(|result| result),
        ),
        HostAction::Route { own, peer } => HostInput::Route(
            blocking(move || check_network(own, Some(peer), server))
                .await
                .and_then(|result| result),
        ),
        HostAction::ReadHosts => {
            HostInput::Hosts(blocking(hosts::status).await.and_then(|result| result))
        }
        HostAction::Prepare { hosts, program } => HostInput::Elevated(
            elevate::run_cli(elevate::prepare_args(hosts, program.as_deref())).await,
        ),
        HostAction::ApplyFixes(fixes) => {
            HostInput::Elevated(elevate::run_cli(elevate::fixes_args(&fixes)).await)
        }
        // The host's game reaches its server through 127.0.0.1, and the
        // guest through the VPN address, which this checks.
        HostAction::SelfReach { own, ports } => {
            HostInput::SelfReach(reach::run(Ipv4Addr::LOCALHOST, own, ports, None).await)
        }
        HostAction::Exchange { peer } => {
            HostInput::Exchange(exchange(peer, |report| send(HostInput::Progress(report))).await)
        }
        HostAction::StartServer { .. }
        | HostAction::Rename(..)
        | HostAction::Allow(_)
        | HostAction::OnlyAllowed(_)
        | HostAction::SaveNames(_)
        | HostAction::OpenLogs
        | HostAction::StopAndRestore => return,
    };
    send(input);
}
