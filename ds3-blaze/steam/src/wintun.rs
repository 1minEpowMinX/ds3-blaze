//! Dynamic `wintun.dll` virtual adapter and localhost UDP bridge.
//!
//! Runs inside the elevated `ds3-blaze-cli.exe tun-bridge` helper so the main
//! GUI window stays unelevated. Destroys the adapter and firewall rule as soon
//! as `STOP` arrives or the parent GUI process exits.

use crate::steam_api::beside_exe;
use crate::{
    ADAPTER_NAME, FIREWALL_RULE_NAME, SUBNET_CIDR, SUBNET_MASK, TUNNEL_MTU, is_tunnel_ipv4_packet,
};
use std::ffi::{OsStr, c_void};
use std::io;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_NO_MORE_ITEMS, FreeLibrary, GetLastError, HANDLE, HMODULE, WAIT_OBJECT_0,
};
use windows_sys::Win32::NetworkManagement::IpHelper::ConvertInterfaceLuidToIndex;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const RING_CAPACITY: u32 = 0x0040_0000; // 4 MiB

/// Magic control payloads exchanged with the unelevated Steam tunnel worker.
pub const MAGIC_READY: &[u8; 4] = b"RDY!";
pub const MAGIC_STOP: &[u8; 4] = b"STOP";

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

unsafe impl Send for WintunLib {}
unsafe impl Sync for WintunLib {}

impl WintunLib {
    fn load() -> io::Result<Self> {
        let dll_path = beside_exe("wintun.dll");
        let wide: Vec<u16> = OsStr::new(&dll_path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("wintun.dll not found at {}", dll_path.display()),
            ));
        }

        let load_res = (|| -> io::Result<Self> {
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
            unsafe { FreeLibrary(module) };
        }
        load_res
    }
}

impl Drop for WintunLib {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.module) };
    }
}

/// Runs the elevated Wintun <-> localhost UDP bridge until `STOP` or parent exit.
pub fn run_bridge(
    local_ip: Ipv4Addr,
    peer_udp_port: u16,
    parent_pid: Option<u32>,
) -> io::Result<()> {
    let lib = Arc::new(WintunLib::load()?);
    let name_w = wide(ADAPTER_NAME);
    let type_w = wide("DS3SteamTunnel");

    let adapter = unsafe { (lib.create_adapter)(name_w.as_ptr(), type_w.as_ptr(), &ADAPTER_GUID) };
    if adapter.is_null() {
        return Err(io::Error::from_raw_os_error(
            unsafe { GetLastError() } as i32
        ));
    }

    let cleanup = AdapterGuard {
        lib: Arc::clone(&lib),
        adapter,
        session: std::ptr::null_mut(),
    };
    let mut cleanup = cleanup;

    let mut luid = 0u64;
    unsafe { (lib.get_luid)(adapter, &mut luid) };
    let mut if_index = 0u32;
    let conv =
        unsafe { ConvertInterfaceLuidToIndex(&luid as *const u64 as *const _, &mut if_index) };
    if conv != 0 {
        return Err(io::Error::from_raw_os_error(conv as i32));
    }

    configure_interface(if_index, local_ip)?;

    let session = unsafe { (lib.start_session)(adapter, RING_CAPACITY) };
    if session.is_null() {
        return Err(io::Error::from_raw_os_error(
            unsafe { GetLastError() } as i32
        ));
    }
    cleanup.session = session;
    spawn_set_private_profile(if_index);

    let socket = UdpSocket::bind("127.0.0.1:0")?;
    let peer_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, peer_udp_port));
    socket.connect(peer_addr)?;
    socket.set_read_timeout(Some(Duration::from_millis(200)))?;

    // Tell the unelevated Steam worker our local UDP port and that the adapter is ready.
    socket.send(MAGIC_READY)?;

    let stop = Arc::new(AtomicBool::new(false));
    let read_event = unsafe { (lib.get_read_event)(session) };

    // Thread 1: Wintun -> localhost UDP
    let sock_tx = socket.try_clone()?;
    let lib_tx = Arc::clone(&lib);
    let stop_tx = Arc::clone(&stop);
    let session_addr = session as usize;
    let event_addr = read_event as usize;
    let tx_thread = std::thread::spawn(move || {
        let session = session_addr as *mut c_void;
        let read_event = event_addr as HANDLE;
        while !stop_tx.load(Ordering::Relaxed) {
            let mut size = 0u32;
            let pkt_ptr = unsafe { (lib_tx.receive_packet)(session, &mut size) };
            if !pkt_ptr.is_null() {
                let slice = unsafe { std::slice::from_raw_parts(pkt_ptr, size as usize) };
                if is_tunnel_ipv4_packet(slice) {
                    let _ = sock_tx.send(slice);
                }
                unsafe { (lib_tx.release_packet)(session, pkt_ptr) };
                continue;
            }
            let err = unsafe { GetLastError() };
            if err != ERROR_NO_MORE_ITEMS {
                break;
            }
            unsafe { WaitForSingleObject(read_event, 150) };
        }
    });

    // Parent process watch handle so the adapter vanishes even if GUI crashes.
    let parent_handle = parent_pid.map(|pid| unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) });

    // Main thread: localhost UDP -> Wintun
    let mut buf = [0u8; 2048];
    while !stop.load(Ordering::Relaxed) {
        if let Some(h) = parent_handle
            && !h.is_null()
            && unsafe { WaitForSingleObject(h, 0) } == WAIT_OBJECT_0
        {
            break;
        }

        match socket.recv(&mut buf) {
            Ok(n) if n == MAGIC_STOP.len() && &buf[..n] == MAGIC_STOP => break,
            Ok(n) if n >= 20 => {
                let dst = unsafe { (lib.alloc_send)(session, n as u32) };
                if !dst.is_null() {
                    unsafe {
                        std::ptr::copy_nonoverlapping(buf.as_ptr(), dst, n);
                        (lib.send_packet)(session, dst);
                    }
                }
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

    if let Some(h) = parent_handle
        && !h.is_null()
    {
        unsafe { CloseHandle(h) };
    }

    drop(cleanup);
    Ok(())
}

struct AdapterGuard {
    lib: Arc<WintunLib>,
    adapter: *mut c_void,
    session: *mut c_void,
}

impl Drop for AdapterGuard {
    fn drop(&mut self) {
        if !self.session.is_null() {
            unsafe { (self.lib.end_session)(self.session) };
        }
        if !self.adapter.is_null() {
            unsafe { (self.lib.close_adapter)(self.adapter) };
        }
        let _ = run_netsh(&[
            "advfirewall",
            "firewall",
            "delete",
            "rule",
            &format!("name={FIREWALL_RULE_NAME}"),
        ]);
    }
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

    // Allow inbound traffic strictly from the /30 tunnel subnet.
    let _ = run_netsh(&[
        "advfirewall",
        "firewall",
        "delete",
        "rule",
        &format!("name={FIREWALL_RULE_NAME}"),
    ]);
    let _ = run_netsh(&[
        "advfirewall",
        "firewall",
        "add",
        "rule",
        &format!("name={FIREWALL_RULE_NAME}"),
        "dir=in",
        "action=allow",
        &format!("remoteip={SUBNET_CIDR}"),
        "protocol=any",
    ]);
    Ok(())
}

fn spawn_set_private_profile(if_index: u32) {
    let _ = std::thread::Builder::new()
        .name("wintun-profile".into())
        .spawn(move || {
            let script = format!(
                "$ErrorActionPreference='Stop'; \
                 $p = Get-NetConnectionProfile -InterfaceIndex {if_index}; \
                 if ($p.NetworkCategory -ne 'Private') {{ \
                     Set-NetConnectionProfile -InterfaceIndex {if_index} -NetworkCategory Private \
                 }}"
            );
            for _ in 0..10 {
                std::thread::sleep(Duration::from_millis(500));
                let ok = Command::new("powershell")
                    .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                    .creation_flags(CREATE_NO_WINDOW)
                    .status()
                    .is_ok_and(|s| s.success());
                if ok {
                    break;
                }
            }
        });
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

unsafe fn load_sym<T>(module: HMODULE, name: &[u8]) -> io::Result<T> {
    let ptr = unsafe { GetProcAddress(module, name.as_ptr()) };
    match ptr {
        Some(f) => Ok(unsafe { std::mem::transmute_copy(&f) }),
        None => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "missing export {} in wintun.dll",
                String::from_utf8_lossy(name).trim_end_matches('\0')
            ),
        )),
    }
}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}
