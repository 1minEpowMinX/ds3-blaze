//! Background Steam SDR tunnel controller used by the GUI.
//!
//! Runs Steamworks on a dedicated thread (unelevated) and spawns
//! `ds3-blaze-cli.exe tun-bridge` elevated only for the Wintun adapter.

use crate::steam_api::{
    CONN_STATE_CLOSED_BY_PEER, CONN_STATE_CONNECTED, CONN_STATE_CONNECTING,
    CONN_STATE_PROBLEM_LOCALLY, INVALID_CONNECTION, INVALID_LISTEN_SOCKET, RELAY_CURRENT, SteamApi,
    SteamFriend,
};
use crate::wintun::{MAGIC_READY, MAGIC_STOP};
use crate::{GUEST_IP, HOST_IP, VIRTUAL_PORT};
use std::ffi::OsStr;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, GetLastError};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TunnelRole {
    Host,
    Guest,
}

#[derive(Clone, Debug, Default)]
pub struct SteamSnapshot {
    pub steam_available: bool,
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
    RefreshFriends,
    StartHost { cli_exe: PathBuf },
    StartGuest { cli_exe: PathBuf, peer_id: u64 },
    Stop,
    Shutdown,
}

pub struct SteamController {
    tx: mpsc::Sender<Command>,
    snapshot: Arc<Mutex<SteamSnapshot>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl SteamController {
    /// Starts the Steam background worker thread; `on_update` wakes the GUI.
    pub fn spawn(on_update: impl Fn() + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        let snapshot = Arc::new(Mutex::new(SteamSnapshot {
            status: "Connecting to Steam...".into(),
            ..Default::default()
        }));
        let snap_worker = Arc::clone(&snapshot);
        let worker = std::thread::Builder::new()
            .name("steam-sdr".into())
            .spawn(move || worker_loop(rx, snap_worker, on_update))
            .ok();

        Self {
            tx,
            snapshot,
            worker,
        }
    }

    pub fn snapshot(&self) -> SteamSnapshot {
        self.snapshot.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn refresh_friends(&self) {
        let _ = self.tx.send(Command::RefreshFriends);
    }

    pub fn start_host(&self, cli_exe: PathBuf) {
        let _ = self.tx.send(Command::StartHost { cli_exe });
    }

    pub fn start_guest(&self, cli_exe: PathBuf, peer_id: u64) {
        let _ = self.tx.send(Command::StartGuest { cli_exe, peer_id });
    }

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

struct ActiveTunnel {
    role: TunnelRole,
    target_peer: Option<u64>,
    socket: UdpSocket,
    bridge_addr: Option<SocketAddr>,
    listen_sock: u32,
    conn: u32,
    last_reconnect: Instant,
    started_at: Instant,
}

fn worker_loop(
    rx: mpsc::Receiver<Command>,
    snapshot: Arc<Mutex<SteamSnapshot>>,
    on_update: impl Fn(),
) {
    let api = match SteamApi::init() {
        Ok(api) => api,
        Err(err) => {
            if let Ok(mut s) = snapshot.lock() {
                s.steam_available = false;
                s.status = format!("Steam unavailable ({err})");
            }
            on_update();
            // Drain commands until shutdown.
            while let Ok(cmd) = rx.recv() {
                if matches!(cmd, Command::Shutdown) {
                    break;
                }
            }
            return;
        }
    };

    api.init_relay_network_access();
    {
        if let Ok(mut s) = snapshot.lock() {
            s.steam_available = true;
            s.my_name = api.my_name();
            s.my_steam_id = api.my_steam_id();
            s.friends = api.friends();
            s.status = "Connecting to Valve SDR...".into();
        }
        on_update();
    }

    let mut active: Option<ActiveTunnel> = None;
    let mut last_ui_tick = Instant::now();
    let mut buf = [0u8; 2048];

    loop {
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                Command::Shutdown => {
                    stop_active(&api, &mut active, &snapshot);
                    return;
                }
                Command::Stop => {
                    stop_active(&api, &mut active, &snapshot);
                    on_update();
                }
                Command::RefreshFriends => {
                    let friends = api.friends();
                    if let Ok(mut s) = snapshot.lock() {
                        s.friends = friends;
                    }
                    on_update();
                }
                Command::StartHost { cli_exe } => {
                    stop_active(&api, &mut active, &snapshot);
                    match start_tunnel(&api, TunnelRole::Host, None, &cli_exe) {
                        Ok(tun) => {
                            active = Some(tun);
                            if let Ok(mut s) = snapshot.lock() {
                                s.active_role = Some(TunnelRole::Host);
                                s.adapter_ready = false;
                                s.connected = false;
                                s.error = None;
                                s.tx_bytes = 0;
                                s.rx_bytes = 0;
                                s.status = "Starting Wintun adapter (approve UAC prompt)...".into();
                            }
                        }
                        Err(err) => {
                            if let Ok(mut s) = snapshot.lock() {
                                s.error = Some(err.to_string());
                            }
                        }
                    }
                    on_update();
                }
                Command::StartGuest { cli_exe, peer_id } => {
                    stop_active(&api, &mut active, &snapshot);
                    match start_tunnel(&api, TunnelRole::Guest, Some(peer_id), &cli_exe) {
                        Ok(tun) => {
                            active = Some(tun);
                            if let Ok(mut s) = snapshot.lock() {
                                s.active_role = Some(TunnelRole::Guest);
                                s.adapter_ready = false;
                                s.connected = false;
                                s.error = None;
                                s.tx_bytes = 0;
                                s.rx_bytes = 0;
                                s.status = "Starting Wintun adapter (approve UAC prompt)...".into();
                            }
                        }
                        Err(err) => {
                            if let Ok(mut s) = snapshot.lock() {
                                s.error = Some(err.to_string());
                            }
                        }
                    }
                    on_update();
                }
            }
        }

        // Poll Steam callbacks.
        let events = api.poll_events();
        let relay_ready = api.relay_status() == RELAY_CURRENT;

        if let Some(tun) = &mut active {
            // Handle Steam P2P connection events.
            for ev in events {
                if tun.role == TunnelRole::Host && ev.state == CONN_STATE_CONNECTING {
                    if api.has_friend(ev.remote_steam_id) {
                        if tun.conn != INVALID_CONNECTION && tun.conn != ev.conn {
                            api.close_connection(tun.conn);
                        }
                        tun.conn = ev.conn;
                        api.accept_connection(ev.conn);
                        if let Ok(mut s) = snapshot.lock() {
                            s.status = format!(
                                "Incoming connection from {}...",
                                api.friend_name(ev.remote_steam_id)
                            );
                        }
                        on_update();
                    } else {
                        api.close_connection(ev.conn);
                    }
                    continue;
                }

                if ev.conn != tun.conn {
                    continue;
                }

                match ev.state {
                    CONN_STATE_CONNECTED => {
                        let name = api.friend_name(ev.remote_steam_id);
                        if let Ok(mut s) = snapshot.lock() {
                            s.connected = true;
                            s.peer_name = name.clone();
                            s.status = format!("Connected to {name}");
                        }
                        on_update();
                    }
                    CONN_STATE_CLOSED_BY_PEER | CONN_STATE_PROBLEM_LOCALLY => {
                        api.close_connection(tun.conn);
                        tun.conn = INVALID_CONNECTION;
                        if let Ok(mut s) = snapshot.lock() {
                            s.connected = false;
                            s.ping_ms = None;
                            s.peer_name.clear();
                            s.status = match tun.role {
                                TunnelRole::Host => "Friend disconnected. Waiting...".into(),
                                TunnelRole::Guest => "Disconnected. Reconnecting...".into(),
                            };
                        }
                        on_update();
                    }
                    _ => {}
                }
            }

            // Guest auto-reconnect.
            if tun.role == TunnelRole::Guest
                && tun.conn == INVALID_CONNECTION
                && tun.last_reconnect.elapsed() > Duration::from_secs(3)
                && let Some(peer_id) = tun.target_peer
            {
                tun.last_reconnect = Instant::now();
                tun.conn = api.connect_p2p(peer_id, VIRTUAL_PORT);
            }

            // Pump localhost UDP (Wintun -> Steam).
            let mut did_work = false;
            for _ in 0..64 {
                match tun.socket.recv_from(&mut buf) {
                    Ok((n, src)) => {
                        did_work = true;
                        if n == MAGIC_READY.len() && &buf[..n] == MAGIC_READY {
                            tun.bridge_addr = Some(src);
                            if let Ok(mut s) = snapshot.lock() {
                                s.adapter_ready = true;
                                if !s.connected {
                                    s.status = match tun.role {
                                        TunnelRole::Host => {
                                            format!("Waiting for friend ({HOST_IP})...")
                                        }
                                        TunnelRole::Guest => format!(
                                            "Connecting to {} ({GUEST_IP})...",
                                            tun.target_peer
                                                .map(|id| api.friend_name(id))
                                                .unwrap_or_default()
                                        ),
                                    };
                                }
                            }
                            on_update();
                            continue;
                        }
                        if tun.conn != INVALID_CONNECTION
                            && api.send_unreliable(tun.conn, &buf[..n])
                            && let Ok(mut s) = snapshot.lock()
                        {
                            s.tx_bytes += n as u64;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }

            // Pump Steam -> Wintun (localhost UDP).
            if tun.conn != INVALID_CONNECTION {
                let mut rx_added = 0u64;
                let bridge_addr = tun.bridge_addr;
                let count = api.receive_packets(tun.conn, |pkt| {
                    if let Some(addr) = bridge_addr
                        && tun.socket.send_to(pkt, addr).is_ok()
                    {
                        rx_added += pkt.len() as u64;
                    }
                });
                if count > 0 {
                    did_work = true;
                    if let Ok(mut s) = snapshot.lock() {
                        s.rx_bytes += rx_added;
                    }
                }
            }

            // Timeout waiting for Wintun bridge startup.
            if tun.bridge_addr.is_none() && tun.started_at.elapsed() > Duration::from_secs(20) {
                stop_active(&api, &mut active, &snapshot);
                if let Ok(mut s) = snapshot.lock() {
                    s.error = Some("Wintun adapter did not start in time (UAC cancelled or wintun.dll missing)".into());
                }
                on_update();
            }

            if !did_work {
                std::thread::sleep(Duration::from_millis(1));
            }
        } else {
            std::thread::sleep(Duration::from_millis(50));
        }

        // Periodic UI refresh (relay status & ping).
        if last_ui_tick.elapsed() >= Duration::from_millis(500) {
            last_ui_tick = Instant::now();
            let mut changed = false;
            if let Ok(mut s) = snapshot.lock() {
                if s.relay_ready != relay_ready {
                    s.relay_ready = relay_ready;
                    if relay_ready && s.active_role.is_none() {
                        s.status = "Valve SDR ready".into();
                    }
                    changed = true;
                }
                if let Some(tun) = &active
                    && s.connected
                {
                    s.ping_ms = api.ping_ms(tun.conn);
                    changed = true; // update ping & TX/RX counters
                }
            }
            if changed {
                on_update();
            }
        }
    }
}

fn start_tunnel(
    api: &SteamApi,
    role: TunnelRole,
    target_peer: Option<u64>,
    cli_exe: &Path,
) -> io::Result<ActiveTunnel> {
    let socket = UdpSocket::bind("127.0.0.1:0")?;
    socket.set_nonblocking(true)?;
    let local_port = socket.local_addr()?.port();

    let ip = match role {
        TunnelRole::Host => HOST_IP,
        TunnelRole::Guest => GUEST_IP,
    };
    spawn_elevated_bridge(cli_exe, ip, local_port)?;

    let (listen_sock, conn) = match role {
        TunnelRole::Host => {
            let sock = api.create_listen_socket_p2p(VIRTUAL_PORT);
            if sock == INVALID_LISTEN_SOCKET {
                return Err(io::Error::other("CreateListenSocketP2P failed"));
            }
            (sock, INVALID_CONNECTION)
        }
        TunnelRole::Guest => {
            let peer_id = target_peer.ok_or_else(|| io::Error::other("missing peer SteamID"))?;
            let conn = api.connect_p2p(peer_id, VIRTUAL_PORT);
            (INVALID_LISTEN_SOCKET, conn)
        }
    };

    Ok(ActiveTunnel {
        role,
        target_peer,
        socket,
        bridge_addr: None,
        listen_sock,
        conn,
        last_reconnect: Instant::now(),
        started_at: Instant::now(),
    })
}

fn stop_active(
    api: &SteamApi,
    active: &mut Option<ActiveTunnel>,
    snapshot: &Arc<Mutex<SteamSnapshot>>,
) {
    if let Some(tun) = active.take() {
        if let Some(addr) = tun.bridge_addr {
            let _ = tun.socket.send_to(MAGIC_STOP, addr);
        }
        api.close_connection(tun.conn);
        api.close_listen_socket(tun.listen_sock);
    }
    if let Ok(mut s) = snapshot.lock() {
        s.active_role = None;
        s.adapter_ready = false;
        s.connected = false;
        s.peer_name.clear();
        s.ping_ms = None;
        if s.relay_ready {
            s.status = "Valve SDR ready".into();
        }
    }
}

fn spawn_elevated_bridge(cli_exe: &Path, ip: Ipv4Addr, peer_port: u16) -> io::Result<()> {
    let verb = wide("runas");
    let file = wide(&cli_exe.display().to_string());
    let params = wide(&format!(
        "tun-bridge --ip {ip} --peer-port {peer_port} --parent-pid {}",
        std::process::id()
    ));

    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
        hwnd: std::ptr::null_mut(),
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: params.as_ptr(),
        lpDirectory: std::ptr::null(),
        nShow: SW_HIDE,
        hInstApp: std::ptr::null_mut(),
        lpIDList: std::ptr::null_mut(),
        lpClass: std::ptr::null(),
        hkeyClass: std::ptr::null_mut(),
        dwHotKey: 0,
        Anonymous: unsafe { std::mem::zeroed() },
        hProcess: std::ptr::null_mut(),
    };

    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        let code = unsafe { GetLastError() };
        if code == ERROR_CANCELLED {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Administrator permission was cancelled",
            ));
        }
        return Err(io::Error::from_raw_os_error(code as i32));
    }

    if !info.hProcess.is_null() {
        unsafe { CloseHandle(info.hProcess) };
    }
    Ok(())
}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}
