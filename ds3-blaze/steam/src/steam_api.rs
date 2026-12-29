//! Dynamic FFI bindings to Valve's `steam_api64.dll` Flat C API (SDK 1.62+).
//!
//! Loading `steam_api64.dll` dynamically avoids any C++/bindgen build dependency
//! and lets `ds3-blaze` fall back cleanly to VPN/LAN mode if Steam or the DLL
//! is absent.

use crate::{DS3_APP_ID, TUNNEL_APP_ID};
use std::ffi::{CStr, OsStr, c_char, c_int, c_void};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

pub const INVALID_LISTEN_SOCKET: u32 = 0;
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SteamFriend {
    pub steam_id: u64,
    pub name: String,
    pub online: bool,
    pub in_ds3: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectionEvent {
    pub conn: u32,
    pub remote_steam_id: u64,
    pub state: i32,
}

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
type FnHasFriend = unsafe extern "C" fn(*mut c_void, u64, c_int) -> bool;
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
    fn_has_friend: FnHasFriend,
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

// SteamApi is only owned and polled by the dedicated Steam worker thread.
unsafe impl Send for SteamApi {}

impl SteamApi {
    /// Ensures `steam_appid.txt` exists beside the executable and initializes Steamworks.
    pub fn init() -> io::Result<Self> {
        ensure_appid_file();

        let dll_path = beside_exe("steam_api64.dll");
        let wide_path: Vec<u16> = OsStr::new(&dll_path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let module = unsafe { LoadLibraryW(wide_path.as_ptr()) };
        if module.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("steam_api64.dll not found at {}", dll_path.display()),
            ));
        }

        let load_res = (|| -> io::Result<Self> {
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

            if let Ok(fn_init_flat) =
                unsafe { load_sym::<FnInitFlat>(module, b"SteamAPI_InitFlat\0") }
            {
                let mut err_buf = [0 as c_char; 1024];
                let init_code = unsafe { fn_init_flat(err_buf.as_mut_ptr()) };
                if init_code != 0 {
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
                if !unsafe { fn_init() } {
                    return Err(io::Error::other("SteamAPI_Init failed; is Steam running?"));
                }
            }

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

            let user = unsafe { fn_user() };
            let friends = unsafe { fn_friends() };
            let sockets = unsafe { fn_sockets() };
            let utils = unsafe { fn_utils() };
            if user.is_null() || friends.is_null() || sockets.is_null() || utils.is_null() {
                unsafe { fn_shutdown() };
                return Err(io::Error::other("Steamworks interface pointer was null"));
            }

            Ok(Self {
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
                fn_has_friend: unsafe { load_sym(module, b"SteamAPI_ISteamFriends_HasFriend\0")? },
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
            })
        })();

        if load_res.is_err() {
            unsafe { FreeLibrary(module) };
        }
        load_res
    }

    pub fn my_steam_id(&self) -> u64 {
        unsafe { (self.fn_get_steam_id)(self.user) }
    }

    pub fn my_name(&self) -> String {
        let ptr = unsafe { (self.fn_get_persona_name)(self.friends) };
        cstr_to_string(ptr)
    }

    pub fn init_relay_network_access(&self) {
        unsafe { (self.fn_init_relay)(self.utils) };
    }

    pub fn relay_status(&self) -> i32 {
        let mut status = [0u8; 272];
        unsafe { (self.fn_relay_status)(self.utils, &mut status) }
    }

    pub fn has_friend(&self, steam_id: u64) -> bool {
        unsafe { (self.fn_has_friend)(self.friends, steam_id, FRIEND_FLAG_IMMEDIATE) }
    }

    pub fn friend_name(&self, steam_id: u64) -> String {
        let ptr = unsafe { (self.fn_get_friend_name)(self.friends, steam_id) };
        let name = cstr_to_string(ptr);
        if name.is_empty() {
            steam_id.to_string()
        } else {
            name
        }
    }

    pub fn friends(&self) -> Vec<SteamFriend> {
        let count = unsafe { (self.fn_get_friend_count)(self.friends, FRIEND_FLAG_IMMEDIATE) };
        let mut list = Vec::with_capacity(count.max(0) as usize);
        for i in 0..count {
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

    pub fn create_listen_socket_p2p(&self, virtual_port: i32) -> u32 {
        unsafe { (self.fn_listen_p2p)(self.sockets, virtual_port, 0, std::ptr::null()) }
    }

    pub fn connect_p2p(&self, steam_id: u64, virtual_port: i32) -> u32 {
        let mut identity = [0u8; 136];
        unsafe { (self.fn_id_set64)(&mut identity, steam_id) };
        unsafe { (self.fn_connect_p2p)(self.sockets, &identity, virtual_port, 0, std::ptr::null()) }
    }

    pub fn accept_connection(&self, conn: u32) -> i32 {
        unsafe { (self.fn_accept)(self.sockets, conn) }
    }

    pub fn close_connection(&self, conn: u32) {
        if conn != INVALID_CONNECTION {
            unsafe { (self.fn_close_conn)(self.sockets, conn, 0, std::ptr::null(), false) };
        }
    }

    pub fn close_listen_socket(&self, sock: u32) {
        if sock != INVALID_LISTEN_SOCKET {
            unsafe { (self.fn_close_listen)(self.sockets, sock) };
        }
    }

    pub fn send_unreliable(&self, conn: u32, data: &[u8]) -> bool {
        let mut msg_num = 0i64;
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

    pub fn receive_packets(&self, conn: u32, mut on_packet: impl FnMut(&[u8])) -> usize {
        let mut ptrs = [std::ptr::null_mut::<u8>(); 64];
        let count =
            unsafe { (self.fn_recv)(self.sockets, conn, ptrs.as_mut_ptr(), ptrs.len() as i32) };
        if count <= 0 {
            return 0;
        }
        for &msg_ptr in &ptrs[..count as usize] {
            if !msg_ptr.is_null() {
                unsafe {
                    // Verified SDK 1.62 SteamNetworkingMessage_t offsets:
                    // +0 m_pData (*const u8), +8 m_cbSize (i32)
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

    pub fn ping_ms(&self, conn: u32) -> Option<i32> {
        if conn == INVALID_CONNECTION {
            return None;
        }
        let mut status = [0u8; 120];
        let res = unsafe {
            (self.fn_rt_status)(self.sockets, conn, &mut status, 0, std::ptr::null_mut())
        };
        if res == 1 {
            // Verified SDK 1.62 SteamNetConnectionRealTimeStatus_t: +4 m_nPing (i32)
            let ping = i32::from_le_bytes(status[4..8].try_into().unwrap());
            (ping >= 0).then_some(ping)
        } else {
            None
        }
    }

    /// Pumps Steam callbacks and returns any connection status change events.
    pub fn poll_events(&self) -> Vec<ConnectionEvent> {
        unsafe { (self.fn_run_frame)(self.pipe) };
        let mut events = Vec::new();
        let mut msg = CallbackMsg {
            h_steam_user: 0,
            i_callback: 0,
            pub_param: std::ptr::null_mut(),
            cub_param: 0,
        };
        while unsafe { (self.fn_get_next_cb)(self.pipe, &mut msg) } {
            if msg.i_callback == CALLBACK_CONNECTION_STATUS_CHANGED
                && !msg.pub_param.is_null()
                && msg.cub_param >= 184
            {
                unsafe {
                    // Verified SDK 1.62 SteamNetConnectionStatusChangedCallback_t:
                    // +0 m_hConn (u32), +4 m_info.m_identityRemote (136B), +180 m_info.m_eState (i32)
                    let conn = *(msg.pub_param as *const u32);
                    let remote_steam_id = (self.fn_id_get64)(msg.pub_param.add(4));
                    let state = *(msg.pub_param.add(180) as *const i32);
                    events.push(ConnectionEvent {
                        conn,
                        remote_steam_id,
                        state,
                    });
                }
            }
            unsafe { (self.fn_free_last_cb)(self.pipe) };
        }
        events
    }
}

impl Drop for SteamApi {
    fn drop(&mut self) {
        unsafe {
            (self.fn_shutdown)();
            FreeLibrary(self.module);
        }
    }
}

unsafe fn load_any_sym<T>(module: HMODULE, names: &[&[u8]]) -> io::Result<T> {
    for name in names {
        if let Ok(sym) = unsafe { load_sym(module, name) } {
            return Ok(sym);
        }
    }
    let joined = names
        .iter()
        .map(|n| {
            String::from_utf8_lossy(n)
                .trim_end_matches('\0')
                .to_string()
        })
        .collect::<Vec<_>>()
        .join(" / ");
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("missing export ({joined}) in steam_api64.dll"),
    ))
}

unsafe fn load_sym<T>(module: HMODULE, name: &[u8]) -> io::Result<T> {
    let ptr = unsafe { GetProcAddress(module, name.as_ptr()) };
    match ptr {
        Some(f) => Ok(unsafe { std::mem::transmute_copy(&f) }),
        None => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "missing export {} in steam_api64.dll",
                String::from_utf8_lossy(name).trim_end_matches('\0')
            ),
        )),
    }
}

fn cstr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

pub fn beside_exe(file: &str) -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(file)))
        .unwrap_or_else(|| PathBuf::from(file))
}

fn ensure_appid_file() {
    let path = beside_exe("steam_appid.txt");
    if !path.exists() {
        let _ = std::fs::write(&path, format!("{TUNNEL_APP_ID}\n"));
    }
    // SteamAPI_InitFlat also checks current working directory.
    let cwd_path = PathBuf::from("steam_appid.txt");
    if !cwd_path.exists() {
        let _ = std::fs::write(&cwd_path, format!("{TUNNEL_APP_ID}\n"));
    }
}
