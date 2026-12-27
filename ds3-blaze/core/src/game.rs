//! GameManager games: creation, joining, state, settings and attributes, and the
//! notifications that keep every member's client in step.
//!
//! Field layouts follow Pocket Relay Server's Mass Effect 3 game manager
//! (`src/session/models/game_manager.rs`, `src/services/game`, MIT, Jacobtread)
//! and the Blaze 3 TDF definitions of Aim4kill/BlazeSDK; values the Dead Space 3
//! client sends in `createGame` are echoed back instead of Mass Effect 3 constants.

use crate::components::{game_manager as gm, user_sessions as us};
use crate::fire::Frame;
use crate::models::{self, NetData, Player};
use crate::snapshot::{self, Checkpoint, RoomState, SetupReason};
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};
use tdf::prelude::{
    DecodeResult, GroupSlice, ObjectId, TdfDeserializeOwned, TdfDeserializer, TdfMap, TdfSerialize,
    TdfSerializer, TdfType, TdfTyped,
};
use tokio::sync::mpsc::UnboundedSender;

/// Game attribute holding the chapter and restore point.
const CHECKPOINT_ATTRIBUTE: &str = "GAME_CHECKPOINT";

/// Returns the snapshot's name for game state `state`.
fn room_state(state: u8) -> RoomState {
    match state {
        STATE_INITIALIZING => RoomState::Initializing,
        STATE_PRE_GAME => RoomState::PreGame,
        STATE_IN_GAME => RoomState::InGame,
        other => RoomState::Other(other),
    }
}

/// Game state the server assigns to a new game (`INITIALIZING`).
const STATE_INITIALIZING: u8 = 0x1;
/// Game state of a game in its lobby (`PRE_GAME`).
const STATE_PRE_GAME: u8 = 0x82;
/// Game state of a game being played (`IN_GAME`).
const STATE_IN_GAME: u8 = 0x83;
/// Game setting bit: matchmaking may place players in the game.
const SETTING_OPEN_TO_MATCHMAKING: u16 = 0x2;
/// Game setting bit: players may join while the game is `IN_GAME`.
const SETTING_JOIN_IN_PROGRESS: u16 = 0x100;
/// Player state of a member still connecting to the mesh (`ACTIVE_CONNECTING`).
const PLAYER_ACTIVE_CONNECTING: u8 = 0x2;
/// Player state of a member whose connection to the mesh is established.
const PLAYER_ACTIVE_CONNECTED: u8 = 0x4;
/// Team index meaning "any team with room".
const UNSPECIFIED_TEAM_INDEX: u16 = 0xFFFF;
/// `DatalessSetupContext` value: the receiver created the game.
const CREATE_GAME_SETUP: u8 = 0x0;
/// `DatalessSetupContext` value: the receiver joined the game.
const JOIN_GAME_SETUP: u8 = 0x1;
/// `GameSetupReason` union key of a `DatalessSetupContext`.
const SETUP_REASON_DATALESS: u8 = 0x0;
/// `GameSetupReason` union key of a `MatchmakingSetupContext`.
const SETUP_REASON_MATCHMAKING: u8 = 0x3;
/// Slot type of a public participant.
pub const SLOT_PUBLIC_PARTICIPANT: u8 = 0x0;
/// `PlayerNetConnectionStatus` of a mesh link that is down.
const LINK_DISCONNECTED: u8 = 0x0;
/// `PlayerNetConnectionStatus` of an established mesh link.
const LINK_CONNECTED: u8 = 0x2;

/// `PlayerRemoved` reason for a member that never finished connecting
/// (`PLAYER_JOIN_TIMEOUT`).
const REMOVE_REASON_JOIN_TIMEOUT: u8 = 0x0;
/// `PlayerRemoved` reason for a member whose mesh link broke (`PLAYER_CONN_LOST`).
const REMOVE_REASON_PLAYER_CONNECTION_LOST: u8 = 0x1;
/// `PlayerRemoved` reason for a member whose Blaze connection closed
/// (`BLAZESERVER_CONN_LOST`).
const REMOVE_REASON_CONNECTION_LOST: u8 = 0x2;
/// `GameRemoved` reason sent to the remaining members when the host leaves
/// (`HOST_LEAVING`).
const DESTROY_REASON_HOST_LEAVING: u8 = 0x3;

/// GameManager error `GAMEMANAGER_ERR_INVALID_GAME_ID`.
pub const ERR_INVALID_GAME_ID: u16 = 2;
/// GameManager error `GAMEMANAGER_ERR_GAME_FULL`.
pub const ERR_GAME_FULL: u16 = 4;
/// GameManager error `GAMEMANAGER_ERR_PERMISSION_DENIED`.
pub const ERR_PERMISSION_DENIED: u16 = 0x1e;
/// GameManager error `GAMEMANAGER_ERR_PLAYER_NOT_FOUND`.
pub const ERR_PLAYER_NOT_FOUND: u16 = 101;
/// GameManager error `GAMEMANAGER_ERR_ALREADY_GAME_MEMBER`.
pub const ERR_ALREADY_GAME_MEMBER: u16 = 103;

/// Parameters of a `createGame` request the server keeps.
pub struct CreateGameRequest {
    pub attributes: Vec<(String, String)>,
    pub name: String,
    pub settings: u16,
    pub game_type: String,
    pub topology: u8,
    /// Slot capacities (`PCAP`): public, then private.
    pub capacity: Vec<u16>,
    pub max_players: u16,
    pub presence: u8,
    pub voip: u8,
    /// Game protocol version string; members must report the same one.
    pub version: String,
}

impl CreateGameRequest {
    /// Returns the request read from `contents`, with defaults for missing fields.
    pub fn read(contents: &[u8]) -> Self {
        fn tag<T: for<'de> tdf::prelude::TdfDeserialize<'de> + tdf::prelude::TdfTyped>(
            contents: &[u8],
            tag: &[u8],
        ) -> Option<T> {
            TdfDeserializer::new(contents).tag(tag).ok()
        }
        Self {
            attributes: read_attributes(contents),
            name: tag(contents, b"GNAM").unwrap_or_default(),
            settings: tag(contents, b"GSET").unwrap_or_default(),
            game_type: tag(contents, b"GTYP").unwrap_or_default(),
            topology: tag(contents, b"NTOP").unwrap_or_default(),
            capacity: tag(contents, b"PCAP").unwrap_or_default(),
            max_players: tag(contents, b"PMAX").unwrap_or_default(),
            presence: tag(contents, b"PRES").unwrap_or_default(),
            voip: tag(contents, b"VOIP").unwrap_or_default(),
            version: tag(contents, b"VSTR").unwrap_or_default(),
        }
    }
}

/// Returns the `ATTR` string map of a request body in attribute order, empty when absent.
pub fn read_attributes(contents: &[u8]) -> Vec<(String, String)> {
    // `TdfMap` orders keys case-sensitively, so its order is discarded here.
    let mut attributes: Vec<(String, String)> = TdfDeserializer::new(contents)
        .tag::<TdfMap<String, String>>(b"ATTR")
        .map(|map| map.iter().cloned().collect())
        .unwrap_or_default();
    sort_attributes(&mut attributes);
    attributes
}

/// Sorts the key and value pairs of `attributes` in place by key, with ASCII case
/// folded to lower case.
fn sort_attributes(attributes: &mut [(String, String)]) {
    // BlazeSDK attribute maps compare keys case-insensitively and look them up by
    // binary search over the order received: in any other order the client cannot
    // find keys such as `chapterNumber`.
    attributes.sort_by(|(a, _), (b, _)| {
        a.bytes()
            .map(|c| c.to_ascii_lowercase())
            .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
    });
}

/// One entry of an `updateMeshConnection` request: the state of the reporter's
/// link to another member.
pub struct MeshLink {
    /// Member at the other end of the link (`PID`).
    pub player_id: u32,
    /// `PlayerNetConnectionStatus` (`STAT`).
    pub status: u8,
}

impl TdfTyped for MeshLink {
    const TYPE: TdfType = TdfType::Group;
}

impl TdfDeserializeOwned for MeshLink {
    fn deserialize_owned(r: &mut TdfDeserializer<'_>) -> DecodeResult<Self> {
        let player_id: u32 = r.tag(b"PID")?;
        let status: u8 = r.tag(b"STAT")?;
        GroupSlice::deserialize_content_skip(r)?;
        Ok(Self { player_id, status })
    }
}

/// Returns the links listed under `TARG` in an `updateMeshConnection` body, empty
/// when the list is missing or unreadable.
pub fn read_mesh_links(contents: &[u8]) -> Vec<MeshLink> {
    TdfDeserializer::new(contents)
        .tag(b"TARG")
        .unwrap_or_default()
}

/// Notifications held back until the response to the request that caused them
/// has been sent, in the order the EA server sends them.
#[derive(Default)]
pub struct Outbox(Vec<(UnboundedSender<Frame>, Frame)>);

impl Outbox {
    /// Queues `frame` for the connection behind `tx`.
    pub fn push(&mut self, tx: &UnboundedSender<Frame>, frame: Frame) {
        self.0.push((tx.clone(), frame));
    }

    /// Sends every queued frame in order.
    pub fn flush(self) {
        for (tx, frame) in self.0 {
            // A closed connection leaves its games through `Games::leave_all`.
            let _ = tx.send(frame);
        }
    }
}

/// A logged-in user: account, current network state and connection.
struct User {
    player: Player,
    net: NetData,
    tx: UnboundedSender<Frame>,
}

/// A member of a game and the channel its connection's frames go out on.
struct GamePlayer {
    player: Player,
    net: NetData,
    state: u8,
    /// Slot type (`SLOT`): public or private participant.
    slot_type: u8,
    tx: UnboundedSender<Frame>,
    /// Player attributes (`PATT`), sorted like game attributes.
    attributes: Vec<(String, String)>,
    /// Join time in microseconds since the Unix epoch (`TIME`).
    joined: u64,
    /// How the member entered the game.
    reason: SetupReason,
    /// Id of the last round the member has reported on.
    reported_round: Option<u64>,
}

impl GamePlayer {
    /// Returns `user` as a member in player state `state` and slot type
    /// `slot_type`, entered through `reason`.
    fn new(user: &User, state: u8, slot_type: u8, reason: SetupReason) -> Self {
        let joined = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(0);
        Self {
            player: user.player.clone(),
            net: user.net.clone(),
            state,
            slot_type,
            tx: user.tx.clone(),
            attributes: Vec::new(),
            joined,
            reason,
            reported_round: None,
        }
    }

    /// Writes the member as one `PROS`/`PDAT` group body.
    fn write<S: TdfSerializer>(&self, w: &mut S, game_id: u32, slot: usize) {
        w.group_body(|w| {
            w.tag_blob_empty(b"BLOB");
            w.tag_zero(b"EXID");
            w.tag_u32(b"GID", game_id);
            w.tag_u32(b"LOC", self.player.locale);
            w.tag_str(b"NAME", &self.player.name);
            if !self.attributes.is_empty() {
                w.tag_map_tuples(b"PATT", &self.attributes);
            }
            w.tag_u32(b"PID", self.player.id);
            models::write_network_address(w, b"PNET", self.net.address.as_ref());
            w.tag_owned(b"SID", slot);
            w.tag_u8(b"SLOT", self.slot_type);
            w.tag_u8(b"STAT", self.state);
            w.tag_u16(b"TIDX", UNSPECIFIED_TEAM_INDEX);
            w.tag_u64(b"TIME", self.joined);
            w.tag_alt(b"UGID", ObjectId::new_raw(0, 0, 0));
            w.tag_u32(b"UID", self.player.id);
        });
    }
}

/// One game: its settings and its members, the host first.
pub struct Game {
    pub id: u32,
    pub state: u8,
    pub settings: u16,
    attributes: Vec<(String, String)>,
    request: CreateGameRequest,
    seed: u32,
    /// Id of the round being played (`GSID`, `GRID`), under which its report is filed.
    reporting_id: u64,
    /// Whether the host has asked for a new round that has not started yet.
    replay_held: bool,
    players: Vec<GamePlayer>,
}

impl Game {
    /// Queues `value` as notification `command` for every member.
    fn notify_all<V: TdfSerialize + Clone>(&self, out: &mut Outbox, command: u16, value: V) {
        for member in &self.players {
            out.push(
                &member.tx,
                Frame::notify(gm::COMPONENT, command, value.clone()),
            );
        }
    }

    fn member(&self, player_id: u32) -> Option<&GamePlayer> {
        self.players.iter().find(|m| m.player.id == player_id)
    }

    /// Returns whether every guest connected to the mesh has reported on the
    /// current round.
    fn guests_reported(&self) -> bool {
        self.players
            .iter()
            .skip(1)
            .filter(|m| m.state == PLAYER_ACTIVE_CONNECTED)
            .all(|m| m.reported_round == Some(self.reporting_id))
    }

    /// Returns the number of slots of every type (`PCAP`), at least one.
    fn capacity(&self) -> usize {
        let total: usize = self.request.capacity.iter().map(|&c| usize::from(c)).sum();
        total.max(1)
    }

    /// Returns whether matchmaking may place another player in the game.
    fn open_to_matchmaking(&self) -> bool {
        let joinable_state = self.state == STATE_PRE_GAME
            || (self.state == STATE_IN_GAME && self.settings & SETTING_JOIN_IN_PROGRESS != 0);
        joinable_state
            && self.settings & SETTING_OPEN_TO_MATCHMAKING != 0
            && self.players.len() < self.capacity()
    }

    /// Sets member `player_id` to `ACTIVE_CONNECTED` and queues the change and
    /// `PlayerJoinCompleted` for every member; returns `false` when the member was
    /// not connecting.
    fn complete_join(&mut self, player_id: u32, out: &mut Outbox) -> bool {
        let Some(member) = self.players.iter_mut().find(|m| m.player.id == player_id) else {
            return false;
        };
        if member.state != PLAYER_ACTIVE_CONNECTING {
            return false;
        }
        member.state = PLAYER_ACTIVE_CONNECTED;
        let player = PlayerEvent {
            game_id: self.id,
            player_id,
        };
        self.notify_all(
            out,
            gm::GAME_PLAYER_STATE_CHANGE,
            PlayerStateChange {
                player,
                state: PLAYER_ACTIVE_CONNECTED,
            },
        );
        self.notify_all(out, gm::PLAYER_JOIN_COMPLETED, player);
        true
    }
}

/// All users, games and matchmaking sessions on this server.
#[derive(Default)]
pub struct Games {
    next_id: u32,
    next_reporting_id: u64,
    next_matchmaking_id: u32,
    users: HashMap<u32, User>,
    games: HashMap<u32, Game>,
    /// EA account ids that `lookupUsers` named, bound to player ids.
    accounts: HashMap<u64, u32>,
}

/// One player's entry into one game, as [`Games::join`] made it.
#[derive(Clone, Copy)]
pub struct JoinTicket {
    pub game_id: u32,
    pub player_id: u32,
    /// Join time of the membership (`GamePlayer::joined`); a later join of the
    /// same player to the same game carries a different one.
    joined: u64,
}

/// A finished round whose successor waits for the guests' reports, as
/// [`Games::replay`] held it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeldRound {
    pub game_id: u32,
    reporting_id: u64,
}

/// Outcome of [`Games::replay`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Replay {
    /// The new round has started.
    Started,
    /// The new round waits for the guests' reports on the finished one.
    Held(HeldRound),
    UnknownGame,
}

/// A logged-in player that `lookupUsers` names.
pub struct FoundUser {
    pub player_id: u32,
    /// Whether this lookup bound the requested account id to the player.
    pub bound: bool,
}

impl Games {
    /// Returns a player named `name`, or `name` followed by `-2`, `-3` and so on
    /// when a logged-in user already holds the id derived from it.
    pub fn unique_player(&self, name: &str, locale: u32) -> Player {
        let mut player = Player::from_name(name, locale);
        let mut suffix = 1;
        while self.users.contains_key(&player.id) {
            suffix += 1;
            player = Player::from_name(&format!("{name}-{suffix}"), locale);
        }
        player
    }

    /// Registers `player` as logged in on the connection behind `tx`.
    pub fn log_in(&mut self, player: Player, net: NetData, tx: UnboundedSender<Frame>) {
        self.users.insert(player.id, User { player, net, tx });
    }

    /// Unregisters player `player_id` if it is still logged in on the connection
    /// behind `tx`.
    pub fn log_out(&mut self, player_id: u32, tx: &UnboundedSender<Frame>) {
        if self
            .users
            .get(&player_id)
            .is_some_and(|user| user.tx.same_channel(tx))
        {
            self.users.remove(&player_id);
        }
    }

    /// Stores `net` as the network state of player `player_id`, in its user
    /// record and in every game it is a member of.
    pub fn update_net(&mut self, player_id: u32, net: &NetData) {
        if let Some(user) = self.users.get_mut(&player_id) {
            user.net = net.clone();
        }
        for game in self.games.values_mut() {
            if let Some(member) = game.players.iter_mut().find(|m| m.player.id == player_id) {
                member.net = net.clone();
            }
        }
    }

    /// Returns `UserSessionExtendedDataUpdate` for player `player_id` with its
    /// network state and game memberships, or `None` when it is not logged in.
    pub fn session_update(&self, player_id: u32) -> Option<Frame> {
        let user = self.users.get(&player_id)?;
        let games = self.games_of(player_id);
        Some(Frame::notify(
            us::COMPONENT,
            us::USER_SESSION_EXTENDED_DATA_UPDATE,
            models::ExtendedDataUpdate {
                player_id,
                net: &user.net,
                games: &games,
            },
        ))
    }

    /// Queues [`Games::session_update`] for player `player_id` on its own connection.
    fn queue_session_update(&self, player_id: u32, out: &mut Outbox) {
        if let (Some(user), Some(frame)) =
            (self.users.get(&player_id), self.session_update(player_id))
        {
            out.push(&user.tx, frame);
        }
    }

    /// Creates a game hosted by player `host_id`, queues its `GameSetup` and the
    /// host's session update, and returns the game id; returns `None` when the
    /// host is not logged in.
    pub fn create(
        &mut self,
        request: CreateGameRequest,
        host_id: u32,
        out: &mut Outbox,
    ) -> Option<u32> {
        let host = GamePlayer::new(
            self.users.get(&host_id)?,
            PLAYER_ACTIVE_CONNECTED,
            SLOT_PUBLIC_PARTICIPANT,
            SetupReason::Create,
        );
        self.next_id += 1;
        let id = self.next_id;
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let game = Game {
            id,
            state: STATE_INITIALIZING,
            settings: request.settings,
            attributes: request.attributes.clone(),
            request,
            seed,
            reporting_id: self.new_reporting_id(),
            replay_held: false,
            players: vec![host],
        };
        let setup = GameSetup {
            game: &game,
            reason: SetupReason::Create,
            receiver: host_id,
        };
        out.push(
            &game.players[0].tx,
            Frame::notify(gm::COMPONENT, gm::GAME_SETUP, setup),
        );
        self.games.insert(id, game);
        self.queue_session_update(host_id, out);
        Some(id)
    }

    /// Returns the logged-in player that `identity` names under lookup type
    /// `lookup_type` (a `LOOKUP_BY_*` value), or `None`.
    ///
    /// An account id that is neither a player id nor bound to a logged-in player
    /// is bound to the only logged-in player other than `requester` without a
    /// bound account id. A binding lasts until a lookup finds its player offline.
    pub fn find_user(
        &mut self,
        requester: u32,
        lookup_type: u8,
        identity: &models::UserIdentification,
    ) -> Option<FoundUser> {
        let known = |player_id: u32| {
            Some(FoundUser {
                player_id,
                bound: false,
            })
        };
        match lookup_type {
            models::LOOKUP_BY_BLAZE_ID => u32::try_from(identity.blaze_id)
                .ok()
                .filter(|id| self.users.contains_key(id))
                .and_then(known),
            models::LOOKUP_BY_PERSONA_NAME => self
                .users
                .values()
                .find(|user| user.player.name.eq_ignore_ascii_case(&identity.name))
                .and_then(|user| known(user.player.id)),
            models::LOOKUP_BY_ACCOUNT_ID => {
                let account_id = identity.account_id;
                if let Some(&player_id) = self.accounts.get(&account_id) {
                    if self.users.contains_key(&player_id) {
                        return known(player_id);
                    }
                    // The bound player is offline. The same person logging in again
                    // under another player id (a `-2` suffix while the old session
                    // lingers) would otherwise stay unreachable until a restart.
                    self.accounts.remove(&account_id);
                }
                if let Some(id) = u32::try_from(account_id)
                    .ok()
                    .filter(|id| self.users.contains_key(id))
                {
                    return known(id);
                }
                // The client takes its friends' EA account ids from the EA App, and
                // login never shows the server a player's own one, so an unknown id
                // is matched by elimination.
                let mut candidates = self.users.keys().copied().filter(|&id| {
                    id != requester && !self.accounts.values().any(|&bound| bound == id)
                });
                let player_id = candidates.next()?;
                if candidates.next().is_some() {
                    return None;
                }
                self.accounts.insert(account_id, player_id);
                Some(FoundUser {
                    player_id,
                    bound: true,
                })
            }
            _ => None,
        }
    }

    /// Returns the `lookupUsers` entry of logged-in player `player_id`, or `None`.
    ///
    /// `USER.AID` carries the account id bound to the player, or the player id
    /// when none is.
    pub fn user_data(&self, player_id: u32) -> Option<models::UserData<'_>> {
        let user = self.users.get(&player_id)?;
        let account_id = self
            .accounts
            .iter()
            .find(|&(_, &id)| id == player_id)
            .map_or(u64::from(player_id), |(&account_id, _)| account_id);
        Some(models::UserData {
            player: &user.player,
            account_id,
            net: &user.net,
            games: self.games_of(player_id),
        })
    }

    /// Returns the name of logged-in player `player_id`, or `None`.
    pub fn player_name(&self, player_id: u32) -> Option<&str> {
        self.users
            .get(&player_id)
            .map(|user| user.player.name.as_str())
    }

    /// Returns every game as the snapshot shows it, by id.
    pub fn rooms(&self) -> Vec<snapshot::Room> {
        let mut rooms: Vec<snapshot::Room> = self
            .games
            .values()
            .map(|game| snapshot::Room {
                id: game.id,
                name: game.request.name.clone(),
                state: room_state(game.state),
                open_to_matchmaking: game.settings & SETTING_OPEN_TO_MATCHMAKING != 0,
                capacity: game.capacity(),
                members: game
                    .players
                    .iter()
                    .map(|member| snapshot::Member {
                        player_id: member.player.id,
                        name: member.player.name.clone(),
                        connected: member.state == PLAYER_ACTIVE_CONNECTED,
                        joined_by: member.reason,
                    })
                    .collect(),
                checkpoint: game
                    .attributes
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(CHECKPOINT_ATTRIBUTE))
                    .and_then(|(_, value)| Checkpoint::parse(value)),
            })
            .collect();
        rooms.sort_by_key(|room| room.id);
        rooms
    }

    /// Returns whether game `id` exists.
    pub fn contains(&self, id: u32) -> bool {
        self.games.contains_key(&id)
    }

    /// Returns the player id of the host of game `id`, or `None` for an unknown game.
    pub fn host_of(&self, id: u32) -> Option<u32> {
        self.games.get(&id).map(|game| game.players[0].player.id)
    }

    /// Returns the ids of the games player `player_id` is a member of, ascending.
    pub fn games_of(&self, player_id: u32) -> Vec<u32> {
        let mut ids: Vec<u32> = self
            .games
            .values()
            .filter(|game| game.member(player_id).is_some())
            .map(|game| game.id)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Returns the oldest game matchmaking may place player `player_id` in, or
    /// `None` when there is none.
    ///
    /// With `version` given, only games created with that game protocol version
    /// (`VSTR`) qualify.
    pub fn find_match(&self, player_id: u32, version: Option<&str>) -> Option<u32> {
        self.games
            .values()
            .filter(|game| {
                game.open_to_matchmaking()
                    && game.member(player_id).is_none()
                    && version.is_none_or(|v| game.request.version == v)
            })
            .map(|game| game.id)
            .min()
    }

    /// Adds player `player_id` to game `id` in slot type `slot_type`, queues the
    /// notifications that introduce it and returns the ticket of the new
    /// membership, or returns a GameManager error code.
    ///
    /// Existing members receive the newcomer's `UserAdded` and `UserUpdated` and
    /// then `PlayerJoining`; the newcomer receives the same pair for each existing
    /// member, then `GameSetup` with `reason`, then its session update. The
    /// newcomer stays `ACTIVE_CONNECTING` until [`Games::update_mesh`] completes
    /// the join or [`Games::expire_join`] removes it.
    pub fn join(
        &mut self,
        id: u32,
        player_id: u32,
        slot_type: u8,
        reason: SetupReason,
        out: &mut Outbox,
    ) -> Result<JoinTicket, u16> {
        let Some(user) = self.users.get(&player_id) else {
            return Err(ERR_PLAYER_NOT_FOUND);
        };
        let Some(game) = self.games.get_mut(&id) else {
            return Err(ERR_INVALID_GAME_ID);
        };
        if game.member(player_id).is_some() {
            return Err(ERR_ALREADY_GAME_MEMBER);
        }
        if game.players.len() >= game.capacity() {
            return Err(ERR_GAME_FULL);
        }
        let newcomer = GamePlayer::new(user, PLAYER_ACTIVE_CONNECTING, slot_type, reason);
        let subscribed = models::USER_SUBSCRIBED | models::USER_ONLINE;
        for member in &game.players {
            let added = models::UserAdded {
                player: &newcomer.player,
                net: &newcomer.net,
            };
            out.push(
                &member.tx,
                Frame::notify(us::COMPONENT, us::USER_ADDED, added),
            );
            let updated = models::UserUpdated {
                flags: subscribed,
                player_id,
            };
            out.push(
                &member.tx,
                Frame::notify(us::COMPONENT, us::USER_UPDATED, updated),
            );
            let added = models::UserAdded {
                player: &member.player,
                net: &member.net,
            };
            out.push(
                &newcomer.tx,
                Frame::notify(us::COMPONENT, us::USER_ADDED, added),
            );
            let updated = models::UserUpdated {
                flags: subscribed,
                player_id: member.player.id,
            };
            out.push(
                &newcomer.tx,
                Frame::notify(us::COMPONENT, us::USER_UPDATED, updated),
            );
        }
        let slot = game.players.len();
        let joining = PlayerJoining {
            game_id: id,
            player: &newcomer,
            slot,
        };
        game.notify_all(out, gm::PLAYER_JOINING, joining);
        let tx = newcomer.tx.clone();
        let ticket = JoinTicket {
            game_id: id,
            player_id,
            joined: newcomer.joined,
        };
        game.players.push(newcomer);
        let setup = GameSetup {
            game,
            reason,
            receiver: player_id,
        };
        out.push(&tx, Frame::notify(gm::COMPONENT, gm::GAME_SETUP, setup));
        self.queue_session_update(player_id, out);
        Ok(ticket)
    }

    /// Removes the member `ticket` names with reason `PLAYER_JOIN_TIMEOUT` when
    /// that membership is still `ACTIVE_CONNECTING`, and returns whether it did.
    pub fn expire_join(&mut self, ticket: &JoinTicket, out: &mut Outbox) -> bool {
        let pending = self
            .games
            .get(&ticket.game_id)
            .and_then(|game| game.member(ticket.player_id))
            .is_some_and(|m| m.joined == ticket.joined && m.state == PLAYER_ACTIVE_CONNECTING);
        pending
            && self.remove_player(
                ticket.game_id,
                ticket.player_id,
                REMOVE_REASON_JOIN_TIMEOUT,
                out,
            )
    }

    /// Returns a new reporting id.
    fn new_reporting_id(&mut self) -> u64 {
        self.next_reporting_id += 1;
        self.next_reporting_id
    }

    /// Returns a new matchmaking session id.
    pub fn next_matchmaking_id(&mut self) -> u32 {
        self.next_matchmaking_id += 1;
        self.next_matchmaking_id
    }

    /// Sets the state of game `id` and queues the change for its members; returns
    /// `false` for an unknown game.
    pub fn advance_state(&mut self, id: u32, state: u8, out: &mut Outbox) -> bool {
        let Some(game) = self.games.get_mut(&id) else {
            return false;
        };
        game.state = state;
        game.notify_all(
            out,
            gm::GAME_STATE_CHANGE,
            StateChange { game_id: id, state },
        );
        true
    }

    /// Starts a new round of game `id` for its host, or holds it until every
    /// connected guest has reported on the finished one.
    ///
    /// A held round starts through [`Games::report_round`], when the last awaited
    /// guest leaves the game, or through [`Games::expire_hold`].
    pub fn replay(&mut self, id: u32, out: &mut Outbox) -> Replay {
        let Some(game) = self.games.get_mut(&id) else {
            return Replay::UnknownGame;
        };
        // By its code, a guest's game that handles `POST_GAME` and the following
        // `IN_GAME` in one frame loses the start of the round: it then ignores the
        // host's restarts of the level, and the host waits for its answer without
        // end. The report shows that the guest's game has handled `POST_GAME`.
        game.replay_held = true;
        let held = HeldRound {
            game_id: id,
            reporting_id: game.reporting_id,
        };
        if self.start_reported_round(id, out) {
            Replay::Started
        } else {
            Replay::Held(held)
        }
    }

    /// Records player `player_id`'s report on round `reporting_id` and returns the
    /// id of the game whose held round it starts, if any.
    pub fn report_round(
        &mut self,
        player_id: u32,
        reporting_id: u64,
        out: &mut Outbox,
    ) -> Option<u32> {
        let game = self
            .games
            .values_mut()
            .find(|game| game.reporting_id == reporting_id)?;
        let member = game.players.iter_mut().find(|m| m.player.id == player_id)?;
        member.reported_round = Some(reporting_id);
        let id = game.id;
        self.start_reported_round(id, out).then_some(id)
    }

    /// Starts the round `held` waits for without the missing reports; returns
    /// `false` when it has already started or its game is gone.
    pub fn expire_hold(&mut self, held: &HeldRound, out: &mut Outbox) -> bool {
        let waiting = self
            .games
            .get(&held.game_id)
            .is_some_and(|game| game.replay_held && game.reporting_id == held.reporting_id);
        if waiting {
            self.start_round(held.game_id, out);
        }
        waiting
    }

    /// Starts the held round of game `id` if no guest's report is missing and
    /// returns whether it did.
    fn start_reported_round(&mut self, id: u32, out: &mut Outbox) -> bool {
        let ready = self
            .games
            .get(&id)
            .is_some_and(|game| game.replay_held && game.guests_reported());
        if ready {
            self.start_round(id, out);
        }
        ready
    }

    /// Returns game `id` to `PRE_GAME` under a new reporting id and queues both
    /// changes for its members.
    fn start_round(&mut self, id: u32, out: &mut Outbox) {
        // The state change alone is not enough: the host's game then leaves the
        // room in `PRE_GAME` instead of moving it to `IN_GAME`.
        self.advance_state(id, STATE_PRE_GAME, out);
        let reporting_id = self.new_reporting_id();
        let Some(game) = self.games.get_mut(&id) else {
            return;
        };
        game.replay_held = false;
        game.reporting_id = reporting_id;
        game.notify_all(
            out,
            gm::GAME_REPORTING_ID_CHANGE,
            ReportingIdChange {
                game_id: id,
                reporting_id,
            },
        );
    }

    /// Sets the settings of game `id` and queues the change for its members;
    /// returns `false` for an unknown game.
    pub fn set_settings(&mut self, id: u32, settings: u16, out: &mut Outbox) -> bool {
        let Some(game) = self.games.get_mut(&id) else {
            return false;
        };
        game.settings = settings;
        game.notify_all(
            out,
            gm::GAME_SETTINGS_CHANGE,
            SettingsChange {
                game_id: id,
                settings,
            },
        );
        true
    }

    /// Merges `changes` into the attributes of game `id` and queues the changed
    /// entries for its members; returns `false` for an unknown game.
    pub fn set_attributes(
        &mut self,
        id: u32,
        changes: Vec<(String, String)>,
        out: &mut Outbox,
    ) -> bool {
        let Some(game) = self.games.get_mut(&id) else {
            return false;
        };
        merge_attributes(&mut game.attributes, &changes);
        game.notify_all(
            out,
            gm::GAME_ATTRIB_CHANGE,
            AttributesChange {
                game_id: id,
                attributes: changes,
            },
        );
        true
    }

    /// Merges `changes` into the attributes of player `player_id` in game `id` and
    /// queues the changed entries for the game's members; returns `false` when the
    /// player is not in that game.
    pub fn set_player_attributes(
        &mut self,
        id: u32,
        player_id: u32,
        changes: Vec<(String, String)>,
        out: &mut Outbox,
    ) -> bool {
        let Some(game) = self.games.get_mut(&id) else {
            return false;
        };
        let Some(member) = game.players.iter_mut().find(|m| m.player.id == player_id) else {
            return false;
        };
        merge_attributes(&mut member.attributes, &changes);
        let change = PlayerAttributesChange {
            game_id: id,
            player_id,
            attributes: changes,
        };
        game.notify_all(out, gm::PLAYER_ATTRIB_CHANGE, change);
        true
    }

    /// Applies the mesh links player `reporter` reports for game `id` and returns
    /// a log line per change made.
    ///
    /// A connected link completes the join of whichever end is still connecting.
    /// A link reported down removes the guest at one end: the target when the host
    /// reports it, the reporter when it is a guest's link to the host. A report
    /// from a player outside the game changes nothing.
    pub fn update_mesh(
        &mut self,
        id: u32,
        reporter: u32,
        links: &[MeshLink],
        out: &mut Outbox,
    ) -> Vec<String> {
        let Some(game) = self.games.get_mut(&id) else {
            return vec![format!("game {id} unknown")];
        };
        if game.member(reporter).is_none() {
            return vec![format!(
                "player {reporter} is not in game {id}, report ignored"
            )];
        }
        let host_id = game.players[0].player.id;
        let mut events = Vec::new();
        let mut dropped = Vec::new();
        for link in links {
            match link.status {
                LINK_CONNECTED => {
                    for end in [reporter, link.player_id] {
                        if game.complete_join(end, out) {
                            events.push(format!("player {end} finished joining game {id}"));
                        }
                    }
                }
                LINK_DISCONNECTED => {
                    let guest = if reporter == host_id {
                        link.player_id
                    } else if link.player_id == host_id {
                        reporter
                    } else {
                        continue;
                    };
                    if let Some(member) = game.member(guest) {
                        let reason = if member.state == PLAYER_ACTIVE_CONNECTING {
                            REMOVE_REASON_JOIN_TIMEOUT
                        } else {
                            REMOVE_REASON_PLAYER_CONNECTION_LOST
                        };
                        dropped.push((guest, reason));
                    }
                }
                _ => {}
            }
        }
        for (guest, reason) in dropped {
            if self.remove_player(id, guest, reason, out) {
                events.push(format!(
                    "player {guest} removed from game {id}: mesh link down, reason {reason}"
                ));
            }
        }
        events
    }

    /// Removes player `player_id` from game `id` for `reason` and returns `false`
    /// when the player is not in that game.
    ///
    /// Every member including the removed one receives `PlayerRemoved`, and the
    /// removed one its session update. When the host leaves, the remaining members
    /// receive `GameRemoved` and their session updates and the game is deleted, as
    /// it is once empty. A round held for the removed player's report starts.
    pub fn remove_player(&mut self, id: u32, player_id: u32, reason: u8, out: &mut Outbox) -> bool {
        let Some(game) = self.games.get_mut(&id) else {
            return false;
        };
        let Some(index) = game.players.iter().position(|m| m.player.id == player_id) else {
            return false;
        };
        game.notify_all(
            out,
            gm::PLAYER_REMOVED,
            PlayerRemoved {
                game_id: id,
                player_id,
                reason,
            },
        );
        game.players.remove(index);
        let destroy = index == 0 || game.players.is_empty();
        if destroy {
            self.destroy(id, DESTROY_REASON_HOST_LEAVING, out);
        } else {
            self.start_reported_round(id, out);
        }
        self.queue_session_update(player_id, out);
        true
    }

    /// Deletes game `id`, queues `GameRemoved` with `reason` and the session
    /// update for each member left in it, and returns `false` for an unknown game.
    pub fn destroy(&mut self, id: u32, reason: u8, out: &mut Outbox) -> bool {
        let Some(game) = self.games.remove(&id) else {
            return false;
        };
        let removed = GameRemoved {
            game_id: id,
            reason,
        };
        for member in &game.players {
            out.push(
                &member.tx,
                Frame::notify(gm::COMPONENT, gm::GAME_REMOVED, removed),
            );
            self.queue_session_update(member.player.id, out);
        }
        true
    }

    /// Removes player `player_id` from every game, as when its connection closes.
    pub fn leave_all(&mut self, player_id: u32, out: &mut Outbox) {
        for id in self.games_of(player_id) {
            self.remove_player(id, player_id, REMOVE_REASON_CONNECTION_LOST, out);
        }
    }
}

/// Merges `changes` into `attributes`, matching keys without regard to ASCII case,
/// and keeps `attributes` in attribute order.
fn merge_attributes(attributes: &mut Vec<(String, String)>, changes: &[(String, String)]) {
    for (key, value) in changes {
        match attributes
            .iter_mut()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
        {
            Some(entry) => entry.1 = value.clone(),
            None => attributes.push((key.clone(), value.clone())),
        }
    }
    sort_attributes(attributes);
}

/// `GameSetup` notification describing `game` to member `receiver`.
struct GameSetup<'a> {
    game: &'a Game,
    reason: SetupReason,
    receiver: u32,
}

impl TdfSerialize for GameSetup<'_> {
    fn serialize<S: TdfSerializer>(&self, w: &mut S) {
        let game = self.game;
        let request = &game.request;
        let host = &game.players[0];
        w.group(b"GAME", |w| {
            w.tag_list_iter_owned(b"ADMN", std::iter::once(host.player.id));
            w.tag_map_tuples(b"ATTR", &game.attributes);
            w.tag_list_slice(b"CAP", &request.capacity);
            w.tag_u32(b"GID", game.id);
            w.tag_str(b"GNAM", &request.name);
            w.tag_u64(b"GPVH", version_hash(&request.version));
            w.tag_u16(b"GSET", game.settings);
            w.tag_u64(b"GSID", game.reporting_id);
            w.tag_u8(b"GSTA", game.state);
            w.tag_str(b"GTYP", &request.game_type);
            w.tag_str_empty(b"GURL");
            w.tag_list_start(b"HNET", TdfType::Group, 1);
            models::write_network_address_element(w, host.net.address.as_ref());
            w.tag_u32(b"HSES", host.player.id);
            w.tag_zero(b"IGNO");
            w.tag_u16(b"MCAP", request.max_players);
            host.net.qos.write(w, b"NQOS");
            w.tag_zero(b"NRES");
            w.tag_u8(b"NTOP", request.topology);
            w.tag_str_empty(b"PGID");
            w.tag_blob_empty(b"PGSR");
            w.group(b"PHST", |w| {
                w.tag_u32(b"HPID", host.player.id);
                w.tag_zero(b"HSLT");
            });
            w.tag_u8(b"PRES", request.presence);
            // EA's server leaves the ping site alias of a Dead Space 3 game empty.
            w.tag_str_empty(b"PSAS");
            w.tag_zero(b"QCAP");
            w.tag_u32(b"SEED", game.seed);
            w.tag_zero(b"TCAP");
            w.group(b"THST", |w| {
                w.tag_u32(b"HPID", host.player.id);
                w.tag_zero(b"HSLT");
            });
            w.tag_str(
                b"UUID",
                &format!("00000000-0000-0000-0000-{:012x}", game.id),
            );
            w.tag_u8(b"VOIP", request.voip);
            w.tag_str(b"VSTR", &request.version);
            w.tag_blob_empty(b"XNNC");
            w.tag_blob_empty(b"XSES");
        });
        w.tag_list_start(b"PROS", TdfType::Group, game.players.len());
        for (slot, member) in game.players.iter().enumerate() {
            member.write(w, game.id, slot);
        }
        match self.reason {
            SetupReason::Create | SetupReason::Join => {
                let context = if matches!(self.reason, SetupReason::Create) {
                    CREATE_GAME_SETUP
                } else {
                    JOIN_GAME_SETUP
                };
                w.tag_union_start(b"REAS", SETUP_REASON_DATALESS);
                w.group(b"VALU", |w| w.tag_u8(b"DCTX", context));
            }
            SetupReason::Matchmaking { session_id } => {
                w.tag_union_start(b"REAS", SETUP_REASON_MATCHMAKING);
                w.group(b"VALU", |w| {
                    w.tag_u32(b"FIT", MATCHMAKING_MAX_FIT);
                    w.tag_u32(b"MAXF", MATCHMAKING_MAX_FIT);
                    w.tag_u32(b"MSID", session_id);
                    w.tag_u8(b"RSLT", MATCHMAKING_JOINED_EXISTING_GAME);
                    w.tag_u32(b"USID", self.receiver);
                });
            }
        }
    }
}

/// `createGame` response.
pub struct CreateGameResponse {
    pub game_id: u32,
}

impl TdfSerialize for CreateGameResponse {
    fn serialize<S: TdfSerializer>(&self, w: &mut S) {
        w.tag_u32(b"GID", self.game_id);
    }
}

/// `joinGame` response for a player placed in game `game_id` (`JGS` `JOINED_GAME`).
pub struct JoinGameResponse {
    pub game_id: u32,
}

impl TdfSerialize for JoinGameResponse {
    fn serialize<S: TdfSerializer>(&self, w: &mut S) {
        w.tag_u32(b"GID", self.game_id);
        w.tag_zero(b"JGS");
    }
}

/// `PlayerJoining` notification announcing `player` in slot `slot`.
#[derive(Clone)]
struct PlayerJoining<'a> {
    game_id: u32,
    player: &'a GamePlayer,
    slot: usize,
}

impl TdfSerialize for PlayerJoining<'_> {
    fn serialize<S: TdfSerializer>(&self, w: &mut S) {
        w.tag_u32(b"GID", self.game_id);
        w.tag_group(b"PDAT");
        self.player.write(w, self.game_id, self.slot);
    }
}

/// Game and player ids: the `PlayerJoinCompleted` notification and the head of
/// `GamePlayerStateChange`.
#[derive(Clone, Copy)]
struct PlayerEvent {
    game_id: u32,
    player_id: u32,
}

impl TdfSerialize for PlayerEvent {
    fn serialize<S: TdfSerializer>(&self, w: &mut S) {
        w.tag_u32(b"GID", self.game_id);
        w.tag_u32(b"PID", self.player_id);
    }
}

/// `GamePlayerStateChange` notification.
#[derive(Clone, Copy)]
struct PlayerStateChange {
    player: PlayerEvent,
    state: u8,
}

impl TdfSerialize for PlayerStateChange {
    fn serialize<S: TdfSerializer>(&self, w: &mut S) {
        self.player.serialize(w);
        w.tag_u8(b"STAT", self.state);
    }
}

/// `GameRemoved` notification.
#[derive(Clone, Copy)]
struct GameRemoved {
    game_id: u32,
    reason: u8,
}

impl TdfSerialize for GameRemoved {
    fn serialize<S: TdfSerializer>(&self, w: &mut S) {
        w.tag_u32(b"GID", self.game_id);
        w.tag_u8(b"REAS", self.reason);
    }
}

/// `GameReportingIDChange` notification.
#[derive(Clone)]
struct ReportingIdChange {
    game_id: u32,
    reporting_id: u64,
}

impl TdfSerialize for ReportingIdChange {
    fn serialize<S: TdfSerializer>(&self, w: &mut S) {
        w.tag_u32(b"GID", self.game_id);
        w.tag_u64(b"GRID", self.reporting_id);
    }
}

/// `GameReportSubmitted` notification of a final report accepted without error.
pub struct ReportSubmitted {
    /// Id of the round the report is about.
    pub reporting_id: u64,
}

impl TdfSerialize for ReportSubmitted {
    fn serialize<S: TdfSerializer>(&self, w: &mut S) {
        w.tag_var_int_list_empty(b"DATA");
        w.tag_zero(b"EROR");
        w.tag_bool(b"FNL", true);
        // EA's server files the report's history under its reporting id.
        w.tag_u64(b"GHID", self.reporting_id);
        w.tag_u64(b"GRID", self.reporting_id);
    }
}

/// `GameStateChange` notification.
#[derive(Clone)]
struct StateChange {
    game_id: u32,
    state: u8,
}

impl TdfSerialize for StateChange {
    fn serialize<S: TdfSerializer>(&self, w: &mut S) {
        w.tag_u32(b"GID", self.game_id);
        w.tag_u8(b"GSTA", self.state);
    }
}

/// `GameSettingsChange` notification; the settings travel under `ATTR`.
#[derive(Clone)]
struct SettingsChange {
    game_id: u32,
    settings: u16,
}

impl TdfSerialize for SettingsChange {
    fn serialize<S: TdfSerializer>(&self, w: &mut S) {
        w.tag_u16(b"ATTR", self.settings);
        w.tag_u32(b"GID", self.game_id);
    }
}

/// `GameAttribChange` notification with the changed attributes.
#[derive(Clone)]
struct AttributesChange {
    game_id: u32,
    attributes: Vec<(String, String)>,
}

impl TdfSerialize for AttributesChange {
    fn serialize<S: TdfSerializer>(&self, w: &mut S) {
        w.tag_map_tuples(b"ATTR", &self.attributes);
        w.tag_u32(b"GID", self.game_id);
    }
}

/// `PlayerAttribChange` notification with the changed attributes of one member.
#[derive(Clone)]
struct PlayerAttributesChange {
    game_id: u32,
    player_id: u32,
    attributes: Vec<(String, String)>,
}

impl TdfSerialize for PlayerAttributesChange {
    fn serialize<S: TdfSerializer>(&self, w: &mut S) {
        w.tag_map_tuples(b"ATTR", &self.attributes);
        w.tag_u32(b"GID", self.game_id);
        w.tag_u32(b"PID", self.player_id);
    }
}

/// `PlayerRemoved` notification.
#[derive(Clone)]
struct PlayerRemoved {
    game_id: u32,
    player_id: u32,
    reason: u8,
}

impl TdfSerialize for PlayerRemoved {
    fn serialize<S: TdfSerializer>(&self, w: &mut S) {
        w.tag_zero(b"CNTX");
        w.tag_u32(b"GID", self.game_id);
        w.tag_u32(b"PID", self.player_id);
        w.tag_u8(b"REAS", self.reason);
    }
}

/// `GPVH` values EA's server sends for game protocol versions, keyed by `VSTR`.
const KNOWN_VERSION_HASHES: [(&str, u64); 1] = [("Feb 15 2013 11:50:11", 0x78b4_a18f_1da6_fe53)];

/// Returns the game protocol version hash (`GPVH`) of `version`.
///
/// Versions in [`KNOWN_VERSION_HASHES`] get EA's value. Other versions get FNV-1
/// over the bytes with 64-bit arithmetic and the 32-bit offset and prime, as
/// Pocket Relay computes it for Mass Effect 3 (credited there to Aim4kill).
fn version_hash(version: &str) -> u64 {
    if let Some((_, hash)) = KNOWN_VERSION_HASHES.iter().find(|(v, _)| *v == version) {
        return *hash;
    }
    const OFFSET: u64 = 2_166_136_261;
    const PRIME: u64 = 16_777_619;
    version.bytes().fold(OFFSET, |hash, byte| {
        hash.wrapping_mul(PRIME) ^ u64::from(byte)
    })
}

/// Matchmaking result `SUCCESS_JOINED_EXISTING_GAME`.
const MATCHMAKING_JOINED_EXISTING_GAME: u8 = 0x2;
/// Matchmaking result `TIMED_OUT`.
pub const MATCHMAKING_TIMED_OUT: u8 = 0x3;
/// Highest fit score EA's server reports for Dead Space 3 matchmaking (`MAXF`).
const MATCHMAKING_MAX_FIT: u32 = 13000;

/// `startMatchmaking` response.
pub struct StartMatchmakingResponse {
    pub session_id: u32,
}

impl TdfSerialize for StartMatchmakingResponse {
    fn serialize<S: TdfSerializer>(&self, w: &mut S) {
        w.tag_u32(b"MSID", self.session_id);
    }
}

/// `MatchmakingFailed` notification ending matchmaking session `session_id`.
pub struct MatchmakingFailed {
    pub session_id: u32,
    pub player_id: u32,
    pub result: u8,
}

impl TdfSerialize for MatchmakingFailed {
    fn serialize<S: TdfSerializer>(&self, w: &mut S) {
        w.tag_u32(b"MAXF", MATCHMAKING_MAX_FIT);
        w.tag_u32(b"MSID", self.session_id);
        w.tag_u8(b"RSLT", self.result);
        w.tag_u32(b"USID", self.player_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{LOOKUP_BY_ACCOUNT_ID, LOOKUP_BY_PERSONA_NAME, UserIdentification};
    use tokio::sync::mpsc::unbounded_channel;

    /// Logs in a player named `name` and returns its id.
    fn log_in(games: &mut Games, name: &str) -> u32 {
        let player = Player::from_name(name, 0);
        let id = player.id;
        games.log_in(player, NetData::default(), unbounded_channel().0);
        id
    }

    /// Returns a two-slot game request with game protocol version `version`.
    fn request(version: &str) -> CreateGameRequest {
        CreateGameRequest {
            attributes: Vec::new(),
            name: "room".into(),
            settings: SETTING_OPEN_TO_MATCHMAKING,
            game_type: String::new(),
            topology: 0,
            capacity: vec![2, 0],
            max_players: 2,
            presence: 0,
            voip: 0,
            version: version.into(),
        }
    }

    /// Logs in a host and a guest, creates the host's game in `PRE_GAME` and
    /// joins the guest to it; returns the games, the guest's ticket and the host's id.
    fn host_and_guest() -> (Games, JoinTicket, u32) {
        let mut games = Games::default();
        let host = log_in(&mut games, "host");
        let guest = log_in(&mut games, "guest");
        let mut out = Outbox::default();
        let id = games.create(request("v1"), host, &mut out).unwrap();
        games.advance_state(id, STATE_PRE_GAME, &mut out);
        let ticket = games
            .join(
                id,
                guest,
                SLOT_PUBLIC_PARTICIPANT,
                SetupReason::Join,
                &mut out,
            )
            .unwrap();
        (games, ticket, host)
    }

    /// Returns the GameManager command ids `out` holds, in order.
    fn commands(out: &Outbox) -> Vec<u16> {
        out.0
            .iter()
            .filter(|(_, f)| f.header.component == gm::COMPONENT)
            .map(|(_, f)| f.header.command)
            .collect()
    }

    #[test]
    fn rooms_show_state_members_and_checkpoint() {
        let (mut games, ticket, host) = host_and_guest();
        let mut out = Outbox::default();
        games.set_attributes(
            ticket.game_id,
            vec![(
                "GAME_CHECKPOINT".into(),
                "000000040000000BX_0000000_0000000_v3".into(),
            )],
            &mut out,
        );
        let rooms = games.rooms();
        assert_eq!(rooms.len(), 1);
        let room = &rooms[0];
        assert_eq!(room.id, ticket.game_id);
        assert_eq!(room.name, "room");
        assert_eq!(room.state, RoomState::PreGame);
        assert!(room.open_to_matchmaking);
        assert_eq!(room.capacity, 2);
        assert_eq!(
            room.checkpoint,
            Some(Checkpoint {
                chapter: 4,
                restore_point: 11,
                id: "X_0000000_0000000_v3".into(),
            })
        );
        let members: Vec<_> = room
            .members
            .iter()
            .map(|m| (m.player_id, m.name.as_str(), m.connected, m.joined_by))
            .collect();
        assert_eq!(
            members,
            [
                (host, "host", true, SetupReason::Create),
                (ticket.player_id, "guest", false, SetupReason::Join),
            ]
        );
    }

    #[test]
    fn rooms_without_checkpoint_have_none() {
        let (games, _, _) = host_and_guest();
        assert_eq!(games.rooms()[0].checkpoint, None);
    }

    #[test]
    fn join_still_connecting_expires() {
        let (mut games, ticket, _) = host_and_guest();
        let mut out = Outbox::default();
        assert!(games.expire_join(&ticket, &mut out));
        assert!(games.games_of(ticket.player_id).is_empty());
        assert!(games.contains(ticket.game_id));
        assert_eq!(commands(&out), [gm::PLAYER_REMOVED, gm::PLAYER_REMOVED]);
        let removed = &out.0[0].1.contents;
        let reason: u8 = TdfDeserializer::new(removed).tag(b"REAS").unwrap();
        assert_eq!(reason, REMOVE_REASON_JOIN_TIMEOUT);
    }

    #[test]
    fn completed_join_does_not_expire() {
        let (mut games, ticket, host) = host_and_guest();
        let mut out = Outbox::default();
        let link = MeshLink {
            player_id: ticket.player_id,
            status: LINK_CONNECTED,
        };
        games.update_mesh(ticket.game_id, host, &[link], &mut out);
        assert!(!games.expire_join(&ticket, &mut out));
        assert_eq!(games.games_of(ticket.player_id), [ticket.game_id]);
    }

    /// Returns the component and command of each frame `out` holds for player
    /// `player_id`'s connection, in order.
    fn received(games: &Games, out: &Outbox, player_id: u32) -> Vec<(u16, u16)> {
        let tx = &games.users[&player_id].tx;
        out.0
            .iter()
            .filter(|(to, _)| to.same_channel(tx))
            .map(|(_, f)| (f.header.component, f.header.command))
            .collect()
    }

    #[test]
    fn create_sends_game_setup_then_session_update() {
        let mut games = Games::default();
        let host = log_in(&mut games, "host");
        let mut out = Outbox::default();
        games.create(request("v1"), host, &mut out).unwrap();
        assert_eq!(
            received(&games, &out, host),
            [
                (gm::COMPONENT, gm::GAME_SETUP),
                (us::COMPONENT, us::USER_SESSION_EXTENDED_DATA_UPDATE),
            ]
        );
    }

    #[test]
    fn join_introduces_both_sides_in_order() {
        let mut games = Games::default();
        let host = log_in(&mut games, "host");
        let guest = log_in(&mut games, "guest");
        let mut setup = Outbox::default();
        let id = games.create(request("v1"), host, &mut setup).unwrap();
        let mut out = Outbox::default();
        games
            .join(
                id,
                guest,
                SLOT_PUBLIC_PARTICIPANT,
                SetupReason::Join,
                &mut out,
            )
            .unwrap();
        assert_eq!(
            received(&games, &out, host),
            [
                (us::COMPONENT, us::USER_ADDED),
                (us::COMPONENT, us::USER_UPDATED),
                (gm::COMPONENT, gm::PLAYER_JOINING),
            ]
        );
        assert_eq!(
            received(&games, &out, guest),
            [
                (us::COMPONENT, us::USER_ADDED),
                (us::COMPONENT, us::USER_UPDATED),
                (gm::COMPONENT, gm::GAME_SETUP),
                (us::COMPONENT, us::USER_SESSION_EXTENDED_DATA_UPDATE),
            ]
        );
    }

    #[test]
    fn host_leaving_removes_the_game_for_the_guest() {
        let (mut games, ticket, host) = host_and_guest();
        let mut out = Outbox::default();
        assert!(games.remove_player(ticket.game_id, host, 6, &mut out));
        assert!(!games.contains(ticket.game_id));
        assert_eq!(
            received(&games, &out, ticket.player_id),
            [
                (gm::COMPONENT, gm::PLAYER_REMOVED),
                (gm::COMPONENT, gm::GAME_REMOVED),
                (us::COMPONENT, us::USER_SESSION_EXTENDED_DATA_UPDATE),
            ]
        );
        let (_, removed) = out
            .0
            .iter()
            .find(|(_, f)| f.header.command == gm::GAME_REMOVED)
            .unwrap();
        let reason: u8 = TdfDeserializer::new(&removed.contents)
            .tag(b"REAS")
            .unwrap();
        assert_eq!(reason, DESTROY_REASON_HOST_LEAVING);
    }

    #[test]
    fn game_setup_carries_ids_and_eas_version_hash() {
        let mut games = Games::default();
        let host = log_in(&mut games, "host");
        let mut out = Outbox::default();
        let (version, hash) = KNOWN_VERSION_HASHES[0];
        let id = games.create(request(version), host, &mut out).unwrap();
        let setup = &out.0[0].1.contents;
        let sent_hash: u64 = TdfDeserializer::new(setup)
            .group(b"GAME", |r| r.tag(b"GPVH"))
            .unwrap();
        assert_eq!(sent_hash, hash);
        let gid: u32 = TdfDeserializer::new(setup)
            .group(b"GAME", |r| r.tag(b"GID"))
            .unwrap();
        // Fields after `HNET` are out of reach: the tdf crate cannot skip the
        // union elements of that list, which the game itself reads.
        let admins: Vec<u32> = TdfDeserializer::new(setup)
            .group(b"GAME", |r| r.tag(b"ADMN"))
            .unwrap();
        assert_eq!((gid, admins), (id, vec![host]));
    }

    #[test]
    fn replay_starts_the_round_for_every_member() {
        let (mut games, ticket, host) = host_and_guest();
        let mut out = Outbox::default();
        assert_eq!(games.replay(ticket.game_id, &mut out), Replay::Started);
        for player_id in [host, ticket.player_id] {
            assert_eq!(
                received(&games, &out, player_id),
                [
                    (gm::COMPONENT, gm::GAME_STATE_CHANGE),
                    (gm::COMPONENT, gm::GAME_REPORTING_ID_CHANGE),
                ]
            );
        }
    }

    /// Game state after a round has ended (`POST_GAME`).
    const STATE_POST_GAME: u8 = 0x4;

    /// Notifications that start a round.
    const ROUND_START: [(u16, u16); 2] = [
        (gm::COMPONENT, gm::GAME_STATE_CHANGE),
        (gm::COMPONENT, gm::GAME_REPORTING_ID_CHANGE),
    ];

    /// Returns [`host_and_guest`] with the guest's join completed and the game in
    /// `POST_GAME`, and the id of the round just finished.
    fn finished_round() -> (Games, JoinTicket, u32, u64) {
        let (mut games, ticket, host) = host_and_guest();
        let mut out = Outbox::default();
        let link = MeshLink {
            player_id: ticket.player_id,
            status: LINK_CONNECTED,
        };
        games.update_mesh(ticket.game_id, host, &[link], &mut out);
        games.advance_state(ticket.game_id, STATE_POST_GAME, &mut out);
        let round = games.games[&ticket.game_id].reporting_id;
        (games, ticket, host, round)
    }

    /// Replays `game_id` and returns the round it holds.
    fn hold(games: &mut Games, game_id: u32) -> HeldRound {
        let mut out = Outbox::default();
        let Replay::Held(held) = games.replay(game_id, &mut out) else {
            panic!("the round is not held");
        };
        assert!(out.0.is_empty());
        held
    }

    #[test]
    fn held_round_starts_with_the_guest_report() {
        let (mut games, ticket, host, round) = finished_round();
        hold(&mut games, ticket.game_id);

        let mut out = Outbox::default();
        assert_eq!(games.report_round(host, round, &mut out), None);
        assert!(out.0.is_empty());

        let started = games.report_round(ticket.player_id, round, &mut out);
        assert_eq!(started, Some(ticket.game_id));
        for player_id in [host, ticket.player_id] {
            assert_eq!(received(&games, &out, player_id), ROUND_START);
        }
    }

    #[test]
    fn guest_report_ahead_of_the_replay_counts() {
        let (mut games, ticket, _, round) = finished_round();
        let mut out = Outbox::default();
        assert_eq!(games.report_round(ticket.player_id, round, &mut out), None);
        assert!(out.0.is_empty());
        assert_eq!(games.replay(ticket.game_id, &mut out), Replay::Started);
    }

    #[test]
    fn report_on_an_earlier_round_does_not_start_the_next() {
        let (mut games, ticket, _, first) = finished_round();
        let mut out = Outbox::default();
        games.report_round(ticket.player_id, first, &mut out);
        games.replay(ticket.game_id, &mut out);
        games.advance_state(ticket.game_id, STATE_POST_GAME, &mut out);

        hold(&mut games, ticket.game_id);
        let mut out = Outbox::default();
        assert_eq!(games.report_round(ticket.player_id, first, &mut out), None);
        assert!(out.0.is_empty());
    }

    #[test]
    fn held_round_starts_when_the_awaited_guest_leaves() {
        let (mut games, ticket, host, _) = finished_round();
        hold(&mut games, ticket.game_id);
        let mut out = Outbox::default();
        games.leave_all(ticket.player_id, &mut out);
        let to_host = received(&games, &out, host);
        assert_eq!(to_host[0], (gm::COMPONENT, gm::PLAYER_REMOVED));
        assert_eq!(to_host[1..], ROUND_START);
    }

    #[test]
    fn held_round_expires_once() {
        let (mut games, ticket, host, _) = finished_round();
        let held = hold(&mut games, ticket.game_id);
        let mut out = Outbox::default();
        assert!(games.expire_hold(&held, &mut out));
        assert_eq!(received(&games, &out, host), ROUND_START);
        assert!(!games.expire_hold(&held, &mut out));
    }

    #[test]
    fn hold_does_not_expire_a_later_round() {
        let (mut games, ticket, _, round) = finished_round();
        let first = hold(&mut games, ticket.game_id);
        let mut out = Outbox::default();
        games.report_round(ticket.player_id, round, &mut out);
        games.advance_state(ticket.game_id, STATE_POST_GAME, &mut out);
        hold(&mut games, ticket.game_id);
        assert!(!games.expire_hold(&first, &mut out));
    }

    #[test]
    fn replay_of_an_unknown_game_changes_nothing() {
        let mut out = Outbox::default();
        assert_eq!(Games::default().replay(1, &mut out), Replay::UnknownGame);
        assert!(out.0.is_empty());
    }

    #[test]
    fn player_joining_a_replayed_game_gets_its_new_reporting_id() {
        let mut games = Games::default();
        let host = log_in(&mut games, "host");
        let guest = log_in(&mut games, "guest");
        let mut out = Outbox::default();
        let id = games.create(request("v1"), host, &mut out).unwrap();
        games.replay(id, &mut out);
        let announced: Option<u64> = out
            .0
            .iter()
            .find(|(_, f)| f.header.command == gm::GAME_REPORTING_ID_CHANGE)
            .map(|(_, f)| TdfDeserializer::new(&f.contents).tag(b"GRID").unwrap());

        let mut joined = Outbox::default();
        games
            .join(
                id,
                guest,
                SLOT_PUBLIC_PARTICIPANT,
                SetupReason::Join,
                &mut joined,
            )
            .unwrap();
        let (_, setup) = joined
            .0
            .iter()
            .find(|(_, f)| {
                (f.header.component, f.header.command) == (gm::COMPONENT, gm::GAME_SETUP)
            })
            .unwrap();
        let reporting_id: u64 = TdfDeserializer::new(&setup.contents)
            .group(b"GAME", |r| r.tag(b"GSID"))
            .unwrap();
        assert_eq!(Some(reporting_id), announced);
    }

    #[test]
    fn attributes_stay_in_case_insensitive_order() {
        let mut attributes = vec![
            ("restorePointNumber".to_string(), "1".to_string()),
            ("GAME_CHECKPOINT".to_string(), "a".to_string()),
            ("chapterNumber".to_string(), "2".to_string()),
        ];
        sort_attributes(&mut attributes);
        merge_attributes(
            &mut attributes,
            &[
                ("ChapterNumber".to_string(), "3".to_string()),
                ("MAP_DISPLAY_NAME".to_string(), "m".to_string()),
            ],
        );
        let keys: Vec<&str> = attributes.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            [
                "chapterNumber",
                "GAME_CHECKPOINT",
                "MAP_DISPLAY_NAME",
                "restorePointNumber"
            ]
        );
        assert_eq!(attributes[0].1, "3");
    }

    #[test]
    fn mesh_report_from_outside_the_game_is_ignored() {
        let (mut games, ticket, host) = host_and_guest();
        let stranger = log_in(&mut games, "stranger");
        let mut out = Outbox::default();
        let link = MeshLink {
            player_id: host,
            status: LINK_CONNECTED,
        };
        games.update_mesh(ticket.game_id, stranger, &[link], &mut out);
        let down = MeshLink {
            player_id: ticket.player_id,
            status: LINK_DISCONNECTED,
        };
        games.update_mesh(ticket.game_id, stranger, &[down], &mut out);
        assert!(commands(&out).is_empty());
        assert_eq!(games.host_of(ticket.game_id), Some(host));
        assert!(games.expire_join(&ticket, &mut out));
    }

    #[test]
    fn matchmaking_skips_other_game_versions() {
        let mut games = Games::default();
        let host = log_in(&mut games, "host");
        let guest = log_in(&mut games, "guest");
        let mut out = Outbox::default();
        let id = games.create(request("v1"), host, &mut out).unwrap();
        games.advance_state(id, STATE_PRE_GAME, &mut out);
        assert_eq!(games.find_match(guest, Some("v2")), None);
        assert_eq!(games.find_match(guest, Some("v1")), Some(id));
        assert_eq!(games.find_match(guest, None), Some(id));
    }

    fn by_account(account_id: u64) -> UserIdentification {
        UserIdentification {
            account_id,
            blaze_id: 0,
            name: String::new(),
        }
    }

    #[test]
    fn unknown_account_binds_to_the_only_other_player() {
        let mut games = Games::default();
        let host = log_in(&mut games, "host");
        let guest = log_in(&mut games, "guest");
        let found = games
            .find_user(guest, LOOKUP_BY_ACCOUNT_ID, &by_account(1_000_000_000_001))
            .unwrap();
        assert_eq!((found.player_id, found.bound), (host, true));
        let again = games
            .find_user(guest, LOOKUP_BY_ACCOUNT_ID, &by_account(1_000_000_000_001))
            .unwrap();
        assert_eq!((again.player_id, again.bound), (host, false));
        assert_eq!(games.user_data(host).unwrap().account_id, 1_000_000_000_001);
        // The host's account is taken, so the host's own lookup of the guest binds the guest.
        let back = games
            .find_user(host, LOOKUP_BY_ACCOUNT_ID, &by_account(1_000_000_000_002))
            .unwrap();
        assert_eq!(back.player_id, guest);
    }

    #[test]
    fn account_bound_to_an_offline_player_binds_again() {
        let mut games = Games::default();
        let guest = log_in(&mut games, "guest");
        let host = log_in(&mut games, "host");
        let account = by_account(1_000_000_000_001);
        assert_eq!(
            games
                .find_user(guest, LOOKUP_BY_ACCOUNT_ID, &account)
                .unwrap()
                .player_id,
            host
        );
        let tx = games.users[&host].tx.clone();
        games.log_out(host, &tx);
        let host_again = log_in(&mut games, "host-2");
        let found = games
            .find_user(guest, LOOKUP_BY_ACCOUNT_ID, &account)
            .unwrap();
        assert_eq!((found.player_id, found.bound), (host_again, true));
    }

    #[test]
    fn unknown_account_with_two_candidates_is_not_found() {
        let mut games = Games::default();
        let requester = log_in(&mut games, "a");
        log_in(&mut games, "b");
        log_in(&mut games, "c");
        assert!(
            games
                .find_user(requester, LOOKUP_BY_ACCOUNT_ID, &by_account(7_000_000_000))
                .is_none()
        );
    }

    #[test]
    fn persona_name_ignores_ascii_case() {
        let mut games = Games::default();
        let requester = log_in(&mut games, "a");
        let host = log_in(&mut games, "Host");
        let identity = UserIdentification {
            account_id: 0,
            blaze_id: 0,
            name: "host".into(),
        };
        let found = games
            .find_user(requester, LOOKUP_BY_PERSONA_NAME, &identity)
            .unwrap();
        assert_eq!(found.player_id, host);
    }
}
