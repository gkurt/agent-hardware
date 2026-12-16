//! What the daemon asks of the OS beyond devices: the platform it reports, and a process's
//! start time, which tells a live daemon from a later process that reused its pid.

use serde_json::{json, Value};
use std::process::Command;

/// A `sysctl` string, such as `kern.osproductversion`.
fn sysctl(name: &str) -> Option<String> {
    let c = std::ffi::CString::new(name).ok()?;
    let mut len: libc::size_t = 0;
    // SAFETY: the first call asks for the length, the second fills a buffer of that length.
    unsafe {
        if libc::sysctlbyname(
            c.as_ptr(),
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            0,
        ) != 0
            || len == 0
        {
            return None;
        }
        let mut buf = vec![0u8; len];
        if libc::sysctlbyname(
            c.as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        ) != 0
        {
            return None;
        }
        buf.truncate(len);
        Some(
            String::from_utf8_lossy(&buf)
                .trim_end_matches('\0')
                .to_string(),
        )
    }
}

/// The IPv4 subnets this Mac routes, as `netstat -rn -f inet` lists them: what a network
/// adapter's subnet must stay clear of.
pub fn ipv4_routes() -> Vec<agent_hardware_core::Subnet> {
    let out = Command::new("/usr/sbin/netstat")
        .args(["-rn", "-f", "inet"])
        .output();
    out.map(|o| parse_routes(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

/// netstat's Destination column: `default`, an address, or a network with its trailing zero
/// octets left off (`192.168.1` is 192.168.1.0/24, `127` is 127.0.0.0/8) and its prefix
/// length when that is not what the octets given imply (`224.0.0/4`).
fn parse_routes(table: &str) -> Vec<agent_hardware_core::Subnet> {
    table
        .lines()
        .filter_map(|line| {
            let destination = line.split_whitespace().next()?;
            if destination == "default" {
                return Some(agent_hardware_core::Subnet::new(
                    std::net::Ipv4Addr::UNSPECIFIED,
                    0,
                ));
            }
            let (address, prefix) = match destination.split_once('/') {
                Some((a, p)) => (a, Some(p.parse::<u8>().ok().filter(|p| *p <= 32)?)),
                None => (destination, None),
            };
            let octets: Vec<u8> = address
                .split('.')
                .map(|o| o.parse().ok())
                .collect::<Option<_>>()?;
            if octets.is_empty() || octets.len() > 4 {
                return None;
            }
            let mut full = [0u8; 4];
            full[..octets.len()].copy_from_slice(&octets);
            let prefix = prefix.unwrap_or(8 * octets.len() as u8);
            Some(agent_hardware_core::Subnet::new(
                std::net::Ipv4Addr::from(full),
                prefix,
            ))
        })
        .collect()
}

/// What `status` reports under `platform`.
/// The interface the default route goes through, IPv4's or else IPv6's, as `route get`
/// reports it: where `--internet nat` pins its sockets.
pub fn default_interface() -> Option<String> {
    ["-inet", "-inet6"].iter().find_map(|family| {
        let out = Command::new("/sbin/route")
            .args(["-n", "get", family, "default"])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.lines().find_map(|l| {
            l.trim()
                .strip_prefix("interface:")
                .map(|n| n.trim().to_string())
        })
    })
}

pub fn platform() -> Value {
    let sip = Command::new("/usr/bin/csrutil")
        .arg("status")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("enabled"));
    json!({
        "os": "macos",
        "version": sysctl("kern.osproductversion"),
        "build": sysctl("kern.osversion"),
        "kernel": sysctl("kern.osrelease"),
        "arch": std::env::consts::ARCH,
        "sip": sip,
    })
}

/// A process's start time in microseconds since the epoch (proc_pidinfo's
/// PROC_PIDTBSDINFO), as a token that tells it from a later process with its pid.
pub fn process_started(pid: u32) -> Option<String> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: proc_pidinfo writes at most `size` bytes into `info`.
    let got = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    (got == size).then(|| {
        format!(
            "{}",
            info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec
        )
    })
}

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    static kTISPropertyInputSourceID: *const std::ffi::c_void;
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *const std::ffi::c_void;
    fn TISGetInputSourceProperty(
        source: *const std::ffi::c_void,
        key: *const std::ffi::c_void,
    ) -> *const std::ffi::c_void;
}

/// The id of the keyboard layout macOS reads keys through now
/// (`com.apple.keylayout.Turkish-QWERTY-PC`), which is what turns posted key codes into text.
pub fn keyboard_layout() -> Option<String> {
    // SAFETY: a +1 input source, whose id property is borrowed and copied before the source
    // goes; both are CoreFoundation objects.
    unsafe {
        let source = crate::cf::Owned::from_create(TISCopyCurrentKeyboardLayoutInputSource())?;
        let id = crate::cf::Owned::from_get(TISGetInputSourceProperty(
            source.as_ptr(),
            kTISPropertyInputSourceID,
        ))?;
        id.to_string()
    }
}

type CFRunLoopTimerRef = *mut std::ffi::c_void;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopDefaultMode: *const std::ffi::c_void;
    static kCFRunLoopCommonModes: *const std::ffi::c_void;
    fn CFRunLoopRunInMode(
        mode: *const std::ffi::c_void,
        seconds: f64,
        return_after_source_handled: u8,
    ) -> i32;
    fn CFRunLoopGetCurrent() -> *mut std::ffi::c_void;
    fn CFRunLoopAddTimer(
        rl: *mut std::ffi::c_void,
        timer: CFRunLoopTimerRef,
        mode: *const std::ffi::c_void,
    );
    fn CFRunLoopTimerCreate(
        alloc: *const std::ffi::c_void,
        fire: f64,
        interval: f64,
        flags: u64,
        order: isize,
        callout: extern "C" fn(CFRunLoopTimerRef, *mut std::ffi::c_void),
        context: *mut std::ffi::c_void,
    ) -> CFRunLoopTimerRef;
    fn CFAbsoluteTimeGetCurrent() -> f64;
}

#[link(name = "System", kind = "dylib")]
extern "C" {
    static _dispatch_main_q: std::ffi::c_void;
    fn dispatch_sync_f(
        queue: *const std::ffi::c_void,
        context: *mut std::ffi::c_void,
        work: extern "C" fn(*mut std::ffi::c_void),
    );
}

/// Whether the main thread runs its run loop for [`on_main`]: only in the daemon.
static MAIN_LOOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn never(_: CFRunLoopTimerRef, _: *mut std::ffi::c_void) {}

/// Run `work` on a thread of its own while this thread, the process's main one, runs its
/// CFRunLoop, and with it the main dispatch queue. A CGVirtualDisplay made or released off
/// the main thread leaves the process's display list as it was (seen on macOS 27: a removed
/// display stayed listed, and new ones never were), so the daemon makes and releases them on
/// it ([`on_main`]); and it makes display configurations in a helper process
/// ([`crate::cg::configure_out_of_process`]). Returns what `work` returns.
pub fn with_main_run_loop<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    // SAFETY: a timer that never fires, so the run loop has a source and waits rather than
    // returning at once; it lives as long as the process.
    unsafe {
        let timer = CFRunLoopTimerCreate(
            std::ptr::null(),
            CFAbsoluteTimeGetCurrent() + 1e10,
            0.0,
            0,
            0,
            never,
            std::ptr::null_mut(),
        );
        CFRunLoopAddTimer(CFRunLoopGetCurrent(), timer, kCFRunLoopCommonModes);
    }
    MAIN_LOOP.store(true, std::sync::atomic::Ordering::Release);
    crate::cg::configure_out_of_process();
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = done.clone();
    let worker = std::thread::spawn(move || {
        let out = work();
        flag.store(true, std::sync::atomic::Ordering::Release);
        out
    });
    while !done.load(std::sync::atomic::Ordering::Acquire) {
        // SAFETY: runs this thread's run loop, notifications and main-queue work included,
        // for at most a tenth of a second at a time, so `done` is seen soon after it is set.
        unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.1, 0) };
    }
    MAIN_LOOP.store(false, std::sync::atomic::Ordering::Release);
    match worker.join() {
        Ok(out) => out,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

/// Run `work` on the main thread and wait for it, when the main thread runs its run loop
/// ([`with_main_run_loop`]); right here otherwise (a test, a command that is not the daemon).
pub fn on_main<T, F: FnOnce() -> T>(work: F) -> T {
    if !MAIN_LOOP.load(std::sync::atomic::Ordering::Acquire) {
        return work();
    }
    struct Job<F, T> {
        work: Option<F>,
        out: Option<T>,
    }
    extern "C" fn run<F: FnOnce() -> T, T>(ctx: *mut std::ffi::c_void) {
        // SAFETY: `ctx` is the Job below, which outlives this synchronous call.
        let job = unsafe { &mut *(ctx as *mut Job<F, T>) };
        if let Some(f) = job.work.take() {
            job.out = Some(f());
        }
    }
    let mut job = Job {
        work: Some(work),
        out: None,
    };
    // SAFETY: dispatch_sync_f returns only once `run` has, so `job` is alive throughout; the
    // daemon never calls this from the main thread itself, which would deadlock.
    unsafe {
        dispatch_sync_f(
            &_dispatch_main_q,
            (&mut job as *mut Job<F, T>).cast(),
            run::<F, T>,
        )
    };
    job.out.expect("the main queue ran the job")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_are_read_as_netstat_abbreviates_them() {
        let table = "Routing tables\n\nInternet:\nDestination        Gateway            Flags               Netif Expire\n\
            default            192.168.1.1        UGScg                 en0\n\
            127                127.0.0.1          UCS                   lo0\n\
            169.254            link#14            UCS                   en0      !\n\
            192.168.1          link#14            UCS                   en0      !\n\
            192.168.1.20/32    link#14            UCS                   en0      !\n\
            224.0.0/4          link#14            UmCS                  en0      !\n";
        let routes: Vec<String> = parse_routes(table).iter().map(|s| s.to_string()).collect();
        assert_eq!(
            routes,
            [
                "0.0.0.0/0",
                "127.0.0.0/8",
                "169.254.0.0/16",
                "192.168.1.0/24",
                "192.168.1.20/32",
                "224.0.0.0/4"
            ]
        );
        assert!(
            !ipv4_routes().is_empty(),
            "this Mac routes something: loopback at least"
        );
    }

    #[test]
    fn platform_and_start_time() {
        let p = platform();
        assert_eq!(p["os"], "macos");
        assert!(p["version"].as_str().is_some_and(|v| !v.is_empty()), "{p}");
        let me = process_started(std::process::id()).unwrap();
        assert_eq!(
            process_started(std::process::id()).as_deref(),
            Some(me.as_str())
        );
        assert_eq!(process_started(0x7fff_fff0), None, "no such process");
    }
}
