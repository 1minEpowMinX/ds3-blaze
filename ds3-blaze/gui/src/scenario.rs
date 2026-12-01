//! Scenarios that drive the host's flow against a real server, carrying out
//! the flow's actions on it as the window does.

use crate::flow::host::{HostAction, HostFlow, HostInput};
use crate::flow::network::Network;
use crate::flow::step::Click;
use ds3_blaze_core::hosts::State;
use ds3_blaze_core::players::Roster;
use ds3_blaze_core::server::{Config, Ports, Server, ServerHandle};
use std::collections::BTreeMap;
use std::io;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;

/// The host's address. Every 127.x.y.z address is loopback, so this one
/// stands for the host's address on the VPN or the LAN.
const HOST: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);

/// A PC on the host's network that the host has not approved.
const STRANGER: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 50);

/// Returns the host's flow for [`HOST`] before anything ran.
fn flow() -> HostFlow {
    HostFlow::new(HOST, "Host".into(), BTreeMap::new())
}

/// Starts hosting on `flow` after a network check that found `network`.
///
/// Returns the roster the flow starts the server with.
fn start(flow: &mut HostFlow, network: io::Result<Network>) -> Roster {
    let now = Instant::now();
    flow.apply(HostInput::Click(Click::StartServer), now);
    flow.apply(HostInput::Network(network), now);
    let start = flow.apply(
        HostInput::Hosts(Ok(State::Redirected(Ipv4Addr::LOCALHOST))),
        now,
    );
    let [HostAction::StartServer { roster, .. }] = start.as_slice() else {
        panic!("{start:?}");
    };
    roster.clone()
}

/// Starts the server with `roster` for the host at [`HOST`], with the
/// configuration the window gives it apart from the ports.
async fn serve(roster: Roster) -> ServerHandle {
    Server::start(Config {
        bind: HOST,
        advertise: HOST,
        ports: Ports::ANY,
        players: roster,
    })
    .await
    .expect("the server starts")
}

/// Carries out the actions on the player book among `actions` on `server`.
fn carry_out(server: &ServerHandle, actions: Vec<HostAction>) {
    for action in actions {
        match action {
            HostAction::Allow(ip) => server.players().set_allowed(ip, true),
            HostAction::OnlyAllowed(on) => server.players().set_only_allowed(on),
            _ => {}
        }
    }
}

/// Waits until `server` holds `count` sessions.
async fn sessions(server: &ServerHandle, count: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while server.snapshot().sessions.len() != count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{count} session(s) within 5 s"));
}

#[tokio::test]
async fn a_lan_host_admits_a_stranger_only_after_let_in() {
    let mut flow = flow();
    let roster = start(&mut flow, Ok(Network::default()));
    assert!(roster.only_allowed, "a host off a VPN approves players");
    let server = serve(roster).await;
    let ports = server.ports();
    let now = Instant::now();
    flow.apply(HostInput::Started(Ok(ports)), now);
    flow.apply(HostInput::SelfReach(Vec::new()), now);

    // The host's own game asks the redirector on loopback, as its hosts entry
    // names 127.0.0.1, and then connects to Blaze at the host's address.
    TcpStream::connect((Ipv4Addr::LOCALHOST, ports.redirector))
        .await
        .expect("the redirector answers on loopback");
    let game = TcpStream::connect((HOST, ports.blaze))
        .await
        .expect("Blaze answers at the host's address");
    sessions(&server, 1).await;
    assert!(
        server.snapshot().refused.is_empty(),
        "the host is never refused"
    );

    assert!(!server.players().admits(STRANGER));
    // The server lists a refused address in its snapshot, which the window
    // hands to the flow.
    let mut snapshot = server.snapshot();
    snapshot.refused.push(STRANGER);
    flow.apply(HostInput::Snapshot(snapshot), now);
    let action = flow.banner().action.expect("the banner offers an action");
    assert_eq!(
        (action.label, action.click.clone()),
        ("Let in", Click::Allow(STRANGER))
    );
    carry_out(&server, flow.apply(HostInput::Click(action.click), now));
    assert!(server.players().admits(STRANGER));

    drop(game);
    server.stop();
}

#[tokio::test]
async fn a_vpn_host_admits_every_player_from_the_start() {
    let mut flow = flow();
    let roster = start(
        &mut flow,
        Ok(Network {
            vpn: true,
            ..Network::default()
        }),
    );
    let server = serve(roster).await;
    assert!(server.players().admits(STRANGER));
    server.stop();
}

#[tokio::test]
async fn the_host_turns_approval_off_and_on_while_serving() {
    let mut flow = flow();
    let server = serve(start(&mut flow, Ok(Network::default()))).await;
    flow.apply(HostInput::Started(Ok(server.ports())), Instant::now());
    let now = Instant::now();

    carry_out(
        &server,
        flow.apply(HostInput::Click(Click::OnlyAllowed(false)), now),
    );
    assert!(server.players().admits(STRANGER));
    carry_out(
        &server,
        flow.apply(HostInput::Click(Click::OnlyAllowed(true)), now),
    );
    assert!(!server.players().admits(STRANGER));
    server.stop();
}
