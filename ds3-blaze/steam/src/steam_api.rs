//! Dynamic FFI bindings to Valve's `steam_api64.dll` Flat C API (SDK 1.50+).
//!
//! Loading `steam_api64.dll` dynamically avoids any C++/bindgen build dependency
//! and lets `ds3-blaze` run normally in VPN/LAN mode when Steam or the DLL is absent.

use crate::win32::{beside_exe, load_any_sym, load_sym, wide};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::io;
use std::mem::{offset_of, size_of};
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;

/// Dead Space 3 Steam AppID (used to highlight friends currently in-game).
pub const DS3_APP_ID: u32 = 1238060;

/// Steamworks SDK public AppID (Spacewar) used for the SDR transport so Steam
/// does not treat Dead Space 3 (`1238060`) as already running when launching the game.
pub const TUNNEL_APP_ID: u32 = 480;

/// Invalid Steam listen socket handle.
pub const INVALID_LISTEN_SOCKET: u32 = 0;

/// Invalid Steam connection handle.
pub const INVALID_CONNECTION: u32 = 0;

/// `k_nSteamNetworkingSend_UnreliableNoDelay` (`Unreliable (0) | NoNagle (1) | NoDelay (4)`).
pub const SEND_UNRELIABLE_NO_DELAY: i32 = 1 | 4;

/// `k_ESteamNetworkingAvailability_Current`.
pub const RELAY_CURRENT: i32 = 100;

/// `SteamNetConnectionStatusChangedCallback_t::k_iCallback`.
const CALLBACK_CONNECTION_STATUS_CHANGED: i32 = 1221;

/// `EFriendFlags::k_EFriendFlagImmediate`.
const FRIEND_FLAG_IMMEDIATE: i32 = 0x04;

/// `ESteamNetworkingConnectionState` values.
pub const CONN_STATE_CONNECTING: i32 = 1;
pub const CONN_STATE_CONNECTED: i32 = 3;
pub const CONN_STATE_CLOSED_BY_PEER: i32 = 4;
pub const CONN_STATE_PROBLEM_LOCALLY: i32 = 5;

/// A Steam friend entry shown in the friend picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SteamFriend {
    pub steam_id: u64,
    pub name: String,
    pub online: bool,
    pub in_ds3: bool,
}

/// Connection state change delivered by Valve's manual callback dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectionEvent {
    pub conn: u32,
    pub remote_steam_id: u64,
    pub state: i32,
}

/// Windows x64 (`#pragma pack(8)`) layout of `SteamNetConnectionStatusChangedCallback_t`.
#[repr(C)]
struct StatusChanged {
    conn: u32,
    info: ConnectionInfo,
    old_state: i32,
}

/// Windows x64 (`#pragma pack(8)`) layout of `SteamNetConnectionInfo_t`.
#[repr(C)]
struct ConnectionInfo {
    identity_remote: [u8; 136],
    user_data: i64,
    listen_socket: u32,
    addr_remote: [u8; 18],
    pad: u16,
    pop_remote: u32,
    pop_relay: u32,
    state: i32,
    rest: [u8; 516],
}

const _: () = {
    assert!(offset_of!(StatusChanged, info.identity_remote) == 8);
    assert!(offset_of!(StatusChanged, info.state) == 184);
    assert!(size_of::<StatusChanged>() == 712);
};

#[repr(C)]
struct CallbackMsg {
    h_steam_user: i32,
    i_callback: i32,
    pub_param: *mut u8,
    cub_param: i32,
}

type FnInitFlat = unsafe extern "C" fn(*mut c_char) -> i32;
type FnInitLegacy = unsafe extern "C" fn() -> bool;
type FnShutdown = unsafe extern "C" fn();
type FnManualDispatchInit = unsafe extern "C" fn();
type FnGetHSteamPipe = unsafe extern "C" fn() -> i32;
type FnManualDispatchRunFrame = unsafe extern "C" fn(i32);
type FnManualDispatchGetNextCallback = unsafe extern "C" fn(i32, *mut CallbackMsg) -> bool;
type FnManualDispatchFreeLastCallback = unsafe extern "C" fn(i32);

type FnGetInterface = unsafe extern "C" fn() -> *mut c_void;
type FnGetSteamId = unsafe extern "C" fn(*mut c_void) -> u64;
type FnGetPersonaName = unsafe extern "C" fn(*mut c_void) -> *const c_char;
type FnGetFriendCount = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type FnGetFriendByIndex = unsafe extern "C" fn(*mut c_void, c_int, c_int) -> u64;
type FnGetFriendPersonaName = unsafe extern "C" fn(*mut c_void, u64) -> *const c_char;
type FnGetFriendPersonaState = unsafe extern "C" fn(*mut c_void, u64) -> c_int;
type FnGetFriendGamePlayed = unsafe extern "C" fn(*mut c_void, u64, *mut [u8; 24]) -> bool;

type FnInitRelayNetworkAccess = unsafe extern "C" fn(*mut c_void);
type FnGetRelayNetworkStatus = unsafe extern "C" fn(*mut c_void, *mut [u8; 272]) -> c_int;

type FnIdentitySetSteamId64 = unsafe extern "C" fn(*mut [u8; 136], u64);
type FnIdentityGetSteamId64 = unsafe extern "C" fn(*const u8) -> u64;

type FnCreateListenSocketP2P =
    unsafe extern "C" fn(*mut c_void, c_int, c_int, *const c_void) -> u32;
type FnConnectP2P =
    unsafe extern "C" fn(*mut c_void, *const [u8; 136], c_int, c_int, *const c_void) -> u32;
type FnAcceptConnection = unsafe extern "C" fn(*mut c_void, u32) -> c_int;
type FnCloseConnection = unsafe extern "C" fn(*mut c_void, u32, c_int, *const c_char, bool) -> bool;
type FnCloseListenSocket = unsafe extern "C" fn(*mut c_void, u32) -> bool;
type FnSendMessage =
    unsafe extern "C" fn(*mut c_void, u32, *const c_void, u32, c_int, *mut i64) -> c_int;
type FnReceiveMessages = unsafe extern "C" fn(*mut c_void, u32, *mut *mut u8, c_int) -> c_int;
type FnReleaseMessage = unsafe extern "C" fn(*mut u8);
type FnGetRealTimeStatus =
    unsafe extern "C" fn(*mut c_void, u32, *mut [u8; 120], c_int, *mut c_void) -> c_int;

/// Calls `SteamAPI_Shutdown` and `FreeLibrary` if initialization fails midway.
struct InitGuard {
    module: HMODULE,
    shutdown: Option<FnShutdown>,
    disarmed: bool,
}

impl InitGuard {
    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for InitGuard {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        if let Some(shutdown) = self.shutdown {
            // SAFETY: SteamAPI was initialized and has not been shut down yet.
            unsafe { shutdown() };
        }
        // SAFETY: `module` was returned by `LoadLibraryW` and is still loaded.
        unsafe { FreeLibrary(self.module) };
    }
}

/// Active Steamworks API session backed by a dynamically loaded `steam_api64.dll`.
pub struct SteamApi {
    module: HMODULE,
    pipe: i32,
    user: *mut c_void,
    friends: *mut c_void,
    sockets: *mut c_void,
    utils: *mut c_void,

    fn_shutdown: FnShutdown,
    fn_run_frame: FnManualDispatchRunFrame,
    fn_get_next_cb: FnManualDispatchGetNextCallback,
    fn_free_last_cb: FnManualDispatchFreeLastCallback,

    fn_get_steam_id: FnGetSteamId,
    fn_get_persona_name: FnGetPersonaName,
    fn_get_friend_count: FnGetFriendCount,
    fn_get_friend_by_index: FnGetFriendByIndex,
    fn_get_friend_name: FnGetFriendPersonaName,
    fn_get_friend_state: FnGetFriendPersonaState,
    fn_get_friend_game: FnGetFriendGamePlayed,

    fn_init_relay: FnInitRelayNetworkAccess,
    fn_relay_status: FnGetRelayNetworkStatus,

    fn_id_set64: FnIdentitySetSteamId64,
    fn_id_get64: FnIdentityGetSteamId64,

    fn_listen_p2p: FnCreateListenSocketP2P,
    fn_connect_p2p: FnConnectP2P,
    fn_accept: FnAcceptConnection,
    fn_close_conn: FnCloseConnection,
    fn_close_listen: FnCloseListenSocket,
    fn_send: FnSendMessage,
    fn_recv: FnReceiveMessages,
    fn_release_msg: FnReleaseMessage,
    fn_rt_status: FnGetRealTimeStatus,
}

// SAFETY: `SteamApi` is only ever owned and called from one dedicated worker thread.
unsafe impl Send for SteamApi {}

impl SteamApi {
    /// Ensures `steam_appid.txt` exists beside the executable, loads `steam_api64.dll`,
    /// and initializes Steamworks.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::NotFound`] when `steam_api64.dll` is missing beside
    /// the executable, or another [`io::Error`] if Steam is not running or an export
    /// cannot be resolved.
    pub fn init() -> io::Result<Self> {
        ensure_appid_file();

        let dll_path = beside_exe("steam_api64.dll");
        if !dll_path.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "steam_api64.dll not found beside the executable ({})",
                    dll_path.display()
                ),
            ));
        }

        let wide_path = wide(&dll_path.display().to_string());
        // SAFETY: `wide_path` is a NUL-terminated UTF-16 path.
        let module = unsafe { LoadLibraryW(wide_path.as_ptr()) };
        if module.is_null() {
            return Err(io::Error::last_os_error());
        }

        let mut guard = InitGuard {
            module,
            shutdown: None,
            disarmed: false,
        };

        // SAFETY: all symbol names below are NUL-terminated and match Valve's
        // `steam_api_flat.h` C ABI for Windows x64.
        let fn_shutdown: FnShutdown = unsafe { load_sym(module, b"SteamAPI_Shutdown\0")? };
        let fn_md_init: FnManualDispatchInit =
            unsafe { load_sym(module, b"SteamAPI_ManualDispatch_Init\0")? };
        let fn_get_pipe: FnGetHSteamPipe =
            unsafe { load_sym(module, b"SteamAPI_GetHSteamPipe\0")? };
        let fn_run_frame: FnManualDispatchRunFrame =
            unsafe { load_sym(module, b"SteamAPI_ManualDispatch_RunFrame\0")? };
        let fn_get_next_cb: FnManualDispatchGetNextCallback =
            unsafe { load_sym(module, b"SteamAPI_ManualDispatch_GetNextCallback\0")? };
        let fn_free_last_cb: FnManualDispatchFreeLastCallback =
            unsafe { load_sym(module, b"SteamAPI_ManualDispatch_FreeLastCallback\0")? };

        if let Ok(fn_init_flat) = unsafe { load_sym::<FnInitFlat>(module, b"SteamAPI_InitFlat\0") }
        {
            let mut err_buf = [0 as c_char; 1024];
            // SAFETY: `err_buf` is a valid 1024-byte writable buffer as required by `SteamAPI_InitFlat`.
            let init_code = unsafe { fn_init_flat(err_buf.as_mut_ptr()) };
            if init_code != 0 {
                // SAFETY: `SteamAPI_InitFlat` NUL-terminates `err_buf` on failure.
                let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }
                    .to_string_lossy()
                    .into_owned();
                return Err(io::Error::other(if msg.is_empty() {
                    format!("SteamAPI_InitFlat failed (code {init_code}); is Steam running?")
                } else {
                    msg
                }));
            }
        } else {
            let fn_init: FnInitLegacy = unsafe { load_sym(module, b"SteamAPI_Init\0")? };
            // SAFETY: standard Steamworks initialization call.
            if !unsafe { fn_init() } {
                return Err(io::Error::other("SteamAPI_Init failed; is Steam running?"));
            }
        }

        // Steam is initialized from here on; ensure `SteamAPI_Shutdown` runs if any later load fails.
        guard.shutdown = Some(fn_shutdown);

        // SAFETY: Steamworks is initialized on this process.
        unsafe { fn_md_init() };
        let pipe = unsafe { fn_get_pipe() };

        let fn_user: FnGetInterface = unsafe {
            load_any_sym(
                module,
                &[
                    b"SteamAPI_SteamUser_v023\0",
                    b"SteamAPI_SteamUser_v021\0",
                    b"SteamAPI_SteamUser_v020\0",
                ],
            )?
        };
        let fn_friends: FnGetInterface = unsafe {
            load_any_sym(
                module,
                &[
                    b"SteamAPI_SteamFriends_v018\0",
                    b"SteamAPI_SteamFriends_v017\0",
                ],
            )?
        };
        let fn_sockets: FnGetInterface = unsafe {
            load_any_sym(
                module,
                &[
                    b"SteamAPI_SteamNetworkingSockets_SteamAPI_v012\0",
                    b"SteamAPI_SteamNetworkingSockets_SteamAPI_v009\0",
                ],
            )?
        };
        let fn_utils: FnGetInterface = unsafe {
            load_any_sym(
                module,
                &[
                    b"SteamAPI_SteamNetworkingUtils_SteamAPI_v004\0",
                    b"SteamAPI_SteamNetworkingUtils_SteamAPI_v003\0",
                ],
            )?
        };

        // SAFETY: Steamworks is initialized; interface getters return process-lifetime pointers.
        let user = unsafe { fn_user() };
        let friends = unsafe { fn_friends() };
        let sockets = unsafe { fn_sockets() };
        let utils = unsafe { fn_utils() };
        if user.is_null() || friends.is_null() || sockets.is_null() || utils.is_null() {
            return Err(io::Error::other("Steamworks interface pointer was null"));
        }

        let api = Self {
            module,
            pipe,
            user,
            friends,
            sockets,
            utils,
            fn_shutdown,
            fn_run_frame,
            fn_get_next_cb,
            fn_free_last_cb,
            fn_get_steam_id: unsafe { load_sym(module, b"SteamAPI_ISteamUser_GetSteamID\0")? },
            fn_get_persona_name: unsafe {
                load_sym(module, b"SteamAPI_ISteamFriends_GetPersonaName\0")?
            },
            fn_get_friend_count: unsafe {
                load_sym(module, b"SteamAPI_ISteamFriends_GetFriendCount\0")?
            },
            fn_get_friend_by_index: unsafe {
                load_sym(module, b"SteamAPI_ISteamFriends_GetFriendByIndex\0")?
            },
            fn_get_friend_name: unsafe {
                load_sym(module, b"SteamAPI_ISteamFriends_GetFriendPersonaName\0")?
            },
            fn_get_friend_state: unsafe {
                load_sym(module, b"SteamAPI_ISteamFriends_GetFriendPersonaState\0")?
            },
            fn_get_friend_game: unsafe {
                load_sym(module, b"SteamAPI_ISteamFriends_GetFriendGamePlayed\0")?
            },
            fn_init_relay: unsafe {
                load_sym(
                    module,
                    b"SteamAPI_ISteamNetworkingUtils_InitRelayNetworkAccess\0",
                )?
            },
            fn_relay_status: unsafe {
                load_sym(
                    module,
                    b"SteamAPI_ISteamNetworkingUtils_GetRelayNetworkStatus\0",
                )?
            },
            fn_id_set64: unsafe {
                load_sym(module, b"SteamAPI_SteamNetworkingIdentity_SetSteamID64\0")?
            },
            fn_id_get64: unsafe {
                load_sym(module, b"SteamAPI_SteamNetworkingIdentity_GetSteamID64\0")?
            },
            fn_listen_p2p: unsafe {
                load_sym(
                    module,
                    b"SteamAPI_ISteamNetworkingSockets_CreateListenSocketP2P\0",
                )?
            },
            fn_connect_p2p: unsafe {
                load_sym(module, b"SteamAPI_ISteamNetworkingSockets_ConnectP2P\0")?
            },
            fn_accept: unsafe {
                load_sym(
                    module,
                    b"SteamAPI_ISteamNetworkingSockets_AcceptConnection\0",
                )?
            },
            fn_close_conn: unsafe {
                load_sym(
                    module,
                    b"SteamAPI_ISteamNetworkingSockets_CloseConnection\0",
                )?
            },
            fn_close_listen: unsafe {
                load_sym(
                    module,
                    b"SteamAPI_ISteamNetworkingSockets_CloseListenSocket\0",
                )?
            },
            fn_send: unsafe {
                load_sym(
                    module,
                    b"SteamAPI_ISteamNetworkingSockets_SendMessageToConnection\0",
                )?
            },
            fn_recv: unsafe {
                load_sym(
                    module,
                    b"SteamAPI_ISteamNetworkingSockets_ReceiveMessagesOnConnection\0",
                )?
            },
            fn_release_msg: unsafe {
                load_sym(module, b"SteamAPI_SteamNetworkingMessage_t_Release\0")?
            },
            fn_rt_status: unsafe {
                load_sym(
                    module,
                    b"SteamAPI_ISteamNetworkingSockets_GetConnectionRealTimeStatus\0",
                )?
            },
        };

        guard.disarm();
        Ok(api)
    }

    /// Returns the signed-in user's 64-bit SteamID.
    pub fn my_steam_id(&self) -> u64 {
        // SAFETY: `self.user` is a valid `ISteamUser*` for the lifetime of `self`.
        unsafe { (self.fn_get_steam_id)(self.user) }
    }

    /// Returns the signed-in user's Steam persona name.
    pub fn my_name(&self) -> String {
        // SAFETY: `self.friends` is a valid `ISteamFriends*`.
        let ptr = unsafe { (self.fn_get_persona_name)(self.friends) };
        cstr_to_string(ptr)
    }

    /// Starts asynchronous Valve SDR relay network initialization.
    pub fn init_relay_network_access(&self) {
        // SAFETY: `self.utils` is a valid `ISteamNetworkingUtils*`.
        unsafe { (self.fn_init_relay)(self.utils) };
    }

    /// Returns the current `ESteamNetworkingAvailability` value for Valve SDR.
    pub fn relay_status(&self) -> i32 {
        let mut status = [0u8; 272];
        // SAFETY: `status` matches the 272-byte `SteamRelayNetworkStatus_t` struct.
        unsafe { (self.fn_relay_status)(self.utils, &mut status) }
    }

    /// Returns the display name of `steam_id`, or its decimal string if unknown.
    pub fn friend_name(&self, steam_id: u64) -> String {
        // SAFETY: `self.friends` is a valid `ISteamFriends*`.
        let ptr = unsafe { (self.fn_get_friend_name)(self.friends, steam_id) };
        let name = cstr_to_string(ptr);
        if name.is_empty() {
            steam_id.to_string()
        } else {
            name
        }
    }

    /// Returns the signed-in user's immediate Steam friends, sorted with Dead Space 3
    /// players first, then online friends, then offline friends.
    pub fn friends(&self) -> Vec<SteamFriend> {
        // SAFETY: `self.friends` is a valid `ISteamFriends*`.
        let count = unsafe { (self.fn_get_friend_count)(self.friends, FRIEND_FLAG_IMMEDIATE) };
        let mut list = Vec::with_capacity(count.max(0) as usize);
        for i in 0..count {
            // SAFETY: `i` is in `0..count` and `self.friends` is valid.
            let id =
                unsafe { (self.fn_get_friend_by_index)(self.friends, i, FRIEND_FLAG_IMMEDIATE) };
            let name = self.friend_name(id);
            let state = unsafe { (self.fn_get_friend_state)(self.friends, id) };
            let mut game_info = [0u8; 24];
            let in_ds3 = unsafe { (self.fn_get_friend_game)(self.friends, id, &mut game_info) }
                && {
                    let game_id = u64::from_le_bytes(game_info[0..8].try_into().unwrap());
                    (game_id & 0x00FF_FFFF) as u32 == DS3_APP_ID
                };
            list.push(SteamFriend {
                steam_id: id,
                name,
                online: state != 0,
                in_ds3,
            });
        }
        list.sort_by(|a, b| {
            b.in_ds3
                .cmp(&a.in_ds3)
                .then_with(|| b.online.cmp(&a.online))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        list
    }

    /// Opens a Steam P2P listen socket on `virtual_port`.
    pub fn create_listen_socket_p2p(&self, virtual_port: i32) -> u32 {
        // SAFETY: `self.sockets` is valid; 0 options with null pointer is valid per SDK.
        unsafe { (self.fn_listen_p2p)(self.sockets, virtual_port, 0, std::ptr::null()) }
    }

    /// Initiates a Steam P2P connection to `steam_id` on `virtual_port`.
    pub fn connect_p2p(&self, steam_id: u64, virtual_port: i32) -> u32 {
        let mut identity = [0u8; 136];
        // SAFETY: `identity` is a 136-byte `SteamNetworkingIdentity` buffer.
        unsafe { (self.fn_id_set64)(&mut identity, steam_id) };
        unsafe { (self.fn_connect_p2p)(self.sockets, &identity, virtual_port, 0, std::ptr::null()) }
    }

    /// Accepts an incoming Steam P2P connection.
    pub fn accept_connection(&self, conn: u32) -> i32 {
        // SAFETY: `self.sockets` is valid.
        unsafe { (self.fn_accept)(self.sockets, conn) }
    }

    /// Closes a Steam P2P connection if `conn` is valid.
    pub fn close_connection(&self, conn: u32) {
        if conn != INVALID_CONNECTION {
            // SAFETY: `self.sockets` is valid; null debug string is permitted by SDK.
            unsafe { (self.fn_close_conn)(self.sockets, conn, 0, std::ptr::null(), false) };
        }
    }

    /// Closes a Steam P2P listen socket if `sock` is valid.
    pub fn close_listen_socket(&self, sock: u32) {
        if sock != INVALID_LISTEN_SOCKET {
            // SAFETY: `self.sockets` is valid.
            unsafe { (self.fn_close_listen)(self.sockets, sock) };
        }
    }

    /// Sends `data` over `conn` using `UnreliableNoDelay`.
    pub fn send_unreliable(&self, conn: u32, data: &[u8]) -> bool {
        let mut msg_num = 0i64;
        // SAFETY: `data` is readable for `data.len()` bytes and `msg_num` is writable.
        let res = unsafe {
            (self.fn_send)(
                self.sockets,
                conn,
                data.as_ptr().cast(),
                data.len() as u32,
                SEND_UNRELIABLE_NO_DELAY,
                &mut msg_num,
            )
        };
        res == 1 // k_EResultOK
    }

    /// Receives up to 64 queued messages on `conn`, passing each payload to `on_packet`.
    pub fn receive_packets(&self, conn: u32, mut on_packet: impl FnMut(&[u8])) -> usize {
        let mut ptrs = [std::ptr::null_mut::<u8>(); 64];
        // SAFETY: `ptrs` holds 64 writable slots for `SteamNetworkingMessage_t*`.
        let count =
            unsafe { (self.fn_recv)(self.sockets, conn, ptrs.as_mut_ptr(), ptrs.len() as i32) };
        if count <= 0 {
            return 0;
        }
        for &msg_ptr in &ptrs[..count as usize] {
            if !msg_ptr.is_null() {
                // SAFETY: Steamworks allocates `SteamNetworkingMessage_t` with `m_pData` at +0
                // and `m_cbSize` at +8 on x64, valid until `Release` is called.
                unsafe {
                    let data_ptr = *(msg_ptr as *const *const u8);
                    let cb_size = *(msg_ptr.add(8) as *const i32);
                    if !data_ptr.is_null() && cb_size > 0 {
                        let slice = std::slice::from_raw_parts(data_ptr, cb_size as usize);
                        on_packet(slice);
                    }
                    (self.fn_release_msg)(msg_ptr);
                }
            }
        }
        count as usize
    }

    /// Returns the current estimated ping in milliseconds for `conn`, if available.
    pub fn ping_ms(&self, conn: u32) -> Option<i32> {
        if conn == INVALID_CONNECTION {
            return None;
        }
        let mut status = [0u8; 120];
        // SAFETY: `status` matches the 120-byte `SteamNetConnectionRealTimeStatus_t` struct.
        let res = unsafe {
            (self.fn_rt_status)(self.sockets, conn, &mut status, 0, std::ptr::null_mut())
        };
        if res == 1 {
            let ping = i32::from_le_bytes(status[4..8].try_into().unwrap());
            (ping >= 0).then_some(ping)
        } else {
            None
        }
    }

    /// Pumps Steam callbacks and returns any connection status change events.
    pub fn poll_events(&self) -> Vec<ConnectionEvent> {
        // SAFETY: `self.pipe` is the active `HSteamPipe` from `SteamAPI_GetHSteamPipe`.
        unsafe { (self.fn_run_frame)(self.pipe) };
        let mut events = Vec::new();
        let mut msg = CallbackMsg {
            h_steam_user: 0,
            i_callback: 0,
            pub_param: std::ptr::null_mut(),
            cub_param: 0,
        };
        // SAFETY: `msg` is a valid writable `CallbackMsg_t`; each callback is freed immediately.
        while unsafe { (self.fn_get_next_cb)(self.pipe, &mut msg) } {
            if msg.i_callback == CALLBACK_CONNECTION_STATUS_CHANGED
                && !msg.pub_param.is_null()
                && msg.cub_param == size_of::<StatusChanged>() as i32
            {
                // SAFETY: `cub_param` equals `size_of::<StatusChanged>()`, and `read_unaligned`
                // safely handles any pointer alignment from Steam's callback buffer.
                let cb = unsafe { (msg.pub_param as *const StatusChanged).read_unaligned() };
                // SAFETY: `cb.info.identity_remote` is a 136-byte `SteamNetworkingIdentity`.
                let remote_steam_id =
                    unsafe { (self.fn_id_get64)(cb.info.identity_remote.as_ptr()) };
                events.push(ConnectionEvent {
                    conn: cb.conn,
                    remote_steam_id,
                    state: cb.info.state,
                });
            }
            unsafe { (self.fn_free_last_cb)(self.pipe) };
        }
        events
    }
}

impl Drop for SteamApi {
    fn drop(&mut self) {
        // SAFETY: Steamworks was initialized in `init` and is shut down once here before unloading.
        unsafe {
            (self.fn_shutdown)();
            FreeLibrary(self.module);
        }
    }
}

fn cstr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: Steamworks returns NUL-terminated UTF-8 strings valid for the call frame.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

fn ensure_appid_file() {
    let path = beside_exe("steam_appid.txt");
    if !path.exists() {
        let _ = std::fs::write(&path, format!("{TUNNEL_APP_ID}\n"));
    }
}
