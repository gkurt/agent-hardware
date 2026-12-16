//! What every Windows backend shares: the platform probe, elevation, polling, and finding a
//! device in the PnP tree (Configuration Manager, `cfgmgr32`) by its instance id.

use serde_json::{json, Value};
use std::time::{Duration, Instant};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Child, CM_Get_DevNode_Registry_PropertyW, CM_Get_DevNode_Status, CM_Get_Device_IDW,
    CM_Get_Device_ID_ListW, CM_Get_Device_ID_List_SizeW, CM_Get_Sibling, CM_Locate_DevNodeW,
    CM_DEVNODE_STATUS_FLAGS, CM_DRP_CLASS, CM_DRP_DEVICEDESC, CM_DRP_FRIENDLYNAME, CM_DRP_SERVICE,
    CM_GETIDLIST_FILTER_ENUMERATOR, CM_GETIDLIST_FILTER_PRESENT, CM_LOCATE_DEVNODE_NORMAL, CM_PROB,
    CONFIGRET, CR_SUCCESS, DN_STARTED,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// What the OS is, for `status`.
pub fn platform() -> Value {
    let (major, minor, build) = version();
    json!({
        "os": "windows",
        "version": format!("{major}.{minor}.{build}"),
        // Windows 11 kept major version 10; build 22000 is its first.
        "windows11": major == 10 && build >= 22000,
        "elevated": elevated(),
        // Whether the broker service plugs usb and idd devices for this user, unelevated.
        "broker": crate::broker::unavailable().is_none(),
        "arch": std::env::consts::ARCH,
    })
}

/// The OS version. Read from the registry: unlike `GetVersionEx` it is not shimmed by the
/// application's manifest, and it needs no undocumented ntdll import.
fn version() -> (u32, u32, u32) {
    let key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let major = reg_dword(key, "CurrentMajorVersionNumber").unwrap_or(10);
    let minor = reg_dword(key, "CurrentMinorVersionNumber").unwrap_or(0);
    let build = reg_string(key, "CurrentBuildNumber")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (major, minor, build)
}

/// Whether the Windows Hypervisor Platform is on, which QEMU's WHPX accelerator is a client
/// of: WinHvPlatform.dll is in System32 only when that optional feature is.
pub fn whpx() -> bool {
    use windows::core::w;
    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
    // SAFETY: loading a system DLL by name from System32 and freeing it again.
    match unsafe { LoadLibraryExW(w!("WinHvPlatform.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) } {
        Ok(module) => {
            // SAFETY: the module was loaded just above.
            let _ = unsafe { FreeLibrary(module) };
            true
        }
        Err(_) => false,
    }
}

/// What Windows does on battery at its critical level, from the active power plan's battery
/// settings (`powercfg /query SCHEME_CURRENT SUB_BATTERY`): none when the action is "do
/// nothing" or the plan cannot be read. A USB battery is the system battery to Windows, so
/// at that level Windows acts on this computer.
pub fn critical_battery() -> Option<agent_hardware_core::CriticalPolicy> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::System::Power::{PowerGetActiveScheme, PowerReadDCValueIndex};
    use windows::Win32::System::Registry::HKEY;
    // SUB_BATTERY, BATLEVELCRIT and BATACTIONCRIT, as powercfg names them.
    const BATTERY: GUID = GUID::from_u128(0xe73a048d_bf27_4f12_9731_8b2076e8891f);
    const CRITICAL_LEVEL: GUID = GUID::from_u128(0x9a66d8d7_4ff7_4ef9_b5a2_5a326ca2a469);
    const CRITICAL_ACTION: GUID = GUID::from_u128(0x637ea02f_bbcb_4015_8e2c_a1c7b9c0b546);
    // SAFETY: the scheme GUID PowerGetActiveScheme allocates is read, then freed with
    // LocalFree as its documentation says; the reads write one u32 each.
    unsafe {
        let mut scheme: *mut GUID = std::ptr::null_mut();
        if PowerGetActiveScheme(HKEY::default(), &mut scheme).is_err() || scheme.is_null() {
            return None;
        }
        let read = |setting: &GUID| {
            let mut value = 0u32;
            (PowerReadDCValueIndex(
                HKEY::default(),
                Some(scheme),
                Some(&BATTERY),
                Some(setting),
                &mut value,
            ) == 0)
                .then_some(value)
        };
        let (level, action) = (read(&CRITICAL_LEVEL), read(&CRITICAL_ACTION));
        let _ = LocalFree(HLOCAL(scheme.cast()));
        let action = match action? {
            0 => return None,
            1 => "sleep",
            2 => "hibernate",
            3 => "shut down",
            other => return Some(policy(level?, format!("action {other}"))),
        };
        Some(policy(level?, action.to_string()))
    }
}

fn policy(level: u32, action: String) -> agent_hardware_core::CriticalPolicy {
    agent_hardware_core::CriticalPolicy {
        level: level.min(100) as u8,
        minutes: None,
        action,
        source: "the power plan's critical battery level and action (Power Options, or powercfg /query SCHEME_CURRENT SUB_BATTERY)".into(),
    }
}

/// Whether this process runs with an administrator's full token.
pub fn elevated() -> bool {
    // SAFETY: plain token queries on our own process; the handle is closed before returning.
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

/// Poll `probe` until it yields or `limit` passes. PnP binds drivers asynchronously after a
/// device arrives, so its children (a COM port, a disk) appear a little after it does.
pub fn wait_for<T>(limit: Duration, mut probe: impl FnMut() -> Option<T>) -> Option<T> {
    let start = Instant::now();
    loop {
        if let Some(v) = probe() {
            return Some(v);
        }
        if start.elapsed() >= limit {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// A REG_DWORD under HKEY_LOCAL_MACHINE.
pub fn reg_dword(key: &str, value: &str) -> Option<u32> {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD};
    let (k, v) = (wide(key), wide(value));
    let mut data = 0u32;
    let mut len = 4u32;
    // SAFETY: the buffers outlive the call and `len` is the size of `data`.
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(k.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut _ as *mut _),
            Some(&mut len),
        )
    };
    r.is_ok().then_some(data)
}

/// A REG_SZ under HKEY_LOCAL_MACHINE.
pub fn reg_string(key: &str, value: &str) -> Option<String> {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    let (k, v) = (wide(key), wide(value));
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: `len` is the byte size of `buf`, which outlives the call.
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(k.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut len),
        )
    };
    r.is_ok().then(|| from_wide(&buf))
}

/// A REG_MULTI_SZ under HKEY_LOCAL_MACHINE, as its strings.
pub fn reg_multi_string(key: &str, value: &str) -> Option<Vec<String>> {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_MULTI_SZ};
    let (k, v) = (wide(key), wide(value));
    let mut len = 0u32;
    // SAFETY: a size query, then a read into a buffer of that size, which outlives the call.
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(k.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_REG_MULTI_SZ,
            None,
            None,
            Some(&mut len),
        )
        .ok()
        .ok()?;
        let mut buf = vec![0u16; (len as usize).div_ceil(2) + 1];
        len = (buf.len() * 2) as u32;
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(k.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_REG_MULTI_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut len),
        )
        .ok()
        .ok()?;
        buf.truncate(len as usize / 2);
        Some(
            buf.split(|&c| c == 0)
                .filter(|s| !s.is_empty())
                .map(String::from_utf16_lossy)
                .collect(),
        )
    }
}

/// The user SID of a process's token as `S-1-5-...`: the same whether the token is elevated
/// or not. `process` needs PROCESS_QUERY_LIMITED_INFORMATION.
pub fn process_user_sid(process: HANDLE) -> Option<String> {
    use std::ffi::c_void;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{TokenUser, TOKEN_USER};
    // SAFETY: token queries into a buffer of the size the first call asked for; the handle and
    // the string are freed before returning.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        // u64s, so the TOKEN_USER at its start is aligned.
        let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
        let got = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut c_void),
            len,
            &mut len,
        );
        let _ = CloseHandle(token);
        got.ok()?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text).ok()?;
        let sid = text.to_string().ok();
        let _ = LocalFree(HLOCAL(text.0 as *mut c_void));
        sid
    }
}

/// This process's user SID.
pub fn user_sid() -> Option<String> {
    // SAFETY: the pseudo-handle needs no closing.
    process_user_sid(unsafe { GetCurrentProcess() })
}

/// Present devices under one enumerator that carry `hardware_id`, compared without case. A
/// root-enumerated device's instance id need not name it: one created by class (as usbip-win2
/// 0.9.8 creates its controller) is `ROOT\USB\0000`, its hardware id `ROOT\USBIP_WIN2\UDE`.
/// The id list is in the device's Enum key, which every user may read.
pub fn instances_with_hardware_id(enumerator: &str, hardware_id: &str) -> Vec<String> {
    instance_ids(enumerator)
        .into_iter()
        .filter(|id| {
            reg_multi_string(
                &format!(r"SYSTEM\CurrentControlSet\Enum\{id}"),
                "HardwareID",
            )
            .is_some_and(|ids| ids.iter().any(|h| h.eq_ignore_ascii_case(hardware_id)))
        })
        .collect()
}

/// The Bluetooth radios Windows has now, on any bus. Windows' Bluetooth stack gives each radio it
/// runs an interface, a UART or PCIe one's included; a USB radio that BthUSB has bound but not
/// started has none, so those are added.
pub fn bluetooth_radios() -> Vec<String> {
    const GUID_BTHPORT_DEVICE_INTERFACE: GUID =
        GUID::from_u128(0x0850302a_b344_4fda_9be9_90576b8d46f0);
    let mut radios: Vec<String> = instance_ids("USB")
        .into_iter()
        .filter(|id| {
            reg_string(&format!(r"SYSTEM\CurrentControlSet\Enum\{id}"), "Service")
                .is_some_and(|s| s.eq_ignore_ascii_case("BTHUSB"))
        })
        .collect();
    for path in interfaces(&GUID_BTHPORT_DEVICE_INTERFACE, None) {
        // `\\?\USB#VID_8087&PID_0033#5&...#{guid}`: the instance id, with # for \.
        let id = path
            .trim_start_matches(r"\\?\")
            .rsplit_once('#')
            .map_or(path.as_str(), |(id, _)| id)
            .replace('#', r"\");
        if !radios.iter().any(|r| r.eq_ignore_ascii_case(&id)) {
            radios.push(id);
        }
    }
    radios
}

/// Present device instance ids under one enumerator (`USB`, `ROOT`, `SWD`, ...).
pub fn instance_ids(enumerator: &str) -> Vec<String> {
    let filter = wide(enumerator);
    let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
    // The list can grow between the size query and the read; retry a few times.
    for _ in 0..4 {
        let mut len = 0u32;
        // SAFETY: `filter` is NUL-terminated and outlives the call.
        if unsafe { CM_Get_Device_ID_List_SizeW(&mut len, PCWSTR(filter.as_ptr()), flags) }
            != CR_SUCCESS
        {
            return Vec::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        // SAFETY: `buf` holds `len` characters as the size query asked for.
        let r = unsafe { CM_Get_Device_ID_ListW(PCWSTR(filter.as_ptr()), &mut buf, flags) };
        if r == CR_SUCCESS {
            return buf
                .split(|&c| c == 0)
                .filter(|s| !s.is_empty())
                .map(String::from_utf16_lossy)
                .collect();
        }
    }
    Vec::new()
}

/// One node of the PnP tree, as `details` reports it.
#[derive(Debug, Clone)]
pub struct Node {
    pub instance_id: String,
    pub class: Option<String>,
    pub name: Option<String>,
    /// The driver service bound to it (`HidUsb`, `usbser`, `USBSTOR`, `usbvideo`, ...).
    pub service: Option<String>,
    pub started: bool,
    /// The Device Manager problem code (28: no driver; 10: cannot start), if not started.
    pub problem: Option<u32>,
    pub children: Vec<Node>,
}

impl Node {
    pub fn to_json(&self) -> Value {
        let mut v = json!({ "instance_id": self.instance_id, "class": self.class, "name": self.name, "service": self.service, "started": self.started });
        if let Some(p) = self.problem {
            v["problem"] = json!(p);
        }
        if !self.children.is_empty() {
            v["children"] = Value::Array(self.children.iter().map(Node::to_json).collect());
        }
        v
    }

    /// This node and every descendant, depth first.
    pub fn walk(&self) -> Vec<&Node> {
        let mut out = vec![self];
        for c in &self.children {
            out.extend(c.walk());
        }
        out
    }
}

/// The node with this instance id and its subtree, if it is present.
pub fn node(instance_id: &str) -> Option<Node> {
    let id = wide(instance_id);
    let mut dev = 0u32;
    // SAFETY: `id` is NUL-terminated and outlives the call.
    let r = unsafe { CM_Locate_DevNodeW(&mut dev, PCWSTR(id.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) };
    (r == CR_SUCCESS).then(|| describe(dev, 0))
}

fn describe(dev: u32, depth: u32) -> Node {
    let mut status = CM_DEVNODE_STATUS_FLAGS(0);
    let mut problem = CM_PROB(0);
    // SAFETY: out-parameters for a devnode handle CM gave us.
    let r = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, dev, 0) };
    let started = r == CR_SUCCESS && status.0 & DN_STARTED.0 != 0;
    let mut children = Vec::new();
    if depth < 8 {
        let mut child = 0u32;
        // SAFETY: as above.
        if unsafe { CM_Get_Child(&mut child, dev, 0) } == CR_SUCCESS {
            loop {
                children.push(describe(child, depth + 1));
                let mut next = 0u32;
                // SAFETY: as above.
                if unsafe { CM_Get_Sibling(&mut next, child, 0) } != CR_SUCCESS {
                    break;
                }
                child = next;
            }
        }
    }
    Node {
        instance_id: device_id(dev).unwrap_or_default(),
        class: property(dev, CM_DRP_CLASS),
        name: property(dev, CM_DRP_FRIENDLYNAME).or_else(|| property(dev, CM_DRP_DEVICEDESC)),
        service: property(dev, CM_DRP_SERVICE),
        started,
        problem: (!started && problem.0 != 0).then_some(problem.0),
        children,
    }
}

fn device_id(dev: u32) -> Option<String> {
    let mut buf = vec![0u16; 512];
    // SAFETY: `buf` is writable for its length.
    let r: CONFIGRET = unsafe { CM_Get_Device_IDW(dev, &mut buf, 0) };
    (r == CR_SUCCESS).then(|| from_wide(&buf))
}

fn property(dev: u32, which: u32) -> Option<String> {
    let mut buf = vec![0u16; 512];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: `len` is the byte size of `buf`, which outlives the call.
    let r = unsafe {
        CM_Get_DevNode_Registry_PropertyW(
            dev,
            which,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            &mut len,
            0,
        )
    };
    let s = from_wide(&buf);
    (r == CR_SUCCESS && !s.is_empty()).then_some(s)
}

/// A device's registry value under `Enum\<instance id>\Device Parameters`: where class
/// drivers keep per-device settings such as a serial port's `PortName`.
pub fn device_parameter(instance_id: &str, value: &str) -> Option<String> {
    reg_string(
        &format!(r"SYSTEM\CurrentControlSet\Enum\{instance_id}\Device Parameters"),
        value,
    )
}

/// Run a program with no console window and return its exit status and output, the way
/// the backends drive usbip-win2's and com0com's command-line tools.
pub fn run(program: &std::path::Path, args: &[&str]) -> std::io::Result<(bool, String)> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok((out.status.success(), text))
}

/// The disk number (`\.\PhysicalDrive<n>`) of a disk device, from its disk interface
/// (`GUID_DEVINTERFACE_DISK`) and `IOCTL_STORAGE_GET_DEVICE_NUMBER`.
pub fn disk_number(instance_id: &str) -> Option<u32> {
    const GUID_DEVINTERFACE_DISK: GUID = GUID::from_u128(0x53f56307_b6bf_11d0_94f2_00a0c91efb8b);
    device_number(&wide(
        interfaces(&GUID_DEVINTERFACE_DISK, Some(instance_id)).first()?,
    ))
    .map(|(_, n)| n)
}

/// The paths of the device interfaces of `class` that are present: every device's, or one's.
fn interfaces(class: &GUID, instance_id: Option<&str>) -> Vec<String> {
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Get_Device_Interface_ListW, CM_Get_Device_Interface_List_SizeW,
        CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
    };
    let id = instance_id.map(wide);
    let id = id.as_ref().map_or(PCWSTR::null(), |i| PCWSTR(i.as_ptr()));
    let mut len = 0u32;
    // SAFETY: `id` is null or NUL-terminated and outlives both calls; `buf` holds `len` characters.
    let buf = unsafe {
        if CM_Get_Device_Interface_List_SizeW(
            &mut len,
            class,
            id,
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        ) != CR_SUCCESS
            || len <= 1
        {
            return Vec::new();
        }
        let mut buf = vec![0u16; len as usize];
        if CM_Get_Device_Interface_ListW(class, id, &mut buf, CM_GET_DEVICE_INTERFACE_LIST_PRESENT)
            != CR_SUCCESS
        {
            return Vec::new();
        }
        buf
    };
    buf.split(|&c| c == 0)
        .filter(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

/// The drive letters (`E:`) of volumes on disk `number`.
pub fn drive_letters(number: u32) -> Vec<String> {
    use windows::Win32::Storage::FileSystem::GetLogicalDrives;
    // SAFETY: no arguments.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("{}:", (b'A' + i) as char))
        .filter(|letter| {
            // The volume's device path, `\\.\E:`.
            let path = wide(&format!(r"\\.\{letter}"));
            // FILE_DEVICE_DISK: a CD-ROM's volume shares numbers with CD-ROM devices, not disks.
            device_number(&path).is_some_and(|(kind, n)| kind == 7 && n == number)
        })
        .collect()
}

/// `(DeviceType, DeviceNumber)` of a device path, opened with no access rights, which
/// `IOCTL_STORAGE_GET_DEVICE_NUMBER` does not need.
fn device_number(path: &[u16]) -> Option<(u32, u32)> {
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Ioctl::{IOCTL_STORAGE_GET_DEVICE_NUMBER, STORAGE_DEVICE_NUMBER};
    use windows::Win32::System::IO::DeviceIoControl;
    // SAFETY: `path` is NUL-terminated; the output buffer is a STORAGE_DEVICE_NUMBER of the
    // size passed; the handle is closed before returning.
    unsafe {
        let handle = CreateFileW(
            PCWSTR(path.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .ok()?;
        let mut number = STORAGE_DEVICE_NUMBER::default();
        let mut got = 0u32;
        let ok = DeviceIoControl(
            handle,
            IOCTL_STORAGE_GET_DEVICE_NUMBER,
            None,
            0,
            Some(&mut number as *mut _ as *mut _),
            std::mem::size_of::<STORAGE_DEVICE_NUMBER>() as u32,
            Some(&mut got),
            None,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        ok.then_some((number.DeviceType, number.DeviceNumber))
    }
}

/// The keyboard layout handle (HKL) keys typed now go through: the layout of the thread
/// that owns the foreground window, since Windows keeps an input language per thread and
/// translates keys with the receiving thread's. With no foreground window (a locked
/// screen), the layout new threads get: the user's default.
pub fn keyboard_layout() -> Option<u32> {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    // SAFETY: plain queries; a window that closes in between gives thread 0, which asks
    // for this thread's layout instead.
    let hkl = unsafe {
        let window = GetForegroundWindow();
        let thread = if window.is_invalid() {
            0
        } else {
            GetWindowThreadProcessId(window, None)
        };
        GetKeyboardLayout(thread)
    };
    // The handle's bits are the layout id; only its low 32 bits carry them.
    let id = hkl.0 as usize as u32;
    (id != 0).then_some(id)
}

/// Why input injected from this process would reach no app, if it would not: the session is
/// locked, or the secure desktop (UAC's prompt, Ctrl+Alt+Del) has the input, or this process
/// has no interactive desktop at all (a service). Only the desktop that has the input
/// takes injected input, and a user's process can open it only when it is their own.
pub fn input_desktop_blocked() -> Option<String> {
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_CONTROL_FLAGS,
        DESKTOP_READOBJECTS, UOI_NAME,
    };
    // SAFETY: the handle is closed below; the name is read into a buffer of the size passed.
    unsafe {
        let Ok(desk) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS)
        else {
            return Some("this process cannot reach the desktop that has the input: the session is locked, the secure desktop is up, or there is no interactive session".into());
        };
        let mut name = [0u16; 64];
        let read = GetUserObjectInformationW(
            HANDLE(desk.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            (name.len() * 2) as u32,
            None,
        );
        let _ = CloseDesktop(desk);
        if read.is_err() {
            return None;
        }
        let name = String::from_utf16_lossy(
            &name[..name.iter().position(|c| *c == 0).unwrap_or(name.len())],
        );
        (!name.eq_ignore_ascii_case("Default")).then(|| format!("the input desktop is {name}, not the user's (the session is locked or the secure desktop is up)"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bluetooth_radios_are_present_devices_listed_once() {
        // A radio found both as a USB device and by its interface is one radio.
        let radios = bluetooth_radios();
        println!("{radios:?}");
        for (i, r) in radios.iter().enumerate() {
            assert!(
                instance_ids(r.split('\\').next().unwrap())
                    .iter()
                    .any(|id| id.eq_ignore_ascii_case(r)),
                "{r} is no device"
            );
            assert!(
                !radios[..i].iter().any(|o| o.eq_ignore_ascii_case(r)),
                "{r} twice"
            );
        }
    }
}
