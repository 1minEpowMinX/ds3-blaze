//! Dynamic `wintun.dll` virtual adapter and localhost UDP bridge.
//!
//! Runs inside the elevated `ds3-blaze-cli.exe tun-bridge` helper so the main
//! GUI window stays unelevated. Destroys the adapter as soon as `STOP` arrives
//! or the parent GUI process exits. Does not modify firewall rules or the
//! adapter's network profile (the existing `LocalSubnet` rules and "Fix it"
//! button handle those).

use crate::win32::{beside_exe, load_sym, wide};
use crate::{MAGIC_READY, MAGIC_STOP, TUNNEL_MTU, is_peer_packet, is_tunnel_address, peer_ip};
use std::ffi::c_void;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_NO_MORE_ITEMS, FreeLibrary, GetLastError, HANDLE, HMODULE, WAIT_OBJECT_0,
};
use windows_sys::Win32::NetworkManagement::IpHelper::ConvertInterfaceLuidToIndex;
use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

/// Virtual adapter name (contains "tun", so `ds3_blaze_core::vpn::is_vpn` picks it first).
pub const ADAPTER_NAME: &str = "DS3 Steam Tunnel";

/// Subnet mask for the `/30` point-to-point tunnel subnet.
pub const SUBNET_MASK: &str = "255.255.255.252";

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const RING_CAPACITY: u32 = 0x0040_0000; // 4 MiB

#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const ADAPTER_GUID: Guid = Guid {
    data1: 0x8B7D_4A19,
    data2: 0x4C12,
    data3: 0x4F5A,
    data4: [0x9C, 0x3E, 0x7A, 0x2F, 0x51, 0xB0, 0xD3, 0x03],
};

type FnCreateAdapter =
    unsafe extern "system" fn(*const u16, *const u16, *const Guid) -> *mut c_void;
type FnCloseAdapter = unsafe extern "system" fn(*mut c_void);
type FnGetAdapterLuid = unsafe extern "system" fn(*mut c_void, *mut u64);
type FnStartSession = unsafe extern "system" fn(*mut c_void, u32) -> *mut c_void;
type FnEndSession = unsafe extern "system" fn(*mut c_void);
type FnGetReadWaitEvent = unsafe extern "system" fn(*mut c_void) -> HANDLE;
type FnReceivePacket = unsafe extern "system" fn(*mut c_void, *mut u32) -> *const u8;
type FnReleaseReceivePacket = unsafe extern "system" fn(*mut c_void, *const u8);
type FnAllocateSendPacket = unsafe extern "system" fn(*mut c_void, u32) -> *mut u8;
type FnSendPacket = unsafe extern "system" fn(*mut c_void, *const u8);

struct WintunLib {
    module: HMODULE,
    create_adapter: FnCreateAdapter,
    close_adapter: FnCloseAdapter,
    get_luid: FnGetAdapterLuid,
    start_session: FnStartSession,
    end_session: FnEndSession,
    get_read_event: FnGetReadWaitEvent,
    receive_packet: FnReceivePacket,
    release_packet: FnReleaseReceivePacket,
    alloc_send: FnAllocateSendPacket,
    send_packet: FnSendPacket,
}

// SAFETY: Wintun DLL function pointers are immutable and thread-safe for distinct operations.
unsafe impl Send for WintunLib {}
unsafe impl Sync for WintunLib {}

impl WintunLib {
    fn load() -> io::Result<Self> {
        let dll_path = beside_exe("wintun.dll");
        if !dll_path.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("wintun.dll not found at {}", dll_path.display()),
            ));
        }
        let wide_path = wide(&dll_path.display().to_string());
        // SAFETY: `wide_path` is a NUL-terminated UTF-16 path.
        let module = unsafe { LoadLibraryW(wide_path.as_ptr()) };
        if module.is_null() {
            return Err(io::Error::last_os_error());
        }

        let load_res = (|| -> io::Result<Self> {
            // SAFETY: symbol names match the official `wintun.h` stdcall exports.
            Ok(Self {
                module,
                create_adapter: unsafe { load_sym(module, b"WintunCreateAdapter\0")? },
                close_adapter: unsafe { load_sym(module, b"WintunCloseAdapter\0")? },
                get_luid: unsafe { load_sym(module, b"WintunGetAdapterLUID\0")? },
                start_session: unsafe { load_sym(module, b"WintunStartSession\0")? },
                end_session: unsafe { load_sym(module, b"WintunEndSession\0")? },
                get_read_event: unsafe { load_sym(module, b"WintunGetReadWaitEvent\0")? },
                receive_packet: unsafe { load_sym(module, b"WintunReceivePacket\0")? },
                release_packet: unsafe { load_sym(module, b"WintunReleaseReceivePacket\0")? },
                alloc_send: unsafe { load_sym(module, b"WintunAllocateSendPacket\0")? },
                send_packet: unsafe { load_sym(module, b"WintunSendPacket\0")? },
            })
        })();

        if load_res.is_err() {
            // SAFETY: `module` was returned by `LoadLibraryW` and is unloaded on error.
            unsafe { FreeLibrary(module) };
        }
        load_res
    }
}

impl Drop for WintunLib {
    fn drop(&mut self) {
        // SAFETY: `self.module` is owned by this `WintunLib`.
        unsafe { FreeLibrary(self.module) };
    }
}

/// Safe RAII handle around a Wintun adapter and its active ring session.
struct Session {
    lib: WintunLib,
    adapter: *mut c_void,
    session: *mut c_void,
    read_event: HANDLE,
}

// SAFETY: Wintun allows one reader thread (`receive`/`wait_read`) and one writer
// thread (`send`) to operate concurrently on the same session handle.
unsafe impl Send for Session {}
unsafe impl Sync for Session {}

impl Session {
    fn create(local_ip: Ipv4Addr) -> io::Result<Self> {
        let lib = WintunLib::load()?;
        let name_w = wide(ADAPTER_NAME);
        let type_w = wide("DS3SteamTunnel");

        // SAFETY: UTF-16 strings and `ADAPTER_GUID` remain valid for the call.
        let adapter =
            unsafe { (lib.create_adapter)(name_w.as_ptr(), type_w.as_ptr(), &ADAPTER_GUID) };
        if adapter.is_null() {
            return Err(io::Error::last_os_error());
        }

        let mut guard = Self {
            lib,
            adapter,
            session: std::ptr::null_mut(),
            read_event: std::ptr::null_mut(),
        };

        let mut luid = 0u64;
        // SAFETY: `guard.adapter` is a valid Wintun adapter handle.
        unsafe { (guard.lib.get_luid)(guard.adapter, &mut luid) };
        let mut if_index = 0u32;
        // SAFETY: `luid` is an 8-byte `NET_LUID` value and `if_index` is writable.
        let conv =
            unsafe { ConvertInterfaceLuidToIndex(&luid as *const u64 as *const _, &mut if_index) };
        if conv != 0 {
            return Err(io::Error::from_raw_os_error(conv as i32));
        }

        configure_interface(if_index, local_ip)?;

        // SAFETY: `guard.adapter` is valid and `RING_CAPACITY` is a power of two within Wintun bounds.
        let session = unsafe { (guard.lib.start_session)(guard.adapter, RING_CAPACITY) };
        if session.is_null() {
            return Err(io::Error::last_os_error());
        }
        guard.session = session;
        // SAFETY: `session` is an active Wintun session.
        guard.read_event = unsafe { (guard.lib.get_read_event)(session) };

        Ok(guard)
    }

    fn receive(&self) -> io::Result<Option<Packet<'_>>> {
        let mut size = 0u32;
        // SAFETY: `self.session` is active for the lifetime of `&self`.
        let ptr = unsafe { (self.lib.receive_packet)(self.session, &mut size) };
        if !ptr.is_null() {
            return Ok(Some(Packet {
                session: self,
                ptr,
                len: size as usize,
            }));
        }
        // SAFETY: reads last error from `WintunReceivePacket`.
        let err = unsafe { GetLastError() };
        if err == ERROR_NO_MORE_ITEMS {
            Ok(None)
        } else {
            Err(io::Error::from_raw_os_error(err as i32))
        }
    }

    fn wait_read(&self, timeout_ms: u32) {
        // SAFETY: `self.read_event` is the Win32 event owned by `self.session`.
        unsafe { WaitForSingleObject(self.read_event, timeout_ms) };
    }

    fn send(&self, data: &[u8]) -> bool {
        if data.is_empty() {
            return false;
        }
        // SAFETY: `self.session` is active; `dst` is writable for `data.len()` bytes when non-null.
        let dst = unsafe { (self.lib.alloc_send)(self.session, data.len() as u32) };
        if dst.is_null() {
            return false;
        }
        // SAFETY: `data` and `dst` are non-overlapping buffers of length `data.len()`.
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len());
            (self.lib.send_packet)(self.session, dst);
        }
        true
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.session.is_null() {
            // SAFETY: `self.session` is active and ended once here.
            unsafe { (self.lib.end_session)(self.session) };
        }
        if !self.adapter.is_null() {
            // SAFETY: `self.adapter` is valid and closed once here after ending the session.
            unsafe { (self.lib.close_adapter)(self.adapter) };
        }
    }
}

/// A received Wintun packet that releases its ring slot automatically on [`Drop`].
struct Packet<'a> {
    session: &'a Session,
    ptr: *const u8,
    len: usize,
}

impl Packet<'_> {
    fn bytes(&self) -> &[u8] {
        // SAFETY: `self.ptr` points to `self.len` readable bytes until `WintunReleaseReceivePacket`.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for Packet<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` came from `WintunReceivePacket` on `self.session` and is released once.
        unsafe { (self.session.lib.release_packet)(self.session.session, self.ptr) };
    }
}

/// Process handle watcher that exits cleanly when the parent GUI process terminates.
struct ParentWatch(HANDLE);

impl ParentWatch {
    fn open(pid: u32) -> Option<Self> {
        // SAFETY: `OpenProcess` with `PROCESS_SYNCHRONIZE` returns a handle or null.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        (!handle.is_null()).then_some(Self(handle))
    }

    fn has_exited(&self) -> bool {
        // SAFETY: `self.0` is a valid process handle owned by `self`.
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 }
    }
}

impl Drop for ParentWatch {
    fn drop(&mut self) {
        // SAFETY: `self.0` is owned by `self` and closed once here.
        unsafe { CloseHandle(self.0) };
    }
}

/// Runs the elevated Wintun <-> localhost UDP bridge until `STOP` arrives or the parent exits.
///
/// # Errors
///
/// Returns an error if `local_ip` is not one of the two tunnel endpoints, `wintun.dll`
/// cannot be loaded, the adapter cannot be configured, or the local socket fails.
pub fn run_bridge(
    local_ip: Ipv4Addr,
    peer_udp_port: u16,
    parent_pid: Option<u32>,
) -> io::Result<()> {
    if !is_tunnel_address(local_ip) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing non-tunnel address {local_ip}; expected {} or {}",
                crate::HOST_IP,
                crate::GUEST_IP
            ),
        ));
    }
    let remote_ip = peer_ip(local_ip).expect("validated tunnel address has a peer");

    let session = Arc::new(Session::create(local_ip)?);
    let socket = UdpSocket::bind("127.0.0.1:0")?;
    let peer_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, peer_udp_port));
    socket.connect(peer_addr)?;
    socket.set_read_timeout(Some(Duration::from_millis(200)))?;

    // Tell the unelevated Steam worker our local UDP port and that the adapter is ready.
    socket.send(MAGIC_READY)?;

    let stop = Arc::new(AtomicBool::new(false));

    // Thread 1: Wintun -> localhost UDP (no unsafe in the bridge loop).
    let sock_tx = socket.try_clone()?;
    let session_tx = Arc::clone(&session);
    let stop_tx = Arc::clone(&stop);
    let tx_thread = std::thread::spawn(move || {
        while !stop_tx.load(Ordering::Relaxed) {
            match session_tx.receive() {
                Ok(Some(pkt)) => {
                    if is_peer_packet(pkt.bytes(), remote_ip, local_ip) {
                        let _ = sock_tx.send(pkt.bytes());
                    }
                }
                Ok(None) => session_tx.wait_read(150),
                Err(_) => {
                    // Stop the main loop too so the tunnel never becomes one-way.
                    stop_tx.store(true, Ordering::Relaxed);
                    break;
                }
            }
        }
    });

    let parent = parent_pid.and_then(ParentWatch::open);

    // Main thread: localhost UDP -> Wintun (no unsafe in the bridge loop).
    let mut buf = [0u8; 2048];
    while !stop.load(Ordering::Relaxed) {
        if parent.as_ref().is_some_and(ParentWatch::has_exited) {
            break;
        }

        match socket.recv(&mut buf) {
            Ok(n) if n == MAGIC_STOP.len() && &buf[..n] == MAGIC_STOP => break,
            Ok(n) if is_peer_packet(&buf[..n], local_ip, remote_ip) => {
                let _ = session.send(&buf[..n]);
            }
            Ok(_) => {}
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut => {
            }
            Err(_) => break,
        }
    }

    stop.store(true, Ordering::Relaxed);
    let _ = tx_thread.join();
    Ok(())
}

fn configure_interface(if_index: u32, ip: Ipv4Addr) -> io::Result<()> {
    run_netsh(&[
        "interface",
        "ipv4",
        "set",
        "address",
        &format!("name={if_index}"),
        "source=static",
        &format!("address={ip}"),
        &format!("mask={SUBNET_MASK}"),
    ])?;
    run_netsh(&[
        "interface",
        "ipv4",
        "set",
        "subinterface",
        &if_index.to_string(),
        &format!("mtu={TUNNEL_MTU}"),
        "store=active",
    ])?;
    Ok(())
}

fn run_netsh(args: &[&str]) -> io::Result<()> {
    let out = Command::new("netsh")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "netsh {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}
