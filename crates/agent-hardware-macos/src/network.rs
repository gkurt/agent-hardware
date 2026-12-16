//! Printers and scanners as network ones on this Mac: the printer and scanner that IPP-USB
//! carries elsewhere ([`PrinterServices`]), served over HTTP on a localhost port and announced
//! with Bonjour, as a driverless printer or scanner on the network announces itself. macOS has
//! no USB/IP client, but it prints driverless (AirPrint, IPP Everywhere) to the printers
//! Bonjour finds, and ImageCaptureCore (Image Capture, Preview) scans from the eSCL scanners
//! it finds (AirScan).
//!
//! - The server listens on 127.0.0.1 only, on a port the OS picks. Nothing off this Mac can
//!   reach it.
//! - Bonjour announces it on this Mac only (`kDNSServiceInterfaceIndexLocalOnly`), as
//!   `_ipp._tcp` with AirPrint's `_universal` subtype (a printer) and as `_uscan._tcp` (a
//!   scanner, or a printer plugged with `--scanner`, under the printer's name), with
//!   `localhost` as its host, so a client that resolves it connects to the loopback port the
//!   server is on.
//! - The registration and the socket are the daemon's. When it ends, mDNSResponder withdraws
//!   the announcement and the port closes (principle 7).
//! - CUPS lists a printer Bonjour announces (`lpstat -e`), and makes a temporary queue for it
//!   when a job is sent to it (`lp -d`). But apps list only the queues that exist: AppKit's
//!   `NSPrinter.printerNames` is empty until one does. So `plug` also adds a queue with
//!   `lpadmin ... -m everywhere`, which an admin may run without sudo (macOS's `_lpadmin`
//!   group), and `unplug` deletes it. Its location names the daemon's pid, so the next plug
//!   deletes the queues of daemons that are gone. Without the right, the printer is still
//!   announced, and `get` says why there is no queue.

use agent_hardware_core::http::{self, HttpConnection, HttpEvent};
use agent_hardware_core::{
    Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, InputEvent, PlugSpec, Printer,
    Result, Scanner, State, Via,
};
use agent_hardware_usb::printer::MAX_DOCUMENT;
use agent_hardware_usb::PrinterServices;
use serde_json::{json, Value};
use std::ffi::{c_char, c_void, CString};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

type DNSServiceRef = *mut c_void;
/// dns_sd.h: register on this machine only, never on a network interface.
const LOCAL_ONLY: u32 = u32::MAX;

// dns_sd.h, in libSystem (libsystem_dnssd), which talks to mDNSResponder.
#[link(name = "System", kind = "dylib")]
extern "C" {
    fn DNSServiceRegister(
        service: *mut DNSServiceRef,
        flags: u32,
        interface: u32,
        name: *const c_char,
        regtype: *const c_char,
        domain: *const c_char,
        host: *const c_char,
        port_be: u16,
        txt_len: u16,
        txt: *const c_void,
        callback: Option<RegisterReply>,
        context: *mut c_void,
    ) -> i32;
    fn DNSServiceQueryRecord(
        service: *mut DNSServiceRef,
        flags: u32,
        interface: u32,
        fullname: *const c_char,
        rrtype: u16,
        rrclass: u16,
        callback: QueryReply,
        context: *mut c_void,
    ) -> i32;
    fn DNSServiceConstructFullName(
        fullname: *mut c_char,
        service: *const c_char,
        regtype: *const c_char,
        domain: *const c_char,
    ) -> i32;
    fn DNSServiceRefSockFD(service: DNSServiceRef) -> i32;
    fn DNSServiceProcessResult(service: DNSServiceRef) -> i32;
    fn DNSServiceRefDeallocate(service: DNSServiceRef);
}

type RegisterReply = extern "C" fn(
    DNSServiceRef,
    u32,
    i32,
    *const c_char,
    *const c_char,
    *const c_char,
    *mut c_void,
);

type QueryReply = extern "C" fn(
    DNSServiceRef,
    u32,
    u32,
    i32,
    *const c_char,
    u16,
    u16,
    u16,
    *const c_void,
    u32,
    *mut c_void,
);

/// How long registering waits for mDNSResponder's answer.
const REGISTER_WAIT_MS: i32 = 3000;
/// How long a lookup of a name on this Mac waits. mDNSResponder answers one it holds at
/// once; one it does not hold gets no answer at all.
const LOOKUP_WAIT_MS: i32 = 250;
/// dns_sd.h: kDNSServiceFlagsAdd, and DNS's SRV type and IN class (RFC 2782, RFC 1035).
const FLAG_ADD: u32 = 0x2;
const SRV: u16 = 33;
const IN: u16 = 1;
/// dns_sd.h's kDNSServiceMaxDomainName.
const MAX_DOMAIN_NAME: usize = 1009;

/// Wait up to `ms` for a reply on `service`'s socket, and hand it to its callback. Whether
/// one came.
fn process(service: DNSServiceRef, ms: i32) -> std::result::Result<bool, i32> {
    // SAFETY: a live reference's socket, polled once.
    let mut poll = libc::pollfd {
        fd: unsafe { DNSServiceRefSockFD(service) },
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one pollfd.
    if unsafe { libc::poll(&mut poll, 1, ms) } != 1 {
        return Ok(false);
    }
    // SAFETY: a live reference with a reply waiting; it calls the callback.
    match unsafe { DNSServiceProcessResult(service) } {
        0 => Ok(true),
        error => Err(error),
    }
}

extern "C" fn found(
    _: DNSServiceRef,
    flags: u32,
    _: u32,
    error: i32,
    _: *const c_char,
    _: u16,
    _: u16,
    _: u16,
    _: *const c_void,
    _: u32,
    context: *mut c_void,
) {
    // SAFETY: `context` is the bool that `taken` passes, alive while it processes results.
    unsafe { *context.cast::<bool>() |= error == 0 && flags & FLAG_ADD != 0 };
}

/// Whether a service named `name` of `regtype` is registered on this Mac already, by this
/// daemon or another. Registrations on this Mac only are not probed for conflicts, as those
/// on a network are, so two of one name would both stand and clients would see one.
fn taken(name: &str, regtype: &str) -> bool {
    let (Ok(name), Ok(regtype), Ok(domain)) = (
        CString::new(name),
        CString::new(regtype),
        CString::new("local."),
    ) else {
        return false;
    };
    let mut fullname = [0 as c_char; MAX_DOMAIN_NAME];
    // SAFETY: a buffer of kDNSServiceMaxDomainName bytes and live strings.
    if unsafe {
        DNSServiceConstructFullName(
            fullname.as_mut_ptr(),
            name.as_ptr(),
            regtype.as_ptr(),
            domain.as_ptr(),
        )
    } != 0
    {
        return false;
    }
    let mut seen = false;
    let mut query: DNSServiceRef = std::ptr::null_mut();
    // SAFETY: the callback's context is `seen`, which outlives the query, deallocated below.
    unsafe {
        if DNSServiceQueryRecord(
            &mut query,
            0,
            LOCAL_ONLY,
            fullname.as_ptr(),
            SRV,
            IN,
            found,
            (&mut seen as *mut bool).cast(),
        ) != 0
        {
            return false;
        }
        while !seen && process(query, LOOKUP_WAIT_MS).unwrap_or(false) {}
        DNSServiceRefDeallocate(query);
    }
    seen
}

/// `name`, or the first of `name (2)`, `name (3)`, ... that no service of `regtype` on this
/// Mac has, as Bonjour renames a service whose name is taken on a network.
fn free_name(name: &str, regtype: &str) -> String {
    (1..100)
        .map(|n| {
            if n == 1 {
                name.to_string()
            } else {
                format!("{name} ({n})")
            }
        })
        .find(|n| !taken(n, regtype))
        .unwrap_or_else(|| name.to_string())
}

/// The CUPS queue name for a printer Bonjour announces as `service`: what `lpstat -e` lists
/// and `lp -d` takes. CUPS keeps letters, digits and `_`, and makes each run of anything else
/// one `_` (cups/dest.c, cups_queue_name).
fn queue_name(service: &str) -> String {
    let mut out = String::new();
    for c in service.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    out
}

/// What mDNSResponder answered a registration: its error, and the name it registered.
#[derive(Default)]
struct Reply {
    error: i32,
    name: Option<String>,
}

extern "C" fn registered(
    _: DNSServiceRef,
    _: u32,
    error: i32,
    name: *const c_char,
    _: *const c_char,
    _: *const c_char,
    context: *mut c_void,
) {
    // SAFETY: `context` is the Reply that Registration::new passes, alive while it processes
    // the result; `name` is a C string for the call's length.
    unsafe {
        let reply = &mut *context.cast::<Reply>();
        reply.error = error;
        reply.name = (!name.is_null()).then(|| {
            std::ffi::CStr::from_ptr(name)
                .to_string_lossy()
                .into_owned()
        });
    }
}

/// A Bonjour registration, withdrawn when dropped.
struct Registration {
    service: DNSServiceRef,
    /// The name it is registered under.
    name: String,
}

// SAFETY: the reference is only deallocated, once, in Drop; dns_sd allows that from any
// thread.
unsafe impl Send for Registration {}
unsafe impl Sync for Registration {}

impl Registration {
    /// Announce `name` as `regtype` on `port` of `localhost`, with a TXT record of `txt`'s
    /// `key=value` strings.
    fn new(name: &str, regtype: &str, port: u16, txt: &[(&str, String)]) -> Result<Registration> {
        let record = txt_record(txt)?;
        let c = |s: &str| CString::new(s).map_err(|_| Error::invalid(format!("a NUL in {s:?}")));
        let (name_c, regtype_c, host) = (c(name)?, c(regtype)?, c("localhost")?);
        let mut service: DNSServiceRef = std::ptr::null_mut();
        let mut reply = Reply::default();
        // SAFETY: live strings and record; the callback's context is `reply`, which outlives
        // the one result processed below, and no other is processed.
        let error = unsafe {
            DNSServiceRegister(
                &mut service,
                0,
                LOCAL_ONLY,
                name_c.as_ptr(),
                regtype_c.as_ptr(),
                std::ptr::null(),
                host.as_ptr(),
                port.to_be(),
                record.len() as u16,
                record.as_ptr().cast(),
                Some(registered),
                (&mut reply as *mut Reply).cast(),
            )
        };
        let failed = |what: String| {
            Error::new(
                ErrorCode::BackendUnavailable,
                format!("registering {name:?} as {regtype} with Bonjour: {what}"),
            )
        };
        if error != 0 {
            return Err(failed(format!("DNSServiceRegister failed ({error})")));
        }
        // Made now, so an early return below withdraws it.
        let mut registration = Registration {
            service,
            name: name.to_string(),
        };
        // Wait for the answer, which says the name registered.
        match process(service, REGISTER_WAIT_MS) {
            Ok(false) => return Err(failed("mDNSResponder did not answer".into())),
            Err(error) => return Err(failed(format!("mDNSResponder refused it ({error})"))),
            Ok(true) if reply.error != 0 => {
                return Err(failed(format!(
                    "mDNSResponder refused it ({})",
                    reply.error
                )))
            }
            Ok(true) => {}
        }
        if let Some(registered) = reply.name {
            registration.name = registered;
        }
        Ok(registration)
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: a reference DNSServiceRegister made, deallocated once; this withdraws the
        // announcement.
        unsafe { DNSServiceRefDeallocate(self.service) }
    }
}

/// A DNS-SD TXT record (RFC 6763 §6): each string a length byte, then `key=value`.
fn txt_record(pairs: &[(&str, String)]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for (key, value) in pairs {
        let entry = format!("{key}={value}");
        let len = u8::try_from(entry.len())
            .map_err(|_| Error::invalid(format!("TXT entry {key} is over 255 bytes")))?;
        out.push(len);
        out.extend_from_slice(entry.as_bytes());
    }
    u16::try_from(out.len()).map_err(|_| Error::invalid("the TXT record is over 64 KiB"))?;
    Ok(out)
}

/// What a queue `plug` adds has as its location, before the daemon's pid.
const QUEUE_LOCATION: &str = "agent-hardware daemon ";

/// A CUPS queue for the printer, deleted when dropped.
struct Queue(String);

impl Queue {
    /// Add queue `name`, shown to apps as `description`, for the printer at `port`. CUPS asks
    /// the printer for its attributes (IPP Everywhere) to make the queue's PPD.
    fn add(name: &str, description: &str, port: u16) -> std::result::Result<Queue, String> {
        let out = Command::new("lpadmin")
            .args([
                "-p",
                name,
                "-D",
                description,
                "-L",
                &format!("{QUEUE_LOCATION}{}", std::process::id()),
            ])
            .args([
                "-v",
                &format!("ipp://localhost:{port}/ipp/print"),
                "-m",
                "everywhere",
                "-o",
                "printer-is-shared=false",
                "-E",
            ])
            .output()
            .map_err(|e| format!("running lpadmin: {e}"))?;
        if !out.status.success() {
            return Err(format!("lpadmin refused ({}): adding a printer takes an admin, a member of the _lpadmin group", String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(Queue(name.to_string()))
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        let _ = Command::new("lpadmin").args(["-x", &self.0]).output();
    }
}

/// Delete the queues that daemons which are gone added: each whose location is
/// [`QUEUE_LOCATION`] and a pid no process has.
fn recover_queues() {
    let Ok(out) = Command::new("lpstat").args(["-l", "-p"]).output() else {
        return;
    };
    for (queue, pid) in leftover_queues(&String::from_utf8_lossy(&out.stdout)) {
        // SAFETY: kill with signal 0 only checks that the process exists.
        if pid == std::process::id() || unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 {
            continue;
        }
        if Command::new("lpadmin")
            .args(["-x", &queue])
            .output()
            .is_ok_and(|o| o.status.success())
        {
            eprintln!(
                "deleted printer queue {queue}, which a daemon (pid {pid}) that is gone added"
            );
        }
    }
}

/// The queues in `lpstat -l -p`'s output that a daemon added, with its pid.
fn leftover_queues(lpstat: &str) -> Vec<(String, u32)> {
    let mut found = Vec::new();
    let mut queue = None;
    for line in lpstat.lines() {
        if let Some(rest) = line.strip_prefix("printer ") {
            queue = rest.split_whitespace().next().map(str::to_string);
        } else if let (Some(q), Some(pid)) = (
            &queue,
            line.trim()
                .strip_prefix("Location: ")
                .and_then(|l| l.strip_prefix(QUEUE_LOCATION)),
        ) {
            if let Ok(pid) = pid.trim().parse() {
                found.push((q.clone(), pid));
            }
        }
    }
    found
}

pub struct NetworkBackend;

impl Backend for NetworkBackend {
    fn via(&self) -> Via {
        Via::Network
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Printer, DeviceKind::Scanner]
    }

    fn status(&self) -> BackendStatus {
        BackendStatus {
            via: Via::Network,
            available: true,
            kinds: self.kinds().to_vec(),
            reason: None,
            fix: None,
        }
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        // The product, as the USB device's iProduct: the services add "agent-hardware".
        let product = spec
            .name
            .strip_prefix("agent-hardware ")
            .unwrap_or(&spec.name);
        let services = match spec.kind {
            DeviceKind::Printer => PrinterServices::printer(product, &spec.serial, spec.scanner),
            DeviceKind::Scanner => PrinterServices::scanner(product, &spec.serial),
            other => {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    format!("a network printer cannot be a {}", other.name()),
                ))
            }
        };
        let server = Server::start(Arc::new(services), &spec.id)?;
        let port = server.port;
        let mut registrations = Vec::new();
        if let Some(printer) = server.services.service() {
            let uuid = printer.uuid();
            let uuid = uuid.trim_start_matches("urn:uuid:");
            // AirPrint's TXT keys (Bonjour Printing Specification 1.2.1 §9, AirPrint's
            // additions), each as the printer says it over IPP.
            let txt = vec![
                ("txtvers", "1".to_string()),
                ("qtotal", "1".to_string()),
                ("rp", "ipp/print".to_string()),
                ("ty", printer.make_and_model()),
                ("product", format!("({})", printer.make_and_model())),
                ("adminurl", format!("http://localhost:{port}/")),
                ("note", String::new()),
                (
                    "pdl",
                    "application/pdf,image/urf,image/pwg-raster".to_string(),
                ),
                ("URF", agent_hardware_usb::printer::URF_SUPPORTED.join(",")),
                ("Color", "T".to_string()),
                ("Duplex", "F".to_string()),
                ("UUID", uuid.to_string()),
                ("kind", "document".to_string()),
                ("PaperMax", "legal-A4".to_string()),
                ("printer-state", "3".to_string()),
            ];
            let name = free_name(&spec.name, "_ipp._tcp");
            registrations.push(Registration::new(
                &name,
                "_ipp._tcp,_universal,_print",
                port,
                &txt,
            )?);
        }
        if let Some(scanner) = server.services.scan_service() {
            // eSCL's TXT keys (Mopria eSCL Technical Specification 2.x, "DNS-SD"), as the
            // scanner's capabilities say them.
            let txt = vec![
                ("txtvers", "1".to_string()),
                ("vers", "2.63".to_string()),
                ("rs", "eSCL".to_string()),
                ("ty", scanner.make_and_model()),
                ("adminurl", format!("http://localhost:{port}/")),
                ("representation", String::new()),
                ("note", String::new()),
                ("pdl", "application/pdf,image/jpeg,image/png".to_string()),
                ("cs", "color,grayscale,binary".to_string()),
                ("is", "platen,adf".to_string()),
                ("duplex", "F".to_string()),
                (
                    "UUID",
                    scanner.uuid().trim_start_matches("urn:uuid:").to_string(),
                ),
            ];
            // A multifunction printer's scanner has the printer's name, as on a network.
            let name = registrations.first().map_or_else(
                || free_name(&spec.name, "_uscan._tcp"),
                |r: &Registration| r.name.clone(),
            );
            registrations.push(Registration::new(&name, "_uscan._tcp", port, &txt)?);
        }
        let announced = registrations
            .first()
            .map_or_else(|| spec.name.clone(), |r| r.name.clone());
        // The queue takes the name CUPS would give the announced printer, so `lp -d` names
        // one printer either way, and apps list it by the announced name.
        let (queue, queue_note) = if server.services.service().is_some() {
            recover_queues();
            match Queue::add(&queue_name(&announced), &announced, port) {
                Ok(queue) => (Some(queue), None),
                Err(why) => (None, Some(why)),
            }
        } else {
            (None, None)
        };
        Ok(Box::new(NetworkDevice {
            server,
            registrations,
            name: spec.name.clone(),
            announced,
            queue: Mutex::new(queue),
            queue_note,
        }))
    }
}

/// The HTTP server on a loopback port: a thread accepting, and one per connection.
struct Server {
    services: Arc<PrinterServices>,
    port: u16,
    stop: Arc<AtomicBool>,
    /// Every open connection, so unplug can close them.
    open: Arc<Mutex<Vec<TcpStream>>>,
    connections: Arc<AtomicU64>,
}

impl Server {
    fn start(services: Arc<PrinterServices>, id: &str) -> Result<Server> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|e| Error::from_io("listening on a localhost port", &e))?;
        let port = listener
            .local_addr()
            .map_err(|e| Error::from_io("reading the port", &e))?
            .port();
        let server = Server {
            services,
            port,
            stop: Arc::new(AtomicBool::new(false)),
            open: Arc::default(),
            connections: Arc::default(),
        };
        let (services, stop, open, connections) = (
            server.services.clone(),
            server.stop.clone(),
            server.open.clone(),
            server.connections.clone(),
        );
        let id = id.to_string();
        std::thread::Builder::new()
            .name(format!("ipp {id}"))
            .spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    let Ok(stream) = stream else { continue };
                    connections.fetch_add(1, Ordering::Relaxed);
                    if let Ok(clone) = stream.try_clone() {
                        let mut open = open.lock().unwrap_or_else(|e| e.into_inner());
                        open.retain(|s| s.peer_addr().is_ok());
                        open.push(clone);
                    }
                    let services = services.clone();
                    let _ = std::thread::Builder::new()
                        .name(format!("ipp {id} client"))
                        .spawn(move || serve(stream, &services));
                }
            })
            .map_err(|e| Error::from_io("starting the server thread", &e))?;
        Ok(server)
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        // Wake the accept loop to see `stop`.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        for stream in self
            .open
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
        {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

/// Answer one client's requests until it closes, asks to close, or sends what is not HTTP.
fn serve(mut stream: TcpStream, services: &PrinterServices) {
    // A request's body may be a whole document; past that the request is answered as
    // truncated, as over IPP-USB.
    let mut connection = HttpConnection::new(MAX_DOCUMENT + 64 * 1024);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match stream.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        for event in connection.push(&buf[..n]) {
            let (reply, close) = match event {
                HttpEvent::Continue => (b"HTTP/1.1 100 Continue\r\n\r\n".to_vec(), false),
                HttpEvent::Request(req) => {
                    let close = req
                        .header("connection")
                        .is_some_and(|c| c.eq_ignore_ascii_case("close"));
                    (services.answer(req).now(), close)
                }
                HttpEvent::Malformed => (
                    http::response(400, "Bad Request", "text/plain", b"malformed request\n"),
                    true,
                ),
            };
            if stream.write_all(&reply).is_err() || close {
                let _ = stream.shutdown(Shutdown::Both);
                return;
            }
        }
    }
}

pub struct NetworkDevice {
    server: Server,
    registrations: Vec<Registration>,
    name: String,
    /// The name Bonjour announces it by: `name`, or `name (2)` when that was taken.
    announced: String,
    /// The queue `plug` added; taken by unplug.
    queue: Mutex<Option<Queue>>,
    /// Why there is no queue, when there is none.
    queue_note: Option<String>,
}

impl Device for NetworkDevice {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::new(
            ErrorCode::WrongKind,
            "a printer takes no input events",
        ))
    }

    fn details(&self) -> Value {
        let port = self.server.port;
        let mut d = json!({ "name": self.name, "port": port, "bonjour": self.announced });
        if self.server.services.service().is_some() {
            d["uri"] = json!(format!("ipp://localhost:{port}/ipp/print"));
            // What `lp -d` takes; apps list the queue by the announced name. Without a queue
            // of its own, CUPS makes one under this name when the first job is sent.
            d["queue"] = json!(queue_name(&self.announced));
            d["queue_added"] = json!(self
                .queue
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some());
            d["queue_note"] = json!(self.queue_note);
        }
        if self.server.services.scan_service().is_some() {
            d["escl"] = json!(format!("http://localhost:{port}/eSCL"));
        }
        d
    }

    fn observed(&self) -> Value {
        let mut v = self.server.services.view();
        v["connections"] = json!(self.server.connections.load(Ordering::Relaxed));
        v
    }

    fn printer(&self) -> Option<&dyn Printer> {
        self.server.services.service().map(|s| s as &dyn Printer)
    }

    fn scanner(&self) -> Option<&dyn Scanner> {
        self.server
            .services
            .scan_service()
            .map(|s| s as &dyn Scanner)
    }

    fn report(&self, state: &State) -> Result<()> {
        match state {
            State::Printer(state) => self.server.services.set_state(*state),
            State::Scanner(state) => self.server.services.set_scanner_state(*state),
            other => {
                return Err(Error::new(
                    ErrorCode::WrongKind,
                    format!("a printer has no {} state", other.kind().name()),
                ))
            }
        }
        Ok(())
    }

    fn unplug(&self) -> Result<()> {
        // Queue, announcement, then port: no client is left with a printer whose port is
        // closing.
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).take();
        Ok(())
    }
}

impl Drop for NetworkDevice {
    fn drop(&mut self) {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).take();
        self.registrations.clear();
        self.server.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn txt_records_are_length_prefixed() {
        assert_eq!(
            txt_record(&[("txtvers", "1".into()), ("note", String::new())]).unwrap(),
            b"\x09txtvers=1\x05note="
        );
        assert!(txt_record(&[("ty", "x".repeat(300))]).is_err());
    }

    #[test]
    fn leftover_queues_are_found_by_location() {
        let lpstat = "printer agent_hardware_Printer is idle.  enabled since Fri Dec 11 04:33:12 2026\n\tForm mounted:\n\tLocation: agent-hardware daemon 4242\nprinter Office is idle.\n\tLocation: Room 2\n";
        assert_eq!(
            leftover_queues(lpstat),
            vec![("agent_hardware_Printer".to_string(), 4242)]
        );
    }

    #[test]
    fn queue_names_are_as_cups_makes_them() {
        assert_eq!(
            queue_name("agent-hardware Printer"),
            "agent_hardware_Printer"
        );
        assert_eq!(
            queue_name("agent-hardware Printer (2)"),
            "agent_hardware_Printer_2_"
        );
    }
}
