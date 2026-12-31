//! Background Steam SDR tunnel controller used by the GUI.
//!
//! Runs Steamworks lazily on a dedicated unelevated thread and delegates
//! elevated `ds3-blaze-cli.exe tun-bridge` launches to the caller's starter.

use crate::flow::{TunnelAction, TunnelFlow, TunnelInput, TunnelRole};
use crate::steam_api::{
    INVALID_CONNECTION, INVALID_LISTEN_SOCKET, RELAY_CURRENT, SteamApi, SteamFriend,
};
use crate::{MAGIC_READY, MAGIC_STOP, VIRTUAL_PORT, is_peer_packet};
use std::io;
use std::net::{Ipv4Addr, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// Handle to a running elevated `tun-bridge` child process.
pub trait BridgeProcess: Send + 'static {
    /// Returns `Some(exit_code)` if the child process has exited, or `None` while running.
    fn try_wait(&self) -> io::Result<Option<u32>>;
}

/// Callback that launches `ds3-blaze-cli.exe tun-bridge` elevated with the given arguments.
pub type BridgeStarter =
    Box<dyn Fn(Vec<String>) -> io::Result<Box<dyn BridgeProcess>> + Send + Sync + 'static>;

type SharedStarter = Arc<dyn Fn(Vec<String>) -> io::Result<Box<dyn BridgeProcess>> + Send + Sync>;

/// Availability state of Steamworks in the background worker.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SteamState {
    /// Not initialized yet (default at startup so VPN/LAN users never touch Steam).
    #[default]
    Idle,
    /// Currently initializing `steam_api64.dll` and Valve SDR.
    Starting,
    /// `steam_api64.dll` was not found beside the executable.
    MissingDll(String),
    /// Steamworks failed to initialize (e.g. Steam client is not running).
    Unavailable(String),
    /// Steamworks is initialized and active.
    Ready,
}

/// Thread-safe UI snapshot of the Steam tunnel worker.
#[derive(Clone, Debug, Default)]
pub struct SteamSnapshot {
    pub steam_state: SteamState,
    pub my_name: String,
    pub my_steam_id: u64,
    pub relay_ready: bool,
    pub friends: Vec<SteamFriend>,
    pub active_role: Option<TunnelRole>,
    pub adapter_ready: bool,
    pub connected: bool,
    pub peer_name: String,
    pub ping_ms: Option<i32>,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub status: String,
    pub error: Option<String>,
}

enum Command {
    InitSteam,
    RefreshFriends,
    Start { role: TunnelRole, peer_id: u64 },
    Stop,
    Shutdown,
}

/// Controller owned by the GUI to manage Steamworks and the SDR tunnel asynchronously.
pub struct SteamController {
    tx: mpsc::Sender<Command>,
    snapshot: Arc<Mutex<SteamSnapshot>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl SteamController {
    /// Spawns the idle background worker thread; Steamworks is not initialized
    /// until [`Self::init_steam`] is called.
    pub fn spawn(starter: BridgeStarter, on_update: impl Fn() + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        let snapshot = Arc::new(Mutex::new(SteamSnapshot::default()));
        let snap_worker = Arc::clone(&snapshot);
        let worker = std::thread::Builder::new()
            .name("steam-sdr".into())
            .spawn(move || worker_loop(rx, snap_worker, Arc::from(starter), on_update))
            .ok();

        Self {
            tx,
            snapshot,
            worker,
        }
    }

    /// Returns the latest UI snapshot.
    pub fn snapshot(&self) -> SteamSnapshot {
        self.snapshot.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// Initializes Steamworks and Valve SDR (can be retried if Steam was started later).
    pub fn init_steam(&self) {
        let _ = self.tx.send(Command::InitSteam);
    }

    /// Refreshes the Steam friends list.
    pub fn refresh_friends(&self) {
        let _ = self.tx.send(Command::RefreshFriends);
    }

    /// Starts the tunnel as host admitting only `peer_id`.
    pub fn start_host(&self, peer_id: u64) {
        let _ = self.tx.send(Command::Start {
            role: TunnelRole::Host,
            peer_id,
        });
    }

    /// Starts the tunnel as guest connecting to `peer_id`.
    pub fn start_guest(&self, peer_id: u64) {
        let _ = self.tx.send(Command::Start {
            role: TunnelRole::Guest,
            peer_id,
        });
    }

    /// Stops the active tunnel and its elevated Wintun bridge.
    pub fn stop(&self) {
        let _ = self.tx.send(Command::Stop);
    }
}

impl Drop for SteamController {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Shutdown);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

struct BridgeIo {
    socket: UdpSocket,
    bridge_connected: bool,
    error_file: PathBuf,
    process: Option<Box<dyn BridgeProcess>>,
    spawn_rx: Option<mpsc::Receiver<io::Result<Box<dyn BridgeProcess>>>>,
}

impl BridgeIo {
    fn send_stop(&self) {
        if self.bridge_connected {
            let _ = self.socket.send(MAGIC_STOP);
        }
    }

    fn read_error_file(&self) -> Option<String> {
        std::fs::read_to_string(&self.error_file)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
}

impl Drop for BridgeIo {
    fn drop(&mut self) {
        self.send_stop();
        let _ = std::fs::remove_file(&self.error_file);
    }
}

struct IoState {
    listen_sock: u32,
    bridge: Option<BridgeIo>,
    tx_bytes: u64,
    rx_bytes: u64,
    ping_ms: Option<i32>,
}

impl Default for IoState {
    fn default() -> Self {
        Self {
            listen_sock: INVALID_LISTEN_SOCKET,
            bridge: None,
            tx_bytes: 0,
            rx_bytes: 0,
            ping_ms: None,
        }
    }
}

fn worker_loop(
    rx: mpsc::Receiver<Command>,
    snapshot: Arc<Mutex<SteamSnapshot>>,
    starter: SharedStarter,
    on_update: impl Fn(),
) {
    let mut api: Option<SteamApi> = None;
    let mut flow = TunnelFlow::default();
    let mut io_state = IoState::default();
    let mut last_ui_tick = Instant::now();
    let mut buf = [0u8; 2048];

    loop {
        // When idle (no Steam API initialized), block on commands instead of spinning.
        if api.is_none() {
            match rx.recv() {
                Ok(Command::Shutdown) | Err(_) => return,
                Ok(Command::InitSteam) => {
                    try_init_steam(&mut api, &mut flow, &snapshot, &on_update);
                }
                Ok(_) => {}
            }
            continue;
        }

        let steam = api.as_ref().expect("checked above");
        let now = Instant::now();
        let mut ui_dirty = false;

        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                Command::Shutdown => {
                    let actions = flow.apply(TunnelInput::Stop, now);
                    run_actions(steam, &mut flow, &mut io_state, actions, &starter);
                    return;
                }
                Command::InitSteam => {}
                Command::RefreshFriends => {
                    let friends = steam.friends();
                    if let Ok(mut s) = snapshot.lock() {
                        s.friends = friends;
                    }
                    ui_dirty = true;
                }
                Command::Start { role, peer_id } => {
                    let peer_name = steam.friend_name(peer_id);
                    io_state.tx_bytes = 0;
                    io_state.rx_bytes = 0;
                    io_state.ping_ms = None;
                    let actions = flow.apply(
                        TunnelInput::Start {
                            role,
                            peer_id,
                            peer_name,
                        },
                        now,
                    );
                    // Push "approve UAC prompt" to the UI before spawning so it shows immediately.
                    sync_snapshot(&flow, &io_state, &snapshot);
                    on_update();
                    run_actions(steam, &mut flow, &mut io_state, actions, &starter);
                    ui_dirty = true;
                }
                Command::Stop => {
                    let actions = flow.apply(TunnelInput::Stop, now);
                    run_actions(steam, &mut flow, &mut io_state, actions, &starter);
                    ui_dirty = true;
                }
            }
        }

        // Poll async UAC / bridge spawn result without blocking the worker.
        if let Some(bridge) = &mut io_state.bridge {
            let spawn_done = bridge.spawn_rx.as_ref().and_then(|r| r.try_recv().ok());
            if let Some(res) = spawn_done {
                bridge.spawn_rx = None;
                match res {
                    Ok(proc_handle) => bridge.process = Some(proc_handle),
                    Err(err) => {
                        let actions =
                            flow.apply(TunnelInput::BridgeSpawnFailed(err.to_string()), now);
                        run_actions(steam, &mut flow, &mut io_state, actions, &starter);
                        ui_dirty = true;
                    }
                }
            }
        }

        // Check whether the elevated bridge process exited unexpectedly.
        if let Some(bridge) = &io_state.bridge
            && let Some(proc_handle) = &bridge.process
            && let Ok(Some(code)) = proc_handle.try_wait()
        {
            let reason = bridge
                .read_error_file()
                .or_else(|| Some(format!("Wintun bridge exited unexpectedly (code {code})")));
            let actions = flow.apply(TunnelInput::BridgeExited(reason), now);
            run_actions(steam, &mut flow, &mut io_state, actions, &starter);
            ui_dirty = true;
        }

        // Pump Steam callbacks.
        for event in steam.poll_events() {
            let remote_name = steam.friend_name(event.remote_steam_id);
            let actions = flow.apply(TunnelInput::SteamEvent { event, remote_name }, now);
            run_actions(steam, &mut flow, &mut io_state, actions, &starter);
            ui_dirty = true;
        }

        // Periodic state machine tick (startup timeout, guest reconnect).
        let tick_actions = flow.apply(TunnelInput::Tick, now);
        if !tick_actions.is_empty() {
            run_actions(steam, &mut flow, &mut io_state, tick_actions, &starter);
            ui_dirty = true;
        }

        // Pump data plane if a tunnel is active.
        let mut did_work = false;
        if let Some(role) = flow.role {
            let own_ip = role.own_ip();
            let remote_ip = role.peer_ip();

            // Localhost UDP (Wintun -> Steam).
            if let Some(bridge) = &mut io_state.bridge {
                let mut became_ready = false;
                for _ in 0..64 {
                    match bridge.socket.recv_from(&mut buf) {
                        Ok((n, src)) => {
                            did_work = true;
                            if !bridge.bridge_connected {
                                if n == MAGIC_READY.len() && &buf[..n] == MAGIC_READY {
                                    // Lock the UDP socket to the bridge's exact port so no
                                    // other local process can inject packets or `RDY!`.
                                    if bridge.socket.connect(src).is_ok() {
                                        bridge.bridge_connected = true;
                                        became_ready = true;
                                    }
                                }
                                continue;
                            }
                            if flow.conn != INVALID_CONNECTION
                                && is_peer_packet(&buf[..n], remote_ip, own_ip)
                                && steam.send_unreliable(flow.conn, &buf[..n])
                            {
                                io_state.tx_bytes += n as u64;
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(_) => break,
                    }
                }
                if became_ready {
                    let actions = flow.apply(TunnelInput::BridgeReady, now);
                    run_actions(steam, &mut flow, &mut io_state, actions, &starter);
                    ui_dirty = true;
                }
            }

            // Steam -> Localhost UDP (Wintun), strictly validating every incoming packet.
            if flow.conn != INVALID_CONNECTION
                && let Some(bridge) = &io_state.bridge
                && bridge.bridge_connected
            {
                let mut rx_added = 0u64;
                let count = steam.receive_packets(flow.conn, |pkt| {
                    if is_peer_packet(pkt, own_ip, remote_ip) && bridge.socket.send(pkt).is_ok() {
                        rx_added += pkt.len() as u64;
                    }
                });
                if count > 0 {
                    did_work = true;
                    io_state.rx_bytes += rx_added;
                }
            }
        }

        // Periodic UI refresh (relay status, ping, byte counters).
        if last_ui_tick.elapsed() >= Duration::from_millis(500) {
            last_ui_tick = Instant::now();
            let relay_ready = steam.relay_status() == RELAY_CURRENT;
            if relay_ready != flow.relay_ready {
                let actions = flow.apply(TunnelInput::RelayChanged(relay_ready), now);
                run_actions(steam, &mut flow, &mut io_state, actions, &starter);
                ui_dirty = true;
            }
            if flow.connected {
                io_state.ping_ms = steam.ping_ms(flow.conn);
                ui_dirty = true;
            }
        }

        if ui_dirty {
            sync_snapshot(&flow, &io_state, &snapshot);
            on_update();
        }

        if flow.role.is_some() {
            if !did_work {
                std::thread::sleep(Duration::from_millis(1));
            }
        } else {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn try_init_steam(
    api: &mut Option<SteamApi>,
    flow: &mut TunnelFlow,
    snapshot: &Arc<Mutex<SteamSnapshot>>,
    on_update: &impl Fn(),
) {
    if let Ok(mut s) = snapshot.lock() {
        s.steam_state = SteamState::Starting;
        s.error = None;
        s.status = "Connecting to Steam...".into();
    }
    on_update();

    match SteamApi::init() {
        Ok(steam) => {
            steam.init_relay_network_access();
            let my_name = steam.my_name();
            let my_id = steam.my_steam_id();
            let friends = steam.friends();
            *flow = TunnelFlow::default();
            if let Ok(mut s) = snapshot.lock() {
                s.steam_state = SteamState::Ready;
                s.my_name = my_name;
                s.my_steam_id = my_id;
                s.friends = friends;
                s.status = flow.status.clone();
                s.error = None;
            }
            *api = Some(steam);
        }
        Err(err) => {
            if let Ok(mut s) = snapshot.lock() {
                s.steam_state = if err.kind() == io::ErrorKind::NotFound {
                    SteamState::MissingDll(err.to_string())
                } else {
                    SteamState::Unavailable(err.to_string())
                };
                s.status = err.to_string();
            }
        }
    }
    on_update();
}

fn run_actions(
    steam: &SteamApi,
    flow: &mut TunnelFlow,
    io_state: &mut IoState,
    actions: Vec<TunnelAction>,
    starter: &SharedStarter,
) {
    for action in actions {
        match action {
            TunnelAction::SpawnBridge(ip) => {
                io_state.bridge = None;
                match spawn_bridge_io(ip, Arc::clone(starter)) {
                    Ok(bridge) => io_state.bridge = Some(bridge),
                    Err(err) => {
                        let follow = flow.apply(
                            TunnelInput::BridgeSpawnFailed(err.to_string()),
                            Instant::now(),
                        );
                        run_actions(steam, flow, io_state, follow, starter);
                    }
                }
            }
            TunnelAction::StopBridge => {
                io_state.bridge = None;
            }
            TunnelAction::StartListen => {
                steam.close_listen_socket(io_state.listen_sock);
                io_state.listen_sock = steam.create_listen_socket_p2p(VIRTUAL_PORT);
                if io_state.listen_sock == INVALID_LISTEN_SOCKET {
                    let follow = flow.apply(
                        TunnelInput::BridgeSpawnFailed("CreateListenSocketP2P failed".into()),
                        Instant::now(),
                    );
                    run_actions(steam, flow, io_state, follow, starter);
                }
            }
            TunnelAction::ConnectP2P(peer_id) => {
                let conn = steam.connect_p2p(peer_id, VIRTUAL_PORT);
                flow.set_connection(conn);
            }
            TunnelAction::AcceptConnection(conn) => {
                steam.accept_connection(conn);
            }
            TunnelAction::CloseConnection(conn) => {
                steam.close_connection(conn);
            }
            TunnelAction::CloseListenSocket => {
                steam.close_listen_socket(io_state.listen_sock);
                io_state.listen_sock = INVALID_LISTEN_SOCKET;
            }
        }
    }
}

fn spawn_bridge_io(ip: Ipv4Addr, starter: SharedStarter) -> io::Result<BridgeIo> {
    let socket = UdpSocket::bind("127.0.0.1:0")?;
    socket.set_nonblocking(true)?;
    let local_port = socket.local_addr()?.port();

    let error_file = std::env::temp_dir().join(format!(
        "ds3-blaze-tun-bridge-{}-{local_port}.err",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&error_file);

    let args = vec![
        "tun-bridge".into(),
        "--ip".into(),
        ip.to_string(),
        "--peer-port".into(),
        local_port.to_string(),
        "--parent-pid".into(),
        std::process::id().to_string(),
        "--error-file".into(),
        error_file.display().to_string(),
    ];

    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("tun-bridge-uac".into())
        .spawn(move || {
            let _ = tx.send(starter(args));
        })?;

    Ok(BridgeIo {
        socket,
        bridge_connected: false,
        error_file,
        process: None,
        spawn_rx: Some(rx),
    })
}

fn sync_snapshot(flow: &TunnelFlow, io_state: &IoState, snapshot: &Arc<Mutex<SteamSnapshot>>) {
    if let Ok(mut s) = snapshot.lock() {
        s.relay_ready = flow.relay_ready;
        s.active_role = flow.role;
        s.adapter_ready = flow.adapter_ready;
        s.connected = flow.connected;
        s.peer_name = flow.peer_name.clone();
        s.ping_ms = io_state.ping_ms;
        s.tx_bytes = io_state.tx_bytes;
        s.rx_bytes = io_state.rx_bytes;
        s.status = flow.status.clone();
        s.error = flow.error.clone();
    }
}
