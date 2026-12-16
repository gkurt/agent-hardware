//! The broker: a Windows service that does the two things a plug needs an administrator for,
//! on behalf of users `setup` named, so their daemons run unelevated. It is Windows' answer to
//! the `agent-hardware` group on Linux: one elevated step grants a user the right to make
//! devices, and nothing after it needs elevation.
//!
//! The two things, and why each needs an administrator:
//!
//! - **Attach and detach a usbip-win2 port** (`usb`): `usbip.exe attach` is refused to an
//!   unelevated process.
//! - **Create and remove an IddCx display's software device** (`idd`): SwDeviceCreate returns
//!   E_ACCESSDENIED to an unelevated process.
//!
//! The service runs as LocalSystem from a copy of `agent-hardware.exe` under Program Files
//! (where only administrators can write, since anyone who could replace it would run code as
//! SYSTEM), and listens on [`PIPE`]. What it trusts and checks:
//!
//! - **Who.** The pipe's DACL admits SYSTEM, Administrators and the users named in the
//!   service's `Parameters\Users` (HKLM, written by setup), and each connection's user is
//!   checked against that list again from its process's token. The rights granted omit
//!   FILE_CREATE_PIPE_INSTANCE (FILE_APPEND_DATA on a pipe), so a client cannot add a server
//!   instance and catch the next daemon's connection; the first instance is created with
//!   FILE_FLAG_FIRST_PIPE_INSTANCE, so a pipe someone made before the service started fails
//!   the service rather than being joined. Remote clients are rejected.
//! - **What.** Requests name no paths and run no commands. An attach must point at
//!   `127.0.0.1:<port>` where the connecting process itself listens (the TCP table's owning
//!   PID), so a user can attach only the devices their own daemon serves, not a remote host's.
//!   A detach must name a port this connection attached. A display's EDID, modes, frame
//!   section name and reader SID are made here from its serial and mode, the reader being the
//!   connecting user, so a user can neither read another user's display nor shape the bytes
//!   the driver parses beyond what a plug allows.
//! - **How long.** What a connection made lives as long as the connection: when the daemon
//!   exits, however it exits, its ports are detached and its displays removed, as they would
//!   be with the devices in the daemon itself. Stopping the service does the same for all.
//!
//! The daemon checks the other end too: before sending anything it requires the pipe's server
//! to be the service's own process (GetNamedPipeServerProcessId against the SCM's PID), so a
//! process squatting on the name gets nothing. It connects at identification level, so the
//! service can read its token and not act as it.
//!
//! The protocol is one JSON object a line each way, a reply for each request.

use agent_hardware_core::{DisplayMode, Error, ErrorCode, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::io::FromRawHandle;
use std::sync::{Arc, Mutex};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, INVALID_HANDLE_VALUE,
};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
};
use windows::Win32::Networking::WinSock::AF_INET;
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_GENERIC_READ,
    FILE_SHARE_NONE, FILE_WRITE_DATA, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId,
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
    PIPE_WAIT,
};
use windows::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx,
    RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW,
    SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP,
    SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS,
    SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STATUS_PROCESS, SERVICE_STOPPED,
    SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

use crate::sys;

/// The service's name.
pub const SERVICE: &str = "agent-hardware-broker";
/// The pipe it listens on.
pub const PIPE: &str = r"\\.\pipe\agent-hardware-broker";
/// Under HKLM: the service's parameters, where setup lists the users it serves.
pub const PARAMETERS: &str = r"SYSTEM\CurrentControlSet\Services\agent-hardware-broker\Parameters";
/// The REG_MULTI_SZ of user SIDs, `S-1-5-21-...`.
pub const USERS: &str = "Users";
/// The protocol's version, which `hello` returns.
const VERSION: u32 = 1;
/// A request is a few hundred bytes; a line longer than this is not one.
const MAX_LINE: u64 = 16 * 1024;
/// Per connection: more than a session plugs, few enough that a loop cannot exhaust anything.
const MAX_PORTS: usize = 64;
const MAX_DISPLAYS: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    Hello,
    /// Attach the device a USB/IP server of the client's serves at `127.0.0.1:<tcp_port>`.
    UsbAttach {
        tcp_port: u16,
        busid: String,
    },
    UsbDetach {
        usbip_port: u32,
    },
    /// Create a display's software device for the client.
    DisplayCreate {
        serial: String,
        name: String,
        mode: DisplayMode,
    },
    DisplayRemove {
        id: u64,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub(crate) struct Reply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The request was refused as not this client's to make, rather than failing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub refused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usbip_port: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    /// The display's frame section, which the driver lets the client read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
}

impl Reply {
    fn ok() -> Self {
        Reply {
            ok: true,
            ..Default::default()
        }
    }

    fn failed(error: impl Into<String>) -> Self {
        Reply {
            error: Some(error.into()),
            ..Default::default()
        }
    }

    fn refused(error: impl Into<String>) -> Self {
        Reply {
            refused: true,
            ..Reply::failed(error)
        }
    }
}

/// What a display creation hands back: the device (removed when dropped), its frame
/// section's name and its instance id.
pub(crate) type Display = (Box<dyn Send>, String, String);

/// The privileged work, behind a trait so the protocol and its checks are tested without it.
pub(crate) trait Actions: Send + Sync + 'static {
    fn attach(&self, tcp_port: u16, busid: &str) -> std::result::Result<u32, String>;
    fn detach(&self, usbip_port: u32) -> std::result::Result<(), String>;
    fn create_display(
        &self,
        serial: &str,
        name: &str,
        mode: DisplayMode,
        reader: &str,
    ) -> std::result::Result<Display, String>;
    /// The PID listening on `127.0.0.1:<port>`, if one is.
    fn listener(&self, port: u16) -> Option<u32> {
        loopback_listener(port)
    }
}

/// The real work: usbip.exe and SwDeviceCreate.
pub(crate) struct Native;

impl Actions for Native {
    fn attach(&self, tcp_port: u16, busid: &str) -> std::result::Result<u32, String> {
        let exe = crate::usb::installed_usbip_exe()
            .ok_or(r"usbip.exe is not in Program Files\USBip, where usbip-win2 installs it")?;
        crate::usb::attach_direct(&exe, tcp_port, busid).map_err(|e| e.message)
    }

    fn detach(&self, usbip_port: u32) -> std::result::Result<(), String> {
        let exe = crate::usb::installed_usbip_exe()
            .ok_or(r"usbip.exe is not in Program Files\USBip, where usbip-win2 installs it")?;
        crate::usb::detach_direct(&exe, usbip_port).map_err(|e| e.message)
    }

    fn create_display(
        &self,
        serial: &str,
        name: &str,
        mode: DisplayMode,
        reader: &str,
    ) -> std::result::Result<Display, String> {
        let (device, section, instance_id) =
            crate::idd::create_display(serial, name, mode, reader).map_err(|e| e.message)?;
        Ok((Box::new(device), section, instance_id))
    }
}

/// The PID with a listening socket on 127.0.0.1:`port` (or 0.0.0.0:`port`), from the TCP
/// table, whose addresses and ports are in network byte order.
fn loopback_listener(port: u16) -> Option<u32> {
    let mut size = 0u32;
    // SAFETY: sized by the first call, filled by the second, read within dwNumEntries.
    unsafe {
        let _ = GetExtendedTcpTable(
            None,
            &mut size,
            false,
            AF_INET.0 as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        );
        let mut buf = vec![0u32; (size as usize).div_ceil(4) + 1];
        if GetExtendedTcpTable(
            Some(buf.as_mut_ptr() as *mut c_void),
            &mut size,
            false,
            AF_INET.0 as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        ) != 0
        {
            return None;
        }
        let count = buf[0] as usize;
        let rows =
            std::slice::from_raw_parts(buf.as_ptr().add(1) as *const MIB_TCPROW_OWNER_PID, count);
        rows.iter()
            .find(|r| {
                let addr = u32::from_be(r.dwLocalAddr);
                u16::from_be(r.dwLocalPort as u16) == port && (addr == 0x7f00_0001 || addr == 0)
            })
            .map(|r| r.dwOwningPid)
    }
}

/// A busid as usbip names one: `<bus>-<port>[.<port>...]`.
fn valid_busid(busid: &str) -> bool {
    let Some((bus, ports)) = busid.split_once('-') else {
        return false;
    };
    busid.len() <= 32
        && !bus.is_empty()
        && bus.bytes().all(|b| b.is_ascii_digit())
        && ports
            .split('.')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// What one connection holds, released when it ends.
struct Session {
    pid: u32,
    sid: String,
    ports: Vec<u32>,
    displays: HashMap<u64, Box<dyn Send>>,
}

pub(crate) struct Broker<A: Actions> {
    actions: A,
    users: Vec<String>,
    /// Every port attached for anyone, for detaching them all when the service stops.
    attached: Mutex<HashSet<u32>>,
    next_display: Mutex<u64>,
}

impl<A: Actions> Broker<A> {
    pub fn new(actions: A, users: Vec<String>) -> Self {
        Broker {
            actions,
            users,
            attached: Mutex::new(HashSet::new()),
            next_display: Mutex::new(1),
        }
    }

    fn handle(&self, session: &mut Session, request: Request) -> Reply {
        match request {
            Request::Hello => Reply {
                version: Some(VERSION),
                ..Reply::ok()
            },
            Request::UsbAttach { tcp_port, busid } => {
                if !valid_busid(&busid) {
                    return Reply::refused(format!("{busid:?} is not a USB/IP bus id"));
                }
                if session.ports.len() >= MAX_PORTS {
                    return Reply::refused(format!("a connection may hold {MAX_PORTS} ports"));
                }
                match self.actions.listener(tcp_port) {
                    Some(pid) if pid == session.pid => {}
                    _ => {
                        return Reply::refused(format!(
                            "nothing of the client's listens on 127.0.0.1:{tcp_port}"
                        ))
                    }
                }
                match self.actions.attach(tcp_port, &busid) {
                    Ok(port) => {
                        session.ports.push(port);
                        self.attached
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(port);
                        Reply {
                            usbip_port: Some(port),
                            ..Reply::ok()
                        }
                    }
                    Err(e) => Reply::failed(e),
                }
            }
            Request::UsbDetach { usbip_port } => {
                let Some(at) = session.ports.iter().position(|p| *p == usbip_port) else {
                    return Reply::refused(format!(
                        "port {usbip_port} is not one this connection attached"
                    ));
                };
                let result = self.actions.detach(usbip_port);
                // Gone either way: a failed detach is a device that already left.
                session.ports.remove(at);
                self.attached
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&usbip_port);
                match result {
                    Ok(()) => Reply::ok(),
                    Err(e) => Reply::failed(e),
                }
            }
            Request::DisplayCreate { serial, name, mode } => {
                if session.displays.len() >= MAX_DISPLAYS {
                    return Reply::refused(format!(
                        "a connection may hold {MAX_DISPLAYS} displays"
                    ));
                }
                // The same bounds a plug's --size and --refresh pass.
                let size = format!("{}x{}", mode.width, mode.height);
                let mode = match DisplayMode::parse(Some(&size), Some(mode.refresh)) {
                    Ok(m) => m,
                    Err(e) => return Reply::refused(e.message),
                };
                let name: String = name.chars().filter(|c| !c.is_control()).take(128).collect();
                match self
                    .actions
                    .create_display(&serial, &name, mode, &session.sid)
                {
                    Ok((device, section, instance_id)) => {
                        let id = {
                            let mut next =
                                self.next_display.lock().unwrap_or_else(|e| e.into_inner());
                            *next += 1;
                            *next - 1
                        };
                        session.displays.insert(id, device);
                        Reply {
                            id: Some(id),
                            section: Some(section),
                            instance_id: Some(instance_id),
                            ..Reply::ok()
                        }
                    }
                    Err(e) => Reply::failed(e),
                }
            }
            Request::DisplayRemove { id } => match session.displays.remove(&id) {
                Some(device) => {
                    drop(device);
                    Reply::ok()
                }
                None => Reply::refused(format!("display {id} is not one this connection created")),
            },
        }
    }

    fn release(&self, session: &mut Session) {
        for port in session.ports.drain(..) {
            let _ = self.actions.detach(port);
            self.attached
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&port);
        }
        session.displays.clear();
    }

    /// Serve one connection until it ends, then release what it made. `pid` and `sid` are
    /// the connecting process's, from the pipe and its token.
    pub fn serve<S: Read + Write>(&self, stream: S, pid: u32, sid: String) {
        let mut session = Session {
            pid,
            sid,
            ports: Vec::new(),
            displays: HashMap::new(),
        };
        let allowed = self
            .users
            .iter()
            .any(|u| u.eq_ignore_ascii_case(&session.sid));
        let mut reader = BufReader::new(stream);
        loop {
            let mut line = String::new();
            match (&mut reader).take(MAX_LINE).read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            if !line.ends_with('\n') {
                break;
            }
            let reply = if !allowed {
                Reply::refused(format!(
                    "{} is not a user setup named for the broker",
                    session.sid
                ))
            } else {
                match serde_json::from_str::<Request>(&line) {
                    Ok(request) => self.handle(&mut session, request),
                    Err(e) => Reply::refused(format!("not a request: {e}")),
                }
            };
            let mut text =
                serde_json::to_string(&reply).unwrap_or_else(|_| r#"{"ok":false}"#.into());
            text.push('\n');
            let out = reader.get_mut();
            if out
                .write_all(text.as_bytes())
                .and_then(|_| out.flush())
                .is_err()
            {
                break;
            }
        }
        self.release(&mut session);
    }

    /// Detach every port still attached, for a stopping service. Displays go with the process.
    pub fn release_all(&self) {
        let ports: Vec<u32> = self
            .attached
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .collect();
        for port in ports {
            let _ = self.actions.detach(port);
        }
    }
}

/// The pipe's security descriptor: full control for SYSTEM, Administrators and the pipe's
/// owner (the token that made it: SYSTEM for the service), which making the next instance
/// needs; read, write data and synchronize (0x12019B: FILE_GENERIC_READ | FILE_GENERIC_WRITE
/// without FILE_APPEND_DATA, which on a pipe is FILE_CREATE_PIPE_INSTANCE) for each user.
fn pipe_sddl(users: &[String]) -> String {
    let mut sddl = String::from("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)");
    for sid in users {
        if sid.starts_with("S-1-")
            && sid
                .bytes()
                .all(|b| b.is_ascii_digit() || b == b'-' || b == b'S')
        {
            sddl.push_str(&format!("(A;;0x12019B;;;{sid})"));
        }
    }
    sddl
}

/// One server instance of the pipe. The first is created with FILE_FLAG_FIRST_PIPE_INSTANCE.
fn pipe_instance(name: &str, sddl: &str, first: bool) -> Result<HANDLE> {
    let (name_w, sddl_w) = (sys::wide(name), sys::wide(sddl));
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the descriptor is allocated by the conversion and freed after CreateNamedPipeW,
    // which copies it.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl_w.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
        .map_err(|e| Error::internal(format!("the broker pipe's security descriptor: {e}")))?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        let mut mode = PIPE_ACCESS_DUPLEX;
        if first {
            mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        let handle = CreateNamedPipeW(
            PCWSTR(name_w.as_ptr()),
            mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            4096,
            4096,
            0,
            Some(&attributes),
        );
        let _ = LocalFree(HLOCAL(sd.0));
        if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
            let e = std::io::Error::last_os_error();
            return Err(Error::from_io(&format!("creating the pipe {name}"), &e));
        }
        Ok(handle)
    }
}

/// The user SID of process `pid`.
fn process_sid(pid: u32) -> Option<String> {
    // SAFETY: a query-only handle, closed before returning.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let sid = sys::process_user_sid(process);
        let _ = CloseHandle(process);
        sid
    }
}

/// Accept connections on `name` forever, a thread each. The next instance is made before a
/// connected one is handed off, so the name never lapses: a lapse would let another process
/// make the pipe anew, as its first instance.
pub(crate) fn listen<A: Actions>(broker: Arc<Broker<A>>, name: &str) -> Result<()> {
    let sddl = pipe_sddl(&broker.users);
    let mut waiting = pipe_instance(name, &sddl, true)?;
    loop {
        // SAFETY: a blocking connect on an instance of ours.
        let connected = unsafe { ConnectNamedPipe(waiting, None) };
        let next = pipe_instance(name, &sddl, false);
        let handle = waiting;
        match connected {
            Err(e) if e.code() != ERROR_PIPE_CONNECTED.to_hresult() => {
                // SAFETY: the instance is ours and unused.
                unsafe {
                    let _ = CloseHandle(handle);
                }
            }
            _ => {
                let mut pid = 0u32;
                // SAFETY: an out-parameter on a connected instance.
                let _ = unsafe { GetNamedPipeClientProcessId(handle, &mut pid) };
                // SAFETY: the handle is a connected pipe instance, owned by the File from here on.
                let stream = unsafe { File::from_raw_handle(handle.0) };
                let broker = broker.clone();
                std::thread::spawn(move || {
                    let sid = process_sid(pid).unwrap_or_default();
                    broker.serve(stream, pid, sid);
                });
            }
        }
        // The connection in hand is served even when no next instance could be made.
        waiting = next?;
    }
}

// ----- The service -----

static STATUS: Mutex<Option<isize>> = Mutex::new(None);
static STOP: (Mutex<bool>, std::sync::Condvar) = (Mutex::new(false), std::sync::Condvar::new());

fn report(state: SERVICE_STATUS_CURRENT_STATE, exit: u32) {
    let Some(handle) = *STATUS.lock().unwrap_or_else(|e| e.into_inner()) else {
        return;
    };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        },
        dwWin32ExitCode: exit,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: if state == SERVICE_RUNNING || state == SERVICE_STOPPED {
            0
        } else {
            10_000
        },
    };
    // SAFETY: the handle RegisterServiceCtrlHandlerExW returned, valid for the service's life.
    let _ = unsafe { SetServiceStatus(SERVICE_STATUS_HANDLE(handle as *mut c_void), &status) };
}

unsafe extern "system" fn control(
    control: u32,
    _event: u32,
    _data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            report(SERVICE_STOP_PENDING, 0);
            *STOP.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
            STOP.1.notify_all();
            0
        }
        SERVICE_CONTROL_INTERROGATE => 0,
        // ERROR_CALL_NOT_IMPLEMENTED
        _ => 120,
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let name = sys::wide(SERVICE);
    // SAFETY: the name outlives the call; `control` is a plain function.
    let Ok(handle) =
        (unsafe { RegisterServiceCtrlHandlerExW(PCWSTR(name.as_ptr()), Some(control), None) })
    else {
        return;
    };
    *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle.0 as isize);
    report(SERVICE_START_PENDING, 0);
    let broker = Arc::new(Broker::new(Native, users()));
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    {
        let broker = broker.clone();
        std::thread::spawn(move || {
            // Returns only when it cannot make an instance: at the start (someone holds the
            // name), or later. Either way the service stops rather than run deaf.
            let result = listen(broker, PIPE);
            let _ = started_tx.send(result);
            *STOP.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
            STOP.1.notify_all();
        });
    }
    // A pipe that could not be made fails the start; otherwise the listener is up.
    if let Ok(Err(_)) = started_rx.recv_timeout(std::time::Duration::from_millis(500)) {
        // ERROR_PIPE_BUSY: someone holds the name.
        report(SERVICE_STOPPED, 231);
        return;
    }
    report(SERVICE_RUNNING, 0);
    let mut stop = STOP.0.lock().unwrap_or_else(|e| e.into_inner());
    while !*stop {
        stop = STOP.1.wait(stop).unwrap_or_else(|e| e.into_inner());
    }
    drop(stop);
    broker.release_all();
    report(SERVICE_STOPPED, 0);
}

/// Where setup installs the service's copy of agent-hardware.exe, under Program Files, where
/// only administrators can write: the service runs it as SYSTEM.
pub fn installed_exe() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("ProgramW6432").or_else(|| std::env::var_os("ProgramFiles"))?;
    Some(std::path::PathBuf::from(base).join(r"agent-hardware\broker\agent-hardware.exe"))
}

/// Whether the service is registered with Windows.
pub fn registered() -> bool {
    sys::reg_string(
        &format!(r"SYSTEM\CurrentControlSet\Services\{SERVICE}"),
        "ImagePath",
    )
    .is_some()
}

/// Whether the service is running.
pub fn running() -> bool {
    service_pid().is_some()
}

/// The users setup named, from the service's parameters.
pub fn users() -> Vec<String> {
    sys::reg_multi_string(PARAMETERS, USERS).unwrap_or_default()
}

/// `agent-hardware broker`: run as the service. Returns when the service stops, or at once
/// with an error when not started by the Service Control Manager.
pub fn run_service() -> Result<()> {
    let mut name = sys::wide(SERVICE);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(name.as_mut_ptr()),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    // SAFETY: the table and the name it points at outlive the dispatcher, which returns when
    // the service stops.
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }.map_err(|e| {
        Error::new(
            ErrorCode::InvalidArgs,
            format!("the broker runs as the {SERVICE} service, started by Windows ({e})"),
        )
        .with_fix("`agent-hardware setup`, elevated, installs and starts it")
    })
}

// ----- The client, in the daemon -----

/// The service's process id while it runs.
fn service_pid() -> Option<u32> {
    let name = sys::wide(SERVICE);
    // SAFETY: handles opened here are closed here; the status is read into a buffer its size.
    unsafe {
        let manager = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT).ok()?;
        let service = OpenServiceW(manager, PCWSTR(name.as_ptr()), SERVICE_QUERY_STATUS);
        let result = service.ok().and_then(|service| {
            let mut status = SERVICE_STATUS_PROCESS::default();
            let mut needed = 0u32;
            let bytes = std::slice::from_raw_parts_mut(
                &mut status as *mut _ as *mut u8,
                std::mem::size_of::<SERVICE_STATUS_PROCESS>(),
            );
            let ok =
                QueryServiceStatusEx(service, SC_STATUS_PROCESS_INFO, Some(bytes), &mut needed)
                    .is_ok();
            let _ = CloseServiceHandle(service);
            (ok && status.dwCurrentState == SERVICE_RUNNING && status.dwProcessId != 0)
                .then_some(status.dwProcessId)
        });
        let _ = CloseServiceHandle(manager);
        result
    }
}

/// Whether the broker can act for this process: the service runs, and lists this user.
pub fn available() -> bool {
    let Some(sid) = sys::user_sid() else {
        return false;
    };
    service_pid().is_some() && users().iter().any(|u| u.eq_ignore_ascii_case(&sid))
}

/// Why the broker cannot act for this process, in words; `None` when it can.
pub fn unavailable() -> Option<String> {
    if service_pid().is_none() {
        return Some(format!(
            "the {SERVICE} service, which does it for unelevated daemons, is not running"
        ));
    }
    let sid = sys::user_sid()?;
    if !users().iter().any(|u| u.eq_ignore_ascii_case(&sid)) {
        return Some(format!("the {SERVICE} service does not serve this user ({sid}); setup adds the user who runs it"));
    }
    None
}

struct Connection {
    reader: BufReader<File>,
}

static CONNECTION: Mutex<Option<Connection>> = Mutex::new(None);

fn connect(name: &str, server_pid: Option<u32>) -> Result<Connection> {
    let wide = sys::wide(name);
    // SAFETY: a plain open; the handle is owned by the File from here on.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_GENERIC_READ.0 | FILE_WRITE_DATA.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(SECURITY_SQOS_PRESENT.0 | SECURITY_IDENTIFICATION.0),
            HANDLE::default(),
        )
    }
    .map_err(|e| {
        Error::new(
            ErrorCode::BackendUnavailable,
            format!("connecting to the {SERVICE} service: {e}"),
        )
    })?;
    // SAFETY: the handle was just opened and is owned by nothing else.
    let file = unsafe { File::from_raw_handle(handle.0) };
    if let Some(expected) = server_pid {
        let mut pid = 0u32;
        // SAFETY: an out-parameter on the open pipe.
        let _ = unsafe { GetNamedPipeServerProcessId(handle, &mut pid) };
        if pid != expected {
            return Err(Error::new(
                ErrorCode::BackendUnavailable,
                format!(
                    "the pipe {name} is not the {SERVICE} service's (its server is process {pid})"
                ),
            ));
        }
    }
    Ok(Connection {
        reader: BufReader::new(file),
    })
}

fn exchange(connection: &mut Connection, request: &Request) -> std::io::Result<Reply> {
    let mut text = serde_json::to_string(request).map_err(std::io::Error::other)?;
    text.push('\n');
    let file = connection.reader.get_mut();
    file.write_all(text.as_bytes())?;
    file.flush()?;
    let mut line = String::new();
    if connection.reader.read_line(&mut line)? == 0 {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    serde_json::from_str(&line).map_err(std::io::Error::other)
}

/// Send a request on this daemon's connection to the service, connecting on first use. A
/// broken connection is dropped, not retried: what it held went with it.
pub(crate) fn request(request: &Request) -> Result<Reply> {
    let mut slot = CONNECTION.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        let pid = service_pid().ok_or_else(|| {
            Error::new(
                ErrorCode::BackendUnavailable,
                format!("the {SERVICE} service is not running"),
            )
        })?;
        *slot = Some(connect(PIPE, Some(pid))?);
    }
    let connection = slot.as_mut().expect("connected above");
    match exchange(connection, request) {
        Ok(reply) => Ok(reply),
        Err(e) => {
            *slot = None;
            Err(Error::new(
                ErrorCode::BackendUnavailable,
                format!("the {SERVICE} service went away: {e}"),
            ))
        }
    }
}

/// A reply's failure as an error: refused requests are this daemon's mistake, failures the
/// device's.
pub(crate) fn check(reply: Reply, doing: &str) -> Result<Reply> {
    if reply.ok {
        return Ok(reply);
    }
    let message = format!(
        "{doing}: the {SERVICE} service said: {}",
        reply.error.unwrap_or_default()
    );
    Err(if reply.refused {
        Error::new(ErrorCode::PermissionDenied, message)
    } else {
        Error::internal(message)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[derive(Default)]
    struct Fake {
        listener_pid: AtomicU32,
        detached: Mutex<Vec<u32>>,
        removed: Arc<Mutex<Vec<String>>>,
        readers: Mutex<Vec<String>>,
    }

    struct Removal(String, Arc<Mutex<Vec<String>>>);

    impl Drop for Removal {
        fn drop(&mut self) {
            self.1.lock().unwrap().push(self.0.clone());
        }
    }

    impl Actions for Arc<Fake> {
        fn attach(&self, tcp_port: u16, _busid: &str) -> std::result::Result<u32, String> {
            Ok(u32::from(tcp_port) % 100)
        }
        fn detach(&self, usbip_port: u32) -> std::result::Result<(), String> {
            self.detached.lock().unwrap().push(usbip_port);
            Ok(())
        }
        fn create_display(
            &self,
            serial: &str,
            _name: &str,
            _mode: DisplayMode,
            reader: &str,
        ) -> std::result::Result<Display, String> {
            self.readers.lock().unwrap().push(reader.to_string());
            Ok((
                Box::new(Removal(serial.to_string(), self.removed.clone())),
                format!("section-{serial}"),
                format!("SWD\\X\\{serial}"),
            ))
        }
        fn listener(&self, _port: u16) -> Option<u32> {
            Some(self.listener_pid.load(Ordering::SeqCst))
        }
    }

    /// A conversation: requests in, replies out, as `serve` sees a pipe.
    struct Script {
        input: std::io::Cursor<Vec<u8>>,
        output: Vec<u8>,
    }

    impl Read for Script {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.input.read(buf)
        }
    }

    impl Write for Script {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.output.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn converse(
        broker: &Broker<Arc<Fake>>,
        pid: u32,
        sid: &str,
        requests: &[Request],
    ) -> Vec<Reply> {
        let mut input = String::new();
        for r in requests {
            input.push_str(&serde_json::to_string(r).unwrap());
            input.push('\n');
        }
        let mut script = Script {
            input: std::io::Cursor::new(input.into_bytes()),
            output: Vec::new(),
        };
        broker.serve(&mut script, pid, sid.to_string());
        String::from_utf8(script.output)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    const ME: &str = "S-1-5-21-1-2-3-1001";

    fn broker() -> (Broker<Arc<Fake>>, Arc<Fake>) {
        let fake = Arc::new(Fake::default());
        (Broker::new(fake.clone(), vec![ME.to_string()]), fake)
    }

    #[test]
    fn a_user_setup_did_not_name_is_refused_everything() {
        let (broker, fake) = broker();
        fake.listener_pid.store(7, Ordering::SeqCst);
        let replies = converse(
            &broker,
            7,
            "S-1-5-21-9-9-9-1002",
            &[
                Request::Hello,
                Request::UsbAttach {
                    tcp_port: 5001,
                    busid: "1-2".into(),
                },
            ],
        );
        assert!(replies.iter().all(|r| !r.ok && r.refused), "{replies:?}");
    }

    #[test]
    fn an_attach_must_point_at_the_clients_own_listener() {
        let (broker, fake) = broker();
        fake.listener_pid.store(8, Ordering::SeqCst);
        let replies = converse(
            &broker,
            7,
            ME,
            &[Request::UsbAttach {
                tcp_port: 5001,
                busid: "1-2".into(),
            }],
        );
        assert!(replies[0].refused, "another process's listener");
        fake.listener_pid.store(7, Ordering::SeqCst);
        let replies = converse(
            &broker,
            7,
            ME,
            &[Request::UsbAttach {
                tcp_port: 5001,
                busid: "1-2; calc".into(),
            }],
        );
        assert!(replies[0].refused, "a busid that is not one");
        let replies = converse(
            &broker,
            7,
            ME,
            &[
                Request::Hello,
                Request::UsbAttach {
                    tcp_port: 5001,
                    busid: "1-2".into(),
                },
            ],
        );
        assert_eq!(replies[0].version, Some(VERSION));
        assert_eq!(replies[1].usbip_port, Some(1));
    }

    #[test]
    fn a_connection_detaches_only_its_own_ports_and_releases_them_when_it_ends() {
        let (broker, fake) = broker();
        fake.listener_pid.store(7, Ordering::SeqCst);
        let replies = converse(
            &broker,
            7,
            ME,
            &[
                Request::UsbAttach {
                    tcp_port: 5003,
                    busid: "1-2".into(),
                },
                Request::UsbAttach {
                    tcp_port: 5004,
                    busid: "1-2".into(),
                },
                Request::UsbDetach { usbip_port: 9 },
                Request::UsbDetach { usbip_port: 3 },
            ],
        );
        assert!(replies[2].refused, "port 9 is not this connection's");
        assert!(replies[3].ok);
        // 3 by request, then 4 when the connection ended.
        assert_eq!(*fake.detached.lock().unwrap(), vec![3, 4]);
        assert!(broker.attached.lock().unwrap().is_empty());
    }

    #[test]
    fn displays_are_read_by_the_connecting_user_and_go_with_the_connection() {
        let (broker, fake) = broker();
        let mode = DisplayMode {
            width: 1280,
            height: 800,
            refresh: 60,
        };
        let replies = converse(
            &broker,
            7,
            ME,
            &[
                Request::DisplayCreate {
                    serial: "a".into(),
                    name: "A\u{7}".into(),
                    mode,
                },
                Request::DisplayCreate {
                    serial: "b".into(),
                    name: "B".into(),
                    mode,
                },
                Request::DisplayRemove { id: 1 },
                Request::DisplayRemove { id: 1 },
                Request::DisplayCreate {
                    serial: "c".into(),
                    name: "C".into(),
                    mode: DisplayMode {
                        width: 1,
                        height: 1,
                        refresh: 60,
                    },
                },
            ],
        );
        assert_eq!(
            (replies[0].id, replies[0].section.as_deref()),
            (Some(1), Some("section-a"))
        );
        assert!(replies[2].ok && replies[3].refused, "removed once");
        assert!(replies[4].refused, "a mode a plug would refuse");
        assert_eq!(*fake.readers.lock().unwrap(), vec![ME, ME]);
        assert_eq!(
            *fake.removed.lock().unwrap(),
            vec!["a", "b"],
            "a by request, b when the connection ended"
        );
    }

    #[test]
    fn garbage_is_refused_and_an_unterminated_line_ends_the_connection() {
        let (broker, _) = broker();
        let mut script = Script {
            input: std::io::Cursor::new(b"{\"op\":\"format_disk\"}\n{\"op\":\"hello\"}".to_vec()),
            output: Vec::new(),
        };
        broker.serve(&mut script, 7, ME.to_string());
        let replies: Vec<Reply> = String::from_utf8(script.output)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(replies.len(), 1);
        assert!(replies[0].refused);
    }

    #[test]
    fn busids_are_checked() {
        assert!(valid_busid("1-2") && valid_busid("3-1.4.2"));
        assert!(
            !valid_busid("1-")
                && !valid_busid("-2")
                && !valid_busid("1-2 ")
                && !valid_busid("a-b")
                && !valid_busid("12")
        );
    }

    #[test]
    fn the_pipe_grants_users_no_pipe_creation_and_drops_what_is_not_a_sid() {
        let sddl = pipe_sddl(&[ME.to_string(), "S-1-5-21-1)(A;;GA;;;WD".to_string()]);
        assert_eq!(
            sddl,
            format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;0x12019B;;;{ME})")
        );
        assert_eq!(
            0x12019B & 0x4,
            0,
            "FILE_APPEND_DATA, which is FILE_CREATE_PIPE_INSTANCE on a pipe"
        );
    }

    #[test]
    fn a_real_pipe_carries_the_conversation_and_checks_who_serves_it() {
        let name = format!(
            r"\\.\pipe\agent-hardware-broker-test-{}",
            std::process::id()
        );
        let me = sys::user_sid().unwrap();
        let fake = Arc::new(Fake::default());
        fake.listener_pid
            .store(std::process::id(), Ordering::SeqCst);
        let broker = Arc::new(Broker::new(fake.clone(), vec![me]));
        {
            let (broker, name) = (broker.clone(), name.clone());
            std::thread::spawn(move || listen(broker, &name));
        }
        let mut connection = sys::wait_for(std::time::Duration::from_secs(5), || {
            connect(&name, Some(std::process::id())).ok()
        })
        .expect("connected");
        let reply = exchange(
            &mut connection,
            &Request::UsbAttach {
                tcp_port: 5007,
                busid: "1-2".into(),
            },
        )
        .unwrap();
        assert_eq!(reply.usbip_port, Some(7));
        drop(connection);
        // The connection's end detaches what it attached.
        assert!(sys::wait_for(std::time::Duration::from_secs(5), || (fake
            .detached
            .lock()
            .unwrap()
            .as_slice()
            == [7])
        .then_some(()))
        .is_some());
        // A server that is not the expected process is refused.
        assert!(connect(&name, Some(1)).is_err());
        // And a second server for the same name cannot be made first-instance.
        assert!(pipe_instance(&name, "D:P(A;;GA;;;SY)", true).is_err());
    }
}
