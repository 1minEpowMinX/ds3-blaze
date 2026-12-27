//! Main Blaze server over plain TCP: login stage (`preAuth` to `postAuth`),
//! session upkeep and GameManager games.
//!
//! Requests without a handler are logged as `UNHANDLED` and answered with an
//! empty response, so a client run shows which commands still need one.

use crate::components::{
    association_lists as assoc, authentication as auth, game_manager as gm, game_reporting as gr,
    user_sessions as us, util,
};
use crate::event::{self, Event};
use crate::fire::{FireCodec, Frame, FrameType};
use crate::game::{self, Games, Outbox};
use crate::log;
use crate::models::{self, NetData, Player, QosHttp};
use crate::players::PlayerBook;
use crate::snapshot::{self, Snapshot};
use futures::{SinkExt, StreamExt};
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tdf::prelude::{TdfDeserializeOwned, TdfDeserializer, TdfSerialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use tokio_util::codec::Framed;
use tokio_util::sync::CancellationToken;

/// Server-wide settings and state shared by all sessions.
pub struct Config {
    /// Address the client is told to reach this machine at (telemetry, ticker, QoS).
    pub advertise: Ipv4Addr,
    pub qos: QosHttp,
    /// Names and admission rules, read at each connection and login.
    pub players: Arc<PlayerBook>,
    pub games: Mutex<Games>,
    pub connections: Mutex<Connections>,
}

/// Open sessions and refused addresses of a server.
#[derive(Default)]
pub struct Connections {
    /// Open sessions by session id.
    open: BTreeMap<u32, OpenSession>,
    /// Refused addresses in the order of their first refusal, each once.
    refused: Vec<Ipv4Addr>,
}

/// Address and logged-in player of an open session.
struct OpenSession {
    address: Ipv4Addr,
    /// Id and name of the logged-in player.
    player: Option<(u32, String)>,
}

/// Returns the sessions, refused addresses, rooms and player book of the
/// server `config` belongs to.
pub fn snapshot(config: &Config) -> Snapshot {
    let (sessions, refused) = {
        let connections = unpoisoned(&config.connections);
        let sessions = connections
            .open
            .iter()
            .map(|(&id, open)| snapshot::Session {
                id,
                address: open.address,
                name: match &open.player {
                    Some((_, name)) => name.clone(),
                    None => config.players.name_for(open.address),
                },
                player_id: open.player.as_ref().map(|(player_id, _)| *player_id),
            })
            .collect();
        let refused = connections
            .refused
            .iter()
            .copied()
            .filter(|&ip| !config.players.admits(ip))
            .collect();
        (sessions, refused)
    };
    Snapshot {
        sessions,
        refused,
        rooms: lock_games(config).rooms(),
        roster: config.players.roster(),
    }
}

impl Config {
    /// Returns the address other players reach a client connected from `ip` at:
    /// `advertise` for this machine, `ip` otherwise.
    fn reachable_ip(&self, ip: Ipv4Addr) -> Ipv4Addr {
        if ip.is_loopback() { self.advertise } else { ip }
    }
}

/// Accepts sessions on `listener` until it fails, closing connections from
/// addresses the configuration does not admit; each session ends when `stop`
/// is cancelled.
pub async fn serve(
    listener: TcpListener,
    config: Arc<Config>,
    stop: CancellationToken,
) -> std::io::Result<()> {
    log!(
        "blaze",
        "listening on {} (plain TCP)",
        listener.local_addr()?
    );
    if config.players.roster().only_allowed {
        log!(
            "blaze",
            "accepting only this machine, {} and the --player addresses",
            config.advertise
        );
    }
    let next_id = Arc::new(AtomicU32::new(1));
    loop {
        let (tcp, peer) = accept_client(&listener).await?;
        if !accept(&config, peer_ipv4(peer)) {
            log!("blaze", "{peer}: refused, address not listed");
            continue;
        }
        let id = next_id.fetch_add(1, Ordering::Relaxed);
        tokio::spawn(stop.clone().run_until_cancelled_owned(serve_session(
            tcp,
            peer,
            id,
            config.clone(),
            stop.clone(),
        )));
    }
}

/// Accepts the next connection on `listener`, with its small writes sent at once.
async fn accept_client(listener: &TcpListener) -> std::io::Result<(TcpStream, SocketAddr)> {
    let (tcp, peer) = listener.accept().await?;
    // Nagle's algorithm holds a small write until the client acknowledges the one
    // before. On a slow link that joins notifications sent far apart, and the game
    // handles everything that arrives together in one frame.
    if let Err(err) = tcp.set_nodelay(true) {
        log!("blaze", "{peer}: small writes may be delayed: {err}");
    }
    Ok((tcp, peer))
}

/// Announces a connection from `ip` with [`Event::Connection`], then returns
/// whether the player book admits it, as [`admit`] does.
fn accept(config: &Config, ip: Ipv4Addr) -> bool {
    // The announcement comes first, so a refused guest counts as well.
    event::send(Event::Connection(ip));
    admit(config, ip)
}

/// Returns whether the player book admits a connection from `ip`, recording
/// `ip` among the refused addresses when it does not.
fn admit(config: &Config, ip: Ipv4Addr) -> bool {
    if config.players.admits(ip) {
        return true;
    }
    let mut connections = unpoisoned(&config.connections);
    if !connections.refused.contains(&ip) {
        connections.refused.push(ip);
    }
    drop(connections);
    event::changed();
    false
}

/// State of one client connection.
struct Session {
    /// Session id, as in the log tag and the snapshot.
    id: u32,
    tag: String,
    /// IPv4 address the connection comes from (IPv4-mapped form for IPv6).
    peer_ip: Ipv4Addr,
    config: Arc<Config>,
    tx: mpsc::UnboundedSender<Frame>,
    locale: u32,
    player: Option<Player>,
    net: NetData,
    /// Settings saved with `userSettingsSave` during this connection.
    settings: Vec<(String, String)>,
    /// Notifications sent after the response to the request being handled.
    outbox: Outbox,
    /// Running matchmaking session: its id and the timer that ends it.
    matchmaking: Option<(u32, AbortHandle)>,
    /// Extra silence the next wait for a message allows, granted by `suspendUserPing`.
    ping_grace: Duration,
}

impl Drop for Session {
    /// Stops matchmaking, removes the session's player from every game it is in,
    /// logs it out and removes the session from the open ones.
    fn drop(&mut self) {
        self.stop_matchmaking();
        self.log_out();
        unpoisoned(&self.config.connections).open.remove(&self.id);
        event::changed();
    }
}

/// Serves one client connection over `io` until the client closes it, a read
/// fails, the client stays silent longer than [`IDLE_TIMEOUT`] or `stop` is
/// cancelled.
///
/// The connection's session id is `id`; `stop` also ends the task that writes
/// to `io`, which closes the connection.
async fn serve_session<S>(
    io: S,
    peer: SocketAddr,
    id: u32,
    config: Arc<Config>,
    stop: CancellationToken,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let tag = format!("blaze#{id}");
    log!(&tag, "{peer}: connected");
    let (mut sink, mut stream) = Framed::new(io, FireCodec::default()).split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Frame>();

    let writer_tag = tag.clone();
    // The writer otherwise ends only once no sender is left; the token closes
    // the connection at a stop whatever still holds one.
    let writer = tokio::spawn(stop.run_until_cancelled_owned(async move {
        while let Some(frame) = rx.recv().await {
            log!(&writer_tag, "-> {frame}");
            if let Err(err) = sink.send(frame).await {
                log!(&writer_tag, "write error: {err}");
                return;
            }
        }
    }));

    let mut session = Session {
        id,
        tag: tag.clone(),
        peer_ip: peer_ipv4(peer),
        config,
        tx,
        locale: u32::from_be_bytes(*b"enUS"),
        player: None,
        net: NetData::default(),
        settings: Vec::new(),
        outbox: Outbox::default(),
        matchmaking: None,
        ping_grace: Duration::ZERO,
    };
    session.record_player();
    let mut idle = false;
    loop {
        // A grace period covers only the wait that follows the request granting it.
        let wait = IDLE_TIMEOUT + std::mem::take(&mut session.ping_grace);
        let Ok(next) = tokio::time::timeout(wait, stream.next()).await else {
            log!(&tag, "no message for {}s, closing", wait.as_secs());
            idle = true;
            break;
        };
        match next {
            Some(Ok(frame)) => {
                log!(&tag, "<- {frame}");
                if frame.header.ty == FrameType::Request {
                    let reply = session.handle(&frame);
                    session.send(reply);
                    // EA's server sends GameManager notifications after the response
                    // that caused them; GameSetup ahead of the createGame response
                    // makes the game abandon the new game.
                    std::mem::take(&mut session.outbox).flush();
                    event::changed();
                }
            }
            Some(Err(err)) => {
                log!(&tag, "read error: {err}");
                break;
            }
            None => {
                log!(&tag, "closed by client");
                break;
            }
        }
    }
    drop(session);
    // A peer that vanished stops acknowledging data, so the writer can stay
    // blocked on a full send buffer.
    if idle {
        writer.abort();
    }
    let _ = writer.await;
}

impl Session {
    fn games(&self) -> MutexGuard<'_, Games> {
        lock_games(&self.config)
    }

    fn send(&self, frame: Frame) {
        // The writer only stops after the socket fails, which the reader reports too.
        let _ = self.tx.send(frame);
    }

    fn notify<V: TdfSerialize>(&self, component: u16, command: u16, value: V) {
        self.send(Frame::notify(component, command, value));
    }

    /// Returns the response to `frame` after sending any notifications that precede it.
    fn handle(&mut self, frame: &Frame) -> Frame {
        if let Some(denied) = self.deny_game_change(frame) {
            return denied;
        }
        let h = &frame.header;
        let host = self.config.advertise;
        match (h.component, h.command) {
            (util::COMPONENT, util::PRE_AUTH) => {
                if let Some(locale) = read(frame, |r| r.group(b"CINF", |r| r.tag::<u32>(b"LOC"))) {
                    self.locale = locale;
                }
                Frame::response(
                    h,
                    models::PreAuthResponse {
                        qos: self.config.qos,
                    },
                )
            }
            (util::COMPONENT, util::PING) => {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs());
                Frame::response(
                    h,
                    models::PingResponse {
                        server_time: now.unwrap_or(0),
                    },
                )
            }
            (util::COMPONENT, util::SUSPEND_USER_PING) => {
                let micros = read(frame, |r| r.tag::<u32>(b"TVAL")).unwrap_or(0);
                self.ping_grace = Duration::from_micros(u64::from(micros));
                log!(
                    &self.tag,
                    "suspendUserPing: the next silence may last {}s longer",
                    self.ping_grace.as_secs()
                );
                // BlazeSDK reads this error code as the grant.
                Frame::error(h, UTIL_ERR_PING_SUSPENDED)
            }
            (util::COMPONENT, util::FETCH_CLIENT_CONFIG) => {
                let id = read(frame, |r| r.tag::<String>(b"CFID")).unwrap_or_default();
                log!(
                    &self.tag,
                    "fetchClientConfig CFID=\"{id}\": answering with an empty map"
                );
                Frame::response(
                    h,
                    models::StringMapResponse {
                        tag: b"CONF",
                        entries: &[],
                    },
                )
            }
            (util::COMPONENT, util::GET_TELEMETRY_SERVER) => {
                Frame::response(h, models::TelemetryResponse { host })
            }
            (util::COMPONENT, util::GET_TICKER_SERVER) => {
                Frame::response(h, models::TickerResponse { host })
            }
            (util::COMPONENT, util::USER_SETTINGS_SAVE) => {
                let key = read(frame, |r| r.tag::<String>(b"KEY"));
                let data = read(frame, |r| r.tag::<String>(b"DATA"));
                if let (Some(key), Some(data)) = (key, data) {
                    log!(
                        &self.tag,
                        "userSettingsSave KEY=\"{key}\" ({} bytes)",
                        data.len()
                    );
                    self.settings.retain(|(k, _)| *k != key);
                    self.settings.push((key, data));
                    self.settings.sort();
                }
                Frame::response_empty(h)
            }
            (util::COMPONENT, util::USER_SETTINGS_LOAD) => {
                let key = read(frame, |r| r.tag::<String>(b"KEY")).unwrap_or_default();
                let data = self
                    .settings
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| v.as_str());
                let state = if data.is_some() {
                    "found"
                } else {
                    "not saved, answering empty"
                };
                log!(&self.tag, "userSettingsLoad KEY=\"{key}\": {state}");
                Frame::response(
                    h,
                    models::UserSettingResponse {
                        key: &key,
                        data: data.unwrap_or(""),
                    },
                )
            }
            (util::COMPONENT, util::USER_SETTINGS_LOAD_ALL) => Frame::response(
                h,
                models::StringMapResponse {
                    tag: b"SMAP",
                    entries: &self.settings,
                },
            ),
            (util::COMPONENT, util::POST_AUTH) => match &self.player {
                Some(player) => Frame::response(
                    h,
                    models::PostAuthResponse {
                        host,
                        player_id: player.id,
                    },
                ),
                None => {
                    log!(&self.tag, "postAuth before login");
                    Frame::response_empty(h)
                }
            },
            (auth::COMPONENT, auth::ORIGIN_LOGIN | auth::SILENT_LOGIN) => {
                self.log_out();
                let player = self
                    .games()
                    .unique_player(&self.config.players.name_for(self.peer_ip), self.locale);
                log!(
                    &self.tag,
                    "login accepted without verification: \"{}\" id={}",
                    player.name,
                    player.id
                );
                // The client sends postAuth only after UserAuthenticated, which a Blaze
                // server queues while handling the login, ahead of the login response.
                self.notify(
                    us::COMPONENT,
                    us::USER_ADDED,
                    models::UserAdded {
                        player: &player,
                        net: &self.net,
                    },
                );
                self.notify(
                    us::COMPONENT,
                    us::USER_UPDATED,
                    models::UserUpdated {
                        flags: models::USER_SUBSCRIBED | models::USER_ONLINE,
                        player_id: player.id,
                    },
                );
                self.notify(
                    us::COMPONENT,
                    us::USER_AUTHENTICATED,
                    models::UserAuthenticated { player: &player },
                );
                let reply = Frame::response(h, models::AuthResponse { player: &player });
                self.games()
                    .log_in(player.clone(), self.net.clone(), self.tx.clone());
                self.player = Some(player);
                self.record_player();
                reply
            }
            (auth::COMPONENT, auth::LOGIN_PERSONA) => match &self.player {
                Some(player) => Frame::response(h, models::PersonaResponse { player }),
                None => Frame::response_empty(h),
            },
            (auth::COMPONENT, auth::GET_AUTH_TOKEN) => match &self.player {
                Some(player) => Frame::response(h, models::AuthTokenResponse { player }),
                None => Frame::response_empty(h),
            },
            (auth::COMPONENT, auth::LIST_ENTITLEMENTS) => match &self.player {
                Some(player) => {
                    let groups = read(frame, models::ListEntitlementsRequest::deserialize_owned)
                        .map(|request| request.groups)
                        .unwrap_or_default();
                    let reply = models::OnlinePassEntitlements {
                        player,
                        requested: groups.iter().any(|g| g == models::ENTITLEMENT_GROUP),
                    };
                    log!(
                        &self.tag,
                        "listEntitlements groups {groups:?}: granting {:?}",
                        reply.tags()
                    );
                    Frame::response(h, reply)
                }
                None => Frame::response(h, models::EmptyEntitlements),
            },
            (assoc::COMPONENT, assoc::GET_LISTS) => match &self.player {
                Some(player) => {
                    let lists = read(frame, models::GetListsRequest::deserialize_owned)
                        .map(|request| request.lists)
                        .unwrap_or_default();
                    Frame::response(
                        h,
                        models::GetListsResponse {
                            player,
                            lists: &lists,
                        },
                    )
                }
                None => Frame::response_empty(h),
            },
            (auth::COMPONENT, auth::LIST_USER_ENTITLEMENTS_2) => {
                Frame::response(h, models::EmptyEntitlements)
            }
            (auth::COMPONENT, auth::LOGOUT) => {
                self.stop_matchmaking();
                self.log_out();
                Frame::response_empty(h)
            }
            (us::COMPONENT, us::UPDATE_NETWORK_INFO) => {
                match read(frame, models::UpdateNetworkRequest::deserialize_owned) {
                    Some(request) => {
                        log!(
                            &self.tag,
                            "network info: address {:?}, NAT type {}",
                            request.address,
                            request.qos.nat_type
                        );
                        self.net.address = request.address.map(|pair| self.reachable_pair(pair));
                        self.net.qos = request.qos;
                    }
                    None => log!(&self.tag, "updateNetworkInfo body not understood"),
                }
                self.store_net();
                self.publish_net();
                Frame::response_empty(h)
            }
            (us::COMPONENT, us::UPDATE_HARDWARE_FLAGS) => {
                if let Some(flags) = read(frame, |r| r.tag::<u8>(b"HWFG")) {
                    self.net.hardware_flags = flags;
                }
                self.store_net();
                self.publish_net();
                Frame::response_empty(h)
            }
            (util::COMPONENT, util::SET_CLIENT_METRICS) => Frame::response_empty(h),
            (gm::COMPONENT, gm::CREATE_GAME) => match self.player.as_ref().map(|p| p.id) {
                Some(player_id) => {
                    let request = game::CreateGameRequest::read(&frame.contents);
                    let summary = format!(
                        "\"{}\" version \"{}\", settings {:#x}, {} attributes",
                        request.name,
                        request.version,
                        request.settings,
                        request.attributes.len()
                    );
                    match lock_games(&self.config).create(request, player_id, &mut self.outbox) {
                        Some(game_id) => {
                            log!(&self.tag, "createGame: game {game_id} {summary}");
                            Frame::response(h, game::CreateGameResponse { game_id })
                        }
                        None => {
                            log!(&self.tag, "createGame: player {player_id} is not logged in");
                            Frame::error(h, game::ERR_PLAYER_NOT_FOUND)
                        }
                    }
                }
                None => {
                    log!(&self.tag, "createGame before login");
                    Frame::response_empty(h)
                }
            },
            (gm::COMPONENT, gm::ADVANCE_GAME_STATE) => {
                let id = read(frame, |r| r.tag::<u32>(b"GID")).unwrap_or_default();
                let state = read(frame, |r| r.tag::<u8>(b"GSTA")).unwrap_or_default();
                let known = lock_games(&self.config).advance_state(id, state, &mut self.outbox);
                log!(
                    &self.tag,
                    "advanceGameState game {id} -> {state:#x}{}",
                    unknown_suffix(known)
                );
                Frame::response_empty(h)
            }
            (gm::COMPONENT, gm::REPLAY_GAME) => {
                let id = read(frame, |r| r.tag::<u32>(b"GID")).unwrap_or_default();
                let replay = lock_games(&self.config).replay(id, &mut self.outbox);
                match replay {
                    game::Replay::Started => log!(&self.tag, "replayGame game {id}: new round"),
                    game::Replay::Held(held) => {
                        log!(
                            &self.tag,
                            "replayGame game {id}: new round waits for the guests' reports"
                        );
                        watch_hold(self.config.clone(), self.tag.clone(), held);
                    }
                    game::Replay::UnknownGame => {
                        log!(&self.tag, "replayGame game {id}{}", unknown_suffix(false));
                    }
                }
                Frame::response_empty(h)
            }
            (gr::COMPONENT, gr::SUBMIT_TRUSTED_END_GAME_REPORT) => {
                // The id comes from the report, not from the game: a guest's report
                // can arrive after the host's `replayGame` has changed the game's.
                match read(frame, |r| r.tag::<u64>(b"GRID")) {
                    Some(reporting_id) => {
                        log!(&self.tag, "end-game report of round {reporting_id}");
                        self.outbox.push(
                            &self.tx,
                            Frame::notify(
                                gr::COMPONENT,
                                gr::GAME_REPORT_SUBMITTED,
                                game::ReportSubmitted { reporting_id },
                            ),
                        );
                        let started = self.player.as_ref().and_then(|player| {
                            lock_games(&self.config).report_round(
                                player.id,
                                reporting_id,
                                &mut self.outbox,
                            )
                        });
                        if let Some(id) = started {
                            log!(&self.tag, "game {id}: all guests reported, new round");
                        }
                    }
                    None => log!(&self.tag, "submitTrustedEndGameReport body not understood"),
                }
                Frame::response_empty(h)
            }
            (gm::COMPONENT, gm::SET_GAME_SETTINGS) => {
                let id = read(frame, |r| r.tag::<u32>(b"GID")).unwrap_or_default();
                let settings = read(frame, |r| r.tag::<u16>(b"GSET")).unwrap_or_default();
                let known = lock_games(&self.config).set_settings(id, settings, &mut self.outbox);
                log!(
                    &self.tag,
                    "setGameSettings game {id} -> {settings:#x}{}",
                    unknown_suffix(known)
                );
                Frame::response_empty(h)
            }
            (gm::COMPONENT, gm::SET_GAME_ATTRIBUTES) => {
                let id = read(frame, |r| r.tag::<u32>(b"GID")).unwrap_or_default();
                let changes = game::read_attributes(&frame.contents);
                let count = changes.len();
                let known = lock_games(&self.config).set_attributes(id, changes, &mut self.outbox);
                log!(
                    &self.tag,
                    "setGameAttributes game {id}: {count} changed{}",
                    unknown_suffix(known)
                );
                Frame::response_empty(h)
            }
            (gm::COMPONENT, gm::SET_PLAYER_ATTRIBUTES) => {
                let id = read(frame, |r| r.tag::<u32>(b"GID")).unwrap_or_default();
                let player_id = read(frame, |r| r.tag::<u32>(b"PID")).unwrap_or_default();
                let changes = game::read_attributes(&frame.contents);
                let count = changes.len();
                let known = lock_games(&self.config).set_player_attributes(
                    id,
                    player_id,
                    changes,
                    &mut self.outbox,
                );
                log!(
                    &self.tag,
                    "setPlayerAttributes game {id} player {player_id}: {count} changed{}",
                    unknown_suffix(known)
                );
                Frame::response_empty(h)
            }
            (gm::COMPONENT, gm::REMOVE_PLAYER) => {
                let id = read(frame, |r| r.tag::<u32>(b"GID")).unwrap_or_default();
                let player_id = read(frame, |r| r.tag::<u32>(b"PID")).unwrap_or_default();
                let reason = read(frame, |r| r.tag::<u8>(b"REAS")).unwrap_or_default();
                let removed =
                    lock_games(&self.config).remove_player(id, player_id, reason, &mut self.outbox);
                log!(
                    &self.tag,
                    "removePlayer {player_id} from game {id}, reason {reason}: {}",
                    if removed { "removed" } else { "not a member" }
                );
                Frame::response_empty(h)
            }
            (gm::COMPONENT, gm::DESTROY_GAME) => {
                let id = read(frame, |r| r.tag::<u32>(b"GID")).unwrap_or_default();
                let reason = read(frame, |r| r.tag::<u8>(b"REAS")).unwrap_or_default();
                let known = lock_games(&self.config).destroy(id, reason, &mut self.outbox);
                log!(
                    &self.tag,
                    "destroyGame {id}, reason {reason}{}",
                    unknown_suffix(known)
                );
                Frame::response_empty(h)
            }
            (gm::COMPONENT, gm::START_MATCHMAKING) => match self.player.as_ref().map(|p| p.id) {
                Some(player_id) => {
                    let duration =
                        read(frame, |r| r.tag::<u32>(b"DUR")).unwrap_or(DEFAULT_MATCHMAKING_MS);
                    let version = read(frame, |r| r.tag::<String>(b"GVER"));
                    self.stop_matchmaking();
                    self.start_matchmaking(player_id, duration, version, h)
                }
                None => {
                    log!(&self.tag, "startMatchmaking before login");
                    Frame::response_empty(h)
                }
            },
            (gm::COMPONENT, gm::JOIN_GAME) => match self.player.as_ref().map(|p| p.id) {
                Some(player_id) => {
                    let requested = read(frame, |r| r.tag::<u32>(b"GID")).unwrap_or_default();
                    let slot_type = read(frame, |r| r.tag::<u8>(b"SLOT"))
                        .unwrap_or(game::SLOT_PUBLIC_PARTICIPANT);
                    let target_user = read(frame, |r| r.group(b"USER", |r| r.tag::<u32>(b"ID")));
                    let mut games = lock_games(&self.config);
                    // A join by player names the host's user instead of a game.
                    let game_id = match target_user {
                        Some(user) if !games.contains(requested) => {
                            games.games_of(user).first().copied().unwrap_or(requested)
                        }
                        _ => requested,
                    };
                    let joined = games.join(
                        game_id,
                        player_id,
                        slot_type,
                        snapshot::SetupReason::Join,
                        &mut self.outbox,
                    );
                    drop(games);
                    match joined {
                        Ok(ticket) => {
                            log!(
                                &self.tag,
                                "joinGame: joined game {game_id} (requested {requested}, user {target_user:?})"
                            );
                            watch_join(self.config.clone(), self.tag.clone(), ticket);
                            Frame::response(h, game::JoinGameResponse { game_id })
                        }
                        Err(code) => {
                            log!(
                                &self.tag,
                                "joinGame: game {game_id} (requested {requested}, user {target_user:?}) refused with error {code}"
                            );
                            Frame::error(h, code)
                        }
                    }
                }
                None => {
                    log!(&self.tag, "joinGame before login");
                    Frame::response_empty(h)
                }
            },
            (gm::COMPONENT, gm::CANCEL_MATCHMAKING) => {
                let id = read(frame, |r| r.tag::<u32>(b"MSID")).unwrap_or_default();
                match self.matchmaking.as_ref().map(|(session, _)| *session) {
                    Some(running) => log!(
                        &self.tag,
                        "cancelMatchmaking {id}: stopping session {running}"
                    ),
                    None => log!(&self.tag, "cancelMatchmaking {id}: no session running"),
                }
                self.stop_matchmaking();
                Frame::response_empty(h)
            }
            (gm::COMPONENT, gm::UPDATE_MESH_CONNECTION) => {
                let id = read(frame, |r| r.tag::<u32>(b"GID")).unwrap_or_default();
                let links = game::read_mesh_links(&frame.contents);
                let summary: Vec<String> = links
                    .iter()
                    .map(|link| format!("{}:{}", link.player_id, link.status))
                    .collect();
                log!(
                    &self.tag,
                    "updateMeshConnection game {id}: links {summary:?}"
                );
                if let Some(reporter) = self.player.as_ref().map(|p| p.id) {
                    let events = lock_games(&self.config).update_mesh(
                        id,
                        reporter,
                        &links,
                        &mut self.outbox,
                    );
                    for event in events {
                        log!(&self.tag, "{event}");
                    }
                }
                Frame::response_empty(h)
            }
            (gm::COMPONENT, gm::FINALIZE_GAME_CREATION) => Frame::response_empty(h),
            (us::COMPONENT, us::LOOKUP_USERS) => self.lookup_users(frame),
            _ => {
                log!(
                    &self.tag,
                    "UNHANDLED {:#06x}/{:#06x}: answering with an empty response",
                    h.component,
                    h.command
                );
                Frame::response_empty(h)
            }
        }
    }

    /// Returns error `GAMEMANAGER_ERR_PERMISSION_DENIED` for a GameManager request
    /// that changes an existing game on behalf of a player without the right to,
    /// or `None` for any other request.
    ///
    /// The game's state, settings and attributes and the game itself belong to
    /// its host; a member's attributes and membership belong to that member and
    /// to the host. A request naming an unknown game passes, and its handler
    /// answers it as before.
    fn deny_game_change(&self, frame: &Frame) -> Option<Frame> {
        let h = &frame.header;
        if h.component != gm::COMPONENT {
            return None;
        }
        let target = match h.command {
            gm::ADVANCE_GAME_STATE
            | gm::REPLAY_GAME
            | gm::SET_GAME_SETTINGS
            | gm::SET_GAME_ATTRIBUTES
            | gm::DESTROY_GAME => None,
            gm::SET_PLAYER_ATTRIBUTES | gm::REMOVE_PLAYER => read(frame, |r| r.tag::<u32>(b"PID")),
            _ => return None,
        };
        let id = read(frame, |r| r.tag::<u32>(b"GID")).unwrap_or_default();
        let host = self.games().host_of(id)?;
        let requester = self.player.as_ref().map(|p| p.id);
        if requester == Some(host) || (requester.is_some() && requester == target) {
            return None;
        }
        log!(
            &self.tag,
            "{} on game {id} refused: player {requester:?} is not its host{}",
            crate::components::command_name(h.component, h.command, false).unwrap_or("request"),
            target.map_or(String::new(), |t| format!(" nor player {t}"))
        );
        Some(Frame::error(h, game::ERR_PERMISSION_DENIED))
    }

    /// Returns the `lookupUsers` response to `frame`: the logged-in users it names,
    /// or error `USER_ERR_USER_NOT_FOUND` when it names none.
    fn lookup_users(&self, frame: &Frame) -> Frame {
        let h = &frame.header;
        let Some(request) = read(frame, models::LookupUsersRequest::deserialize_owned) else {
            log!(&self.tag, "lookupUsers body not understood");
            return Frame::error(h, USER_ERR_USER_NOT_FOUND);
        };
        let requester = self.player.as_ref().map_or(0, |p| p.id);
        let mut games = self.games();
        let mut found = Vec::new();
        for identity in &request.users {
            let what = format!(
                "type {} (AID {}, ID {}, NAME \"{}\")",
                request.lookup_type, identity.account_id, identity.blaze_id, identity.name
            );
            match games.find_user(requester, request.lookup_type, identity) {
                Some(user) => {
                    let name = games.player_name(user.player_id).unwrap_or_default();
                    let how = if user.bound {
                        ", account id bound to the only other player"
                    } else {
                        ""
                    };
                    log!(
                        &self.tag,
                        "lookupUsers {what}: player {} \"{name}\"{how}",
                        user.player_id
                    );
                    if !found.contains(&user.player_id) {
                        found.push(user.player_id);
                    }
                }
                None => log!(&self.tag, "lookupUsers {what}: not found"),
            }
        }
        if found.is_empty() {
            return Frame::error(h, USER_ERR_USER_NOT_FOUND);
        }
        let users = found.iter().filter_map(|&id| games.user_data(id)).collect();
        Frame::response(h, models::UserDataResponse { users })
    }

    /// Returns `UserSessionExtendedDataUpdate` with the current network state and
    /// game memberships, or `None` before login.
    fn net_update(&self) -> Option<Frame> {
        let player = self.player.as_ref()?;
        self.games().session_update(player.id)
    }

    /// Sends `UserSessionExtendedDataUpdate` now.
    fn publish_net(&self) {
        if let Some(frame) = self.net_update() {
            self.send(frame);
        }
    }

    /// Copies the session's network state into the server's user and game records.
    fn store_net(&self) {
        if let Some(player) = &self.player {
            self.games().update_net(player.id, &self.net);
        }
    }

    /// Returns `pair` with both addresses set to the one other players reach this
    /// client at, keeping the internal port.
    ///
    /// Players meet over a VPN, where the client's LAN address and the external
    /// address QoS saw (this machine's loopback for a local client) are both
    /// unreachable. A reachable address on loopback leaves `pair` unchanged.
    fn reachable_pair(&self, pair: models::AddressPair) -> models::AddressPair {
        let ip = self.config.reachable_ip(self.peer_ip);
        if ip.is_loopback() || ip.is_unspecified() {
            return pair;
        }
        let address = models::IpPort {
            ip,
            port: pair.internal.port,
        };
        log!(
            &self.tag,
            "network address rewritten to {}:{} for players over the VPN",
            address.ip,
            address.port
        );
        models::AddressPair {
            external: address,
            internal: address,
        }
    }

    /// Stores the session's address and logged-in player among the open sessions.
    fn record_player(&self) {
        let open = OpenSession {
            address: self.peer_ip,
            player: self.player.as_ref().map(|p| (p.id, p.name.clone())),
        };
        unpoisoned(&self.config.connections)
            .open
            .insert(self.id, open);
    }

    /// Removes the session's player from every game and from the logged-in users.
    fn log_out(&mut self) {
        let Some(player) = self.player.take() else {
            return;
        };
        self.record_player();
        let mut out = Outbox::default();
        let mut games = self.games();
        games.leave_all(player.id, &mut out);
        games.log_out(player.id, &self.tx);
        drop(games);
        out.flush();
    }

    /// Starts matchmaking session for player `player_id` lasting `duration`
    /// milliseconds and returns the `startMatchmaking` response to `request`.
    ///
    /// Only games created with game protocol version `version` (`GVER`) qualify,
    /// or any game when the request carried none. A qualifying game open to
    /// matchmaking is joined right after the response; otherwise a task looks for
    /// one every [`MATCHMAKING_RETRY`] and sends `MatchmakingFailed` once
    /// `duration` has passed.
    fn start_matchmaking(
        &mut self,
        player_id: u32,
        duration: u32,
        version: Option<String>,
        request: &crate::fire::FrameHeader,
    ) -> Frame {
        let mut games = lock_games(&self.config);
        let session_id = games.next_matchmaking_id();
        let reason = snapshot::SetupReason::Matchmaking { session_id };
        let found = games.find_match(player_id, version.as_deref());
        if let Some(ticket) = found.and_then(|game_id| {
            games
                .join(
                    game_id,
                    player_id,
                    game::SLOT_PUBLIC_PARTICIPANT,
                    reason,
                    &mut self.outbox,
                )
                .ok()
        }) {
            log!(
                &self.tag,
                "startMatchmaking: session {session_id} joined game {}",
                ticket.game_id
            );
            watch_join(self.config.clone(), self.tag.clone(), ticket);
            return Frame::response(request, game::StartMatchmakingResponse { session_id });
        }
        drop(games);
        log!(
            &self.tag,
            "startMatchmaking: session {session_id}, no open game yet, searching for {duration} ms"
        );
        let config = self.config.clone();
        let tx = self.tx.clone();
        let tag = self.tag.clone();
        let timer = tokio::spawn(async move {
            let deadline = tokio::time::Instant::now() + Duration::from_millis(u64::from(duration));
            while tokio::time::Instant::now() < deadline {
                tokio::time::sleep(
                    MATCHMAKING_RETRY
                        .min(deadline.saturating_duration_since(tokio::time::Instant::now())),
                )
                .await;
                let mut out = Outbox::default();
                let mut games = lock_games(&config);
                let found = games.find_match(player_id, version.as_deref());
                let joined = found.and_then(|game_id| {
                    games
                        .join(
                            game_id,
                            player_id,
                            game::SLOT_PUBLIC_PARTICIPANT,
                            reason,
                            &mut out,
                        )
                        .ok()
                });
                drop(games);
                out.flush();
                if let Some(ticket) = joined {
                    log!(
                        &tag,
                        "matchmaking session {session_id} joined game {}",
                        ticket.game_id
                    );
                    event::changed();
                    watch_join(config, tag, ticket);
                    return;
                }
            }
            log!(&tag, "matchmaking session {session_id} timed out");
            let failed = game::MatchmakingFailed {
                session_id,
                player_id,
                result: game::MATCHMAKING_TIMED_OUT,
            };
            let _ = tx.send(Frame::notify(gm::COMPONENT, gm::MATCHMAKING_FAILED, failed));
        });
        self.matchmaking = Some((session_id, timer.abort_handle()));
        Frame::response(request, game::StartMatchmakingResponse { session_id })
    }

    /// Stops the running matchmaking session, if any, without notifying the client.
    fn stop_matchmaking(&mut self) {
        if let Some((_, timer)) = self.matchmaking.take() {
            timer.abort();
        }
    }
}

/// Returns the IPv4 address of `peer`: its IPv4-mapped form for IPv6, or the
/// unspecified address for any other IPv6 address.
fn peer_ipv4(peer: SocketAddr) -> Ipv4Addr {
    match peer.ip() {
        std::net::IpAddr::V4(ip) => ip,
        std::net::IpAddr::V6(ip) => ip.to_ipv4_mapped().unwrap_or(Ipv4Addr::UNSPECIFIED),
    }
}

/// Returns the server's games, locked.
fn lock_games(config: &Config) -> MutexGuard<'_, Games> {
    unpoisoned(&config.games)
}

/// Returns `mutex` locked, also after a panic of a previous holder.
fn unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic while holding the lock leaves plain data behind; keep serving it.
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Removes the member `ticket` names with reason `PLAYER_JOIN_TIMEOUT` once
/// [`JOIN_TIMEOUT`] has passed, unless its join has completed by then.
fn watch_join(config: Arc<Config>, tag: String, ticket: game::JoinTicket) {
    tokio::spawn(async move {
        tokio::time::sleep(JOIN_TIMEOUT).await;
        let mut out = Outbox::default();
        let expired = lock_games(&config).expire_join(&ticket, &mut out);
        out.flush();
        if expired {
            event::changed();
            log!(
                &tag,
                "player {} removed from game {}: no mesh connection within {} s",
                ticket.player_id,
                ticket.game_id,
                JOIN_TIMEOUT.as_secs()
            );
        }
    });
}

/// Starts the round `held` waits for once [`REPORT_TIMEOUT`] has passed, unless
/// it has started by then.
fn watch_hold(config: Arc<Config>, tag: String, held: game::HeldRound) {
    tokio::spawn(async move {
        tokio::time::sleep(REPORT_TIMEOUT).await;
        let mut out = Outbox::default();
        let expired = lock_games(&config).expire_hold(&held, &mut out);
        out.flush();
        if expired {
            event::changed();
            log!(
                &tag,
                "game {}: new round without every guest's report after {} s",
                held.game_id,
                REPORT_TIMEOUT.as_secs()
            );
        }
    });
}

/// Time a new member has to report a connected mesh link before it is removed.
///
/// In two-PC runs the link comes up within a second of the join; a member still
/// connecting after this long holds a slot that a working player cannot take.
const JOIN_TIMEOUT: Duration = Duration::from_secs(30);

/// Time a new round waits for the guests' reports on the finished one before it
/// starts without them.
// A guest whose game stands still, or whose link is down, for longer than this
// loses the start of the round. With the wait no shorter than the idle timeout
// such a guest is removed first, which starts the round. Waiting does not harm the
// host's game: it plays on, and a full death restarts the level once the round
// starts.
const REPORT_TIMEOUT: Duration = IDLE_TIMEOUT;

/// Silence after which a session is closed and its player removed from games:
/// four ping periods.
// A dropped VPN link leaves the TCP connection open without either side
// noticing; only this timeout ends such a session. Four missed pings is the
// multiple Pocket Relay uses.
const IDLE_TIMEOUT: Duration = Duration::from_secs(4 * models::PING_PERIOD.as_secs());

/// Util error code `UTIL_PING_SUSPENDED`.
const UTIL_ERR_PING_SUSPENDED: u16 = 0x12e;

/// UserSessions error code `USER_ERR_USER_NOT_FOUND`.
const USER_ERR_USER_NOT_FOUND: u16 = 1;

/// Matchmaking duration used when `startMatchmaking` carries no `DUR`, in
/// milliseconds; Dead Space 3 sends this value.
const DEFAULT_MATCHMAKING_MS: u32 = 27_500;
/// Interval between searches for an open game while matchmaking runs.
const MATCHMAKING_RETRY: Duration = Duration::from_secs(1);

/// Returns the log suffix for an operation on a game id the server does not know.
fn unknown_suffix(known: bool) -> &'static str {
    if known { "" } else { " (unknown game)" }
}

/// Returns the value `read_fn` extracts from the body of `frame`, or `None` when
/// the body does not contain it.
fn read<T>(
    frame: &Frame,
    read_fn: impl FnOnce(&mut TdfDeserializer<'_>) -> tdf::prelude::DecodeResult<T>,
) -> Option<T> {
    read_fn(&mut TdfDeserializer::new(&frame.contents)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        let advertise = Ipv4Addr::new(26, 0, 0, 1);
        Config {
            advertise,
            qos: QosHttp {
                host: Ipv4Addr::LOCALHOST,
                port: 0,
            },
            players: Arc::new(PlayerBook::new(
                advertise,
                crate::players::Roster {
                    own_name: "host".into(),
                    ..Default::default()
                },
            )),
            games: Default::default(),
            connections: Default::default(),
        }
    }

    /// `suspendUserPing` body.
    struct SuspendUserPing(u32);

    impl TdfSerialize for SuspendUserPing {
        fn serialize<S: tdf::prelude::TdfSerializer>(&self, w: &mut S) {
            w.tag_u32(b"TVAL", self.0);
        }
    }

    /// Client end of a session served over an in-memory pipe.
    struct Client {
        framed: Framed<tokio::io::DuplexStream, FireCodec>,
        seq: u16,
    }

    impl Client {
        fn connect() -> Client {
            Client::connect_to(&Arc::new(config()), 1)
        }

        /// Opens session `id` from this machine on the server `config` belongs to.
        fn connect_to(config: &Arc<Config>, id: u32) -> Client {
            let (client, server) = tokio::io::duplex(64 * 1024);
            let peer = SocketAddr::from((Ipv4Addr::LOCALHOST, 1));
            tokio::spawn(serve_session(
                server,
                peer,
                id,
                config.clone(),
                CancellationToken::new(),
            ));
            Client {
                framed: Framed::new(client, FireCodec::default()),
                seq: 0,
            }
        }

        /// Sends a Util request and returns the server's reply.
        async fn request<V: TdfSerialize>(&mut self, command: u16, value: V) -> Frame {
            self.call(util::COMPONENT, command, value).await
        }

        /// Sends a request and returns the server's reply, skipping the
        /// notifications sent ahead of it.
        async fn call<V: TdfSerialize>(&mut self, component: u16, command: u16, value: V) -> Frame {
            self.seq += 1;
            let frame = Frame::request(self.seq, component, command, value);
            self.framed.send(frame).await.expect("send");
            loop {
                let frame = self.framed.next().await.expect("reply").expect("frame");
                if frame.header.ty != FrameType::Notify {
                    return frame;
                }
            }
        }

        /// Returns the next frame from the server.
        async fn next_frame(&mut self) -> Frame {
            tokio::time::timeout(Duration::from_secs(5), self.framed.next())
                .await
                .expect("a frame follows")
                .expect("frame")
                .expect("frame")
        }

        /// Checks that the server sends nothing ahead of its reply to a new ping.
        async fn expect_nothing_queued(&mut self) {
            self.seq += 1;
            let ping = Frame::request(self.seq, util::COMPONENT, util::PING, Empty);
            self.framed.send(ping).await.expect("send");
            let frame = self.next_frame().await;
            assert_eq!(
                (frame.header.component, frame.header.command),
                (util::COMPONENT, util::PING)
            );
        }

        /// Waits for the server to close the connection.
        async fn closed(&mut self) {
            assert!(
                self.framed.next().await.is_none(),
                "expected the server to close"
            );
        }
    }

    /// Empty request body.
    struct Empty;

    impl TdfSerialize for Empty {
        fn serialize<S: tdf::prelude::TdfSerializer>(&self, _: &mut S) {}
    }

    /// Returns the id, name and login state of every session in the snapshot.
    fn sessions(config: &Config) -> Vec<(u32, String, bool)> {
        snapshot(config)
            .sessions
            .into_iter()
            .map(|s| (s.id, s.name, s.player_id.is_some()))
            .collect()
    }

    #[tokio::test]
    async fn snapshot_names_sessions_by_book_until_login() {
        let config = Arc::new(config());
        let mut first = Client::connect_to(&config, 1);
        first.call(auth::COMPONENT, auth::SILENT_LOGIN, Empty).await;
        config
            .players
            .set_name(Ipv4Addr::LOCALHOST, Some("renamed".into()));
        let mut second = Client::connect_to(&config, 2);
        second.request(util::PING, Empty).await;
        assert_eq!(
            sessions(&config),
            [(1, "host".into(), true), (2, "renamed".into(), false)]
        );

        second
            .call(auth::COMPONENT, auth::SILENT_LOGIN, Empty)
            .await;
        assert_eq!(
            sessions(&config),
            [(1, "host".into(), true), (2, "renamed".into(), true)]
        );
    }

    #[tokio::test]
    async fn closed_session_leaves_the_snapshot() {
        let config = Arc::new(config());
        let mut client = Client::connect_to(&config, 1);
        client.request(util::PING, Empty).await;
        drop(client);
        tokio::time::timeout(Duration::from_secs(5), async {
            while !sessions(&config).is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the session ends");
    }

    #[test]
    fn refused_address_is_listed_once_until_allowed() {
        let config = config();
        config.players.set_only_allowed(true);
        let stranger = Ipv4Addr::new(26, 0, 0, 3);
        assert!(!admit(&config, stranger));
        assert!(!admit(&config, stranger));
        assert!(admit(&config, Ipv4Addr::LOCALHOST));
        assert_eq!(snapshot(&config).refused, [stranger]);

        config.players.set_allowed(stranger, true);
        assert!(snapshot(&config).refused.is_empty());
        assert!(admit(&config, stranger));
    }

    #[test]
    fn every_connection_is_announced_admitted_or_not() {
        let config = config();
        config.players.set_only_allowed(true);
        let refused = Ipv4Addr::new(26, 0, 0, 13);
        let admitted = Ipv4Addr::new(26, 0, 0, 14);
        config.players.set_allowed(admitted, true);
        let mut events = event::subscribe();
        assert!(!accept(&config, refused));
        assert!(accept(&config, admitted));
        // Other tests in this process send events too; only this one uses
        // these addresses.
        let mut announced = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let Event::Connection(ip) = event
                && (ip == refused || ip == admitted)
            {
                announced.push(ip);
            }
        }
        assert_eq!(announced, [refused, admitted]);
    }

    #[tokio::test(start_paused = true)]
    async fn silent_client_is_closed_after_idle_timeout() {
        let start = tokio::time::Instant::now();
        let mut client = Client::connect();
        client.closed().await;
        assert_eq!(start.elapsed(), IDLE_TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn pinging_client_stays_connected() {
        let mut client = Client::connect();
        for _ in 0..8 {
            tokio::time::sleep(models::PING_PERIOD).await;
            let reply = client.request(util::PING, Empty).await;
            assert_eq!(reply.header.ty, FrameType::Response);
        }
        let silent = tokio::time::Instant::now();
        client.closed().await;
        assert_eq!(silent.elapsed(), IDLE_TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn suspended_ping_extends_only_the_next_wait() {
        let mut client = Client::connect();
        let grace = Duration::from_secs(90);
        let reply = client
            .request(
                util::SUSPEND_USER_PING,
                SuspendUserPing(grace.as_micros() as u32),
            )
            .await;
        assert_eq!(reply.header.error, UTIL_ERR_PING_SUSPENDED);

        tokio::time::sleep(IDLE_TIMEOUT + grace - Duration::from_secs(1)).await;
        client.request(util::PING, Empty).await;
        let silent = tokio::time::Instant::now();
        client.closed().await;
        assert_eq!(silent.elapsed(), IDLE_TIMEOUT);
    }

    /// Request body naming a game.
    struct GameId(u32);

    impl TdfSerialize for GameId {
        fn serialize<S: tdf::prelude::TdfSerializer>(&self, w: &mut S) {
            w.tag_u32(b"GID", self.0);
        }
    }

    /// `advanceGameState` body: a game and its new state.
    struct AdvanceState(u32, u8);

    impl TdfSerialize for AdvanceState {
        fn serialize<S: tdf::prelude::TdfSerializer>(&self, w: &mut S) {
            w.tag_u32(b"GID", self.0);
            w.tag_u8(b"GSTA", self.1);
        }
    }

    /// Game state `POST_GAME`.
    const POST_GAME: u8 = 0x4;

    /// Logs `host` in, creates its game, moves it to `POST_GAME` and returns the
    /// game id.
    async fn finished_game(host: &mut Client) -> u32 {
        host.call(auth::COMPONENT, auth::SILENT_LOGIN, Empty).await;
        let reply = host.call(gm::COMPONENT, gm::CREATE_GAME, Empty).await;
        let id = read(&reply, |r| r.tag::<u32>(b"GID")).expect("game id");
        host.call(
            gm::COMPONENT,
            gm::ADVANCE_GAME_STATE,
            AdvanceState(id, POST_GAME),
        )
        .await;
        id
    }

    #[tokio::test]
    async fn replay_starts_a_new_round_after_its_response() {
        let mut host = Client::connect();
        let id = finished_game(&mut host).await;

        let reply = host.call(gm::COMPONENT, gm::REPLAY_GAME, GameId(id)).await;
        assert_eq!(reply.header.ty, FrameType::Response);

        let state = host.next_frame().await;
        assert_eq!(
            (state.header.component, state.header.command),
            (gm::COMPONENT, gm::GAME_STATE_CHANGE)
        );
        assert_eq!(read(&state, |r| r.tag::<u8>(b"GSTA")), Some(0x82));
        let reporting_id = host.next_frame().await;
        assert_eq!(
            (reporting_id.header.component, reporting_id.header.command),
            (gm::COMPONENT, gm::GAME_REPORTING_ID_CHANGE)
        );
        host.expect_nothing_queued().await;
    }

    /// `submitTrustedEndGameReport` body Dead Space 3 sends, with the player id 1
    /// and a reporting id below 64, which TDF encodes in one byte.
    struct EndGameReport(u8);

    impl TdfSerialize for EndGameReport {
        fn serialize<S: tdf::prelude::TdfSerializer>(&self, w: &mut S) {
            assert!(self.0 < 64);
            w.write_slice(&[
                0x9a, 0xec, 0xe8, 0x00, 0x00, 0xc3, 0x2d, 0xb4, 0x07, 0x00, 0xcb, 0x0c, 0xb4, 0x03,
                0x9e, 0x1b, 0x65, 0x07, 0x01, 0x9c, 0xc2, 0xa9, 0x92, 0x01, 0x9e, 0x1b, 0x65, 0x03,
                0xc2, 0xce, 0x72, 0x05, 0x00, 0x03, 0x01, 0x01, 0x86, 0x3a, 0xec, 0x00, 0x00, 0x8e,
                0xdc, 0x2c, 0x00, 0x02, 0x92, 0x9c, 0xed, 0x00, 0x09, 0x96, 0xcc, 0xf6, 0x00, 0x00,
                0x97, 0x2a, 0xec, 0x00, 0x00, 0x97, 0x8a, 0xec, 0x00, 0x00, 0x9a, 0x1e, 0x25, 0x00,
                0x00, 0xa2, 0xda, 0x24, 0x00, 0x00, 0xa2, 0xfc, 0xa4, 0x00, 0x00, 0xb6, 0xca, 0xec,
                0x00, 0x00, 0xca, 0x5d, 0xa9, 0x00, 0x00, 0xcf, 0x4a, 0xec, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x9f, 0x2a, 0x64, 0x00, self.0, 0x9f, 0x4e, 0x70, 0x01, 0x0a, 0x44, 0x65,
                0x61, 0x64, 0x53, 0x70, 0x61, 0x63, 0x65, 0x00, 0x00,
            ]);
        }
    }

    #[tokio::test]
    async fn end_game_report_is_confirmed_after_its_response_to_its_sender_only() {
        const REPORTED_ROUND: u8 = 5;
        let config = Arc::new(config());
        let mut reporter = Client::connect_to(&config, 1);
        let mut other = Client::connect_to(&config, 2);
        for client in [&mut reporter, &mut other] {
            client
                .call(auth::COMPONENT, auth::SILENT_LOGIN, Empty)
                .await;
            // The login's own notifications arrive ahead of this reply.
            client.request(util::PING, Empty).await;
        }

        let reply = reporter
            .call(
                gr::COMPONENT,
                gr::SUBMIT_TRUSTED_END_GAME_REPORT,
                EndGameReport(REPORTED_ROUND),
            )
            .await;
        assert_eq!(reply.header.ty, FrameType::Response);
        assert!(reply.contents.is_empty());

        let confirmed = reporter.next_frame().await;
        assert_eq!(
            (confirmed.header.component, confirmed.header.command),
            (gr::COMPONENT, gr::GAME_REPORT_SUBMITTED)
        );
        assert_eq!(
            read(&confirmed, |r| r.tag::<u64>(b"GRID")),
            Some(u64::from(REPORTED_ROUND))
        );
        // EA's `GameReportSubmitted` body is 39 bytes, 16 of them its two 8-byte ids.
        assert_eq!(confirmed.contents.len(), 39 - 16 + 2);
        reporter.expect_nothing_queued().await;
        other.expect_nothing_queued().await;
    }

    /// Reporting id of the first game a server creates.
    const FIRST_ROUND: u8 = 1;

    /// Logs a host and a guest in to a new server, joins them in a game in
    /// `POST_GAME` and returns both with the game id.
    async fn finished_round_with_guest() -> (Client, Client, u32) {
        let config = Arc::new(config());
        let mut host = Client::connect_to(&config, 1);
        let mut guest = Client::connect_to(&config, 2);
        for client in [&mut host, &mut guest] {
            client
                .call(auth::COMPONENT, auth::SILENT_LOGIN, Empty)
                .await;
            // The login's own notifications arrive ahead of this reply.
            client.request(util::PING, Empty).await;
        }
        let player_id = |id| {
            let sessions = snapshot(&config).sessions;
            let session = sessions.iter().find(|s| s.id == id).expect("session");
            session.player_id.expect("logged in")
        };
        let (host_id, guest_id) = (player_id(1), player_id(2));

        let mut request = game::CreateGameRequest::read(&[]);
        request.capacity = vec![2, 0];
        let mut unsent = Outbox::default();
        let mut games = lock_games(&config);
        let id = games
            .create(request, host_id, &mut unsent)
            .expect("the host is logged in");
        let joined = games.join(
            id,
            guest_id,
            game::SLOT_PUBLIC_PARTICIPANT,
            snapshot::SetupReason::Join,
            &mut unsent,
        );
        assert!(joined.is_ok());
        let connected = game::MeshLink {
            player_id: guest_id,
            status: 2,
        };
        games.update_mesh(id, host_id, &[connected], &mut unsent);
        games.advance_state(id, POST_GAME, &mut unsent);
        drop(games);
        (host, guest, id)
    }

    /// Checks that the next two frames `client` receives start a round.
    async fn expect_round_start(client: &mut Client) {
        let state = client.next_frame().await;
        assert_eq!(state.header.command, gm::GAME_STATE_CHANGE);
        assert_eq!(read(&state, |r| r.tag::<u8>(b"GSTA")), Some(0x82));
        let reporting_id = client.next_frame().await;
        assert_eq!(reporting_id.header.command, gm::GAME_REPORTING_ID_CHANGE);
    }

    #[tokio::test]
    async fn accepted_connections_send_small_writes_at_once() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let _client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (tcp, _) = accept_client(&listener).await.unwrap();
        assert!(tcp.nodelay().unwrap());
    }

    #[tokio::test]
    async fn replayed_round_starts_after_the_guest_report_is_confirmed() {
        let (mut host, mut guest, id) = finished_round_with_guest().await;
        host.call(gm::COMPONENT, gm::REPLAY_GAME, GameId(id)).await;
        host.expect_nothing_queued().await;
        guest.expect_nothing_queued().await;

        guest
            .call(
                gr::COMPONENT,
                gr::SUBMIT_TRUSTED_END_GAME_REPORT,
                EndGameReport(FIRST_ROUND),
            )
            .await;
        let confirmed = guest.next_frame().await;
        assert_eq!(
            (confirmed.header.component, confirmed.header.command),
            (gr::COMPONENT, gr::GAME_REPORT_SUBMITTED)
        );
        expect_round_start(&mut guest).await;
        expect_round_start(&mut host).await;
    }

    /// Lets `time` pass while each of `clients` keeps pinging, and checks that
    /// none of them is sent anything else.
    async fn wait_pinging(clients: &mut [&mut Client], time: Duration) {
        let until = tokio::time::Instant::now() + time;
        while tokio::time::Instant::now() < until {
            let rest = until - tokio::time::Instant::now();
            tokio::time::sleep(rest.min(models::PING_PERIOD)).await;
            for client in clients.iter_mut() {
                client.expect_nothing_queued().await;
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn replayed_round_starts_without_the_guest_report_after_the_timeout() {
        let (mut host, mut guest, id) = finished_round_with_guest().await;
        host.call(gm::COMPONENT, gm::REPLAY_GAME, GameId(id)).await;
        let second = Duration::from_secs(1);
        wait_pinging(&mut [&mut host, &mut guest], REPORT_TIMEOUT - second).await;
        tokio::time::sleep(second).await;
        expect_round_start(&mut host).await;
        expect_round_start(&mut guest).await;
    }

    #[tokio::test(start_paused = true)]
    async fn held_round_outlasts_a_silent_guest() {
        let (mut host, _guest, id) = finished_round_with_guest().await;
        let second = Duration::from_secs(1);
        // The guest's last message comes ahead of the replay.
        tokio::time::sleep(second).await;
        host.call(gm::COMPONENT, gm::REPLAY_GAME, GameId(id)).await;
        wait_pinging(&mut [&mut host], IDLE_TIMEOUT - 2 * second).await;
        tokio::time::sleep(second).await;
        let removed = host.next_frame().await;
        assert_eq!(removed.header.command, gm::PLAYER_REMOVED);
        expect_round_start(&mut host).await;
    }

    #[tokio::test]
    async fn replay_by_a_player_who_is_not_the_host_is_refused() {
        let config = Arc::new(config());
        let mut host = Client::connect_to(&config, 1);
        let id = finished_game(&mut host).await;
        let mut other = Client::connect_to(&config, 2);
        other.call(auth::COMPONENT, auth::SILENT_LOGIN, Empty).await;

        let reply = other.call(gm::COMPONENT, gm::REPLAY_GAME, GameId(id)).await;
        assert_eq!(reply.header.error, game::ERR_PERMISSION_DENIED);
        assert_eq!(
            snapshot(&config).rooms[0].state,
            crate::snapshot::RoomState::Other(POST_GAME)
        );
    }
}
