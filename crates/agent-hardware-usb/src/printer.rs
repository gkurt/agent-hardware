//! A printer: the USB Printer Class (Universal Serial Bus Device Class Definition for Printing
//! Devices 1.1) with IPP over USB (USB-IF "IPP Protocol over USB" 1.0, "IPP-USB").
//!
//! The device has three interfaces, all class 7 (printer), subclass 1:
//!
//! - Interface 0, protocol 2 (bidirectional): a byte stream, what a driver that writes a page
//!   description language straight to the printer uses (Linux's usblp and CUPS' usb backend,
//!   Windows' usbprint). Bytes that stop coming for [`RAW_IDLE`] end a job, as a printer's
//!   I/O timeout does.
//! - Interfaces 1 and 2, protocol 4 (IPP over USB): each carries HTTP/1.1 requests on its bulk
//!   OUT endpoint and their responses on bulk IN, one connection an interface (IPP-USB §4).
//!   The host may use both at once; OpenPrinting's ipp-usb, which Linux distributions and
//!   CUPS use for driverless USB printers, wants two.
//!
//! Behind the IPP interfaces is [`PrintService`], an IPP Everywhere printer (PWG 5100.14):
//! Get-Printer-Attributes, Print-Job, Validate-Job, Create-Job, Send-Document, Cancel-Job,
//! Get-Job-Attributes and Get-Jobs, taking PDF, PWG Raster and Apple Raster (URF). The same
//! service answers whatever carries HTTP to it.
//!
//! The agent's conditions reach the host both ways a printer reports them: as IPP's
//! `printer-state` and `printer-state-reasons`, and as the Printer Class' GET_PORT_STATUS bits
//! (§4.2.2: Paper Empty, Select, Not Error), which usblp reads.
//!
//! The same device is a scanner, with [`ScanService`] answering eSCL under `/eSCL/` on the
//! same IPP-USB interfaces: alone (a scanner, which has no raw interface, as IPP-USB scanners
//! present none), or beside the printer (a multifunction printer). One router,
//! [`UsbPrinter::http`], sends each request to the service it is for.

use crate::descriptors::{self, Identity};
use crate::escl::{Answer, ScanService};
use crate::ipp::{self, status, Request, Writer};
use crate::server::{standard, ControlReply, Function, Setup};
use agent_hardware_core::http::{self, HttpConnection, HttpEvent, HttpRequest};
use agent_hardware_core::{
    count_pages, sniff, JobState, PrintChannel, PrintJob, Printer, PrinterState, ScannerState,
    OCTET_STREAM, PDF, PWG_RASTER, URF,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::Notify;
use web_time::{Duration, Instant};

/// Endpoints: 1 for the raw interface, 2 and 3 for the two IPP-USB interfaces, each an OUT
/// and an IN.
const RAW_EP: u8 = 1;
const IPP_EPS: [u8; 2] = [2, 3];
/// Bulk endpoints at high speed always have 512-byte packets (USB 2.0 §5.8.3).
const MAX_PACKET: u16 = 512;
/// How long the raw interface waits for more bytes before it takes a job as finished.
pub const RAW_IDLE: Duration = Duration::from_secs(2);
/// The largest document kept for one job. Larger ones are refused (IPP) or cut (raw).
pub const MAX_DOCUMENT: usize = 256 * 1024 * 1024;
/// Documents kept in all; the oldest are dropped first, their jobs still listed.
const MAX_KEPT: usize = 512 * 1024 * 1024;
/// The formats the printer takes: what IPP Everywhere asks for, PDF, and auto-sensing.
pub const FORMATS: &[&str] = &[PDF, PWG_RASTER, URF, OCTET_STREAM];
/// The resolution raster jobs come in. One, so a page is at most 2550x3508 pixels (A4) or
/// 2550x3300 (Letter): enough to read, small enough to decode.
const DPI: i32 = 300;

/// AirPrint's URF capabilities: version, one copy, qualities 3-5, 300 dpi, sRGB and 8-bit
/// gray. IPP's `urf-supported` and a Bonjour announcement's `URF` both say this.
pub const URF_SUPPORTED: &[&str] = &["V1.4", "CP1", "PQ3-4-5", "RS300", "SRGB24", "W8"];

/// Media sizes offered, in hundredths of a millimetre (PWG 5101.1 self-describing names).
const MEDIA: &[(&str, i32, i32)] = &[
    ("iso_a4_210x297mm", 21000, 29700),
    ("na_letter_8.5x11in", 21590, 27940),
];
/// The unprintable margin on every side, hundredths of a millimetre: 4.23 mm (1/6 inch).
const MARGIN: i32 = 423;

/// The operations served (RFC 8011 §5.4.15 and PWG 5100.14 §5.2).
const PRINT_JOB: u16 = 0x0002;
const VALIDATE_JOB: u16 = 0x0004;
const CREATE_JOB: u16 = 0x0005;
const SEND_DOCUMENT: u16 = 0x0006;
const CANCEL_JOB: u16 = 0x0008;
const GET_JOB_ATTRIBUTES: u16 = 0x0009;
const GET_JOBS: u16 = 0x000A;
const GET_PRINTER_ATTRIBUTES: u16 = 0x000B;
const OPERATIONS: &[u16] = &[
    PRINT_JOB,
    VALIDATE_JOB,
    CREATE_JOB,
    SEND_DOCUMENT,
    CANCEL_JOB,
    GET_JOB_ATTRIBUTES,
    GET_JOBS,
    GET_PRINTER_ATTRIBUTES,
];

struct Record {
    job: PrintJob,
    document: Option<Arc<Vec<u8>>>,
    created: u32,
    /// When the host last sent an operation for it: a Create-Job's documents must follow
    /// within `multiple-operation-time-out` of each other.
    active: u32,
    completed: Option<u32>,
}

impl Record {
    /// End a job before its document was complete: what came of it is no document.
    fn end_unfinished(&mut self, state: JobState, now: u32) {
        self.job.state = state;
        self.completed = Some(now);
        self.document = None;
        self.job.kept = false;
    }
}

/// `multiple-operation-time-out` (RFC 8011 §5.4.31), seconds: a job created with Create-Job
/// whose last Send-Document does not come within this of the previous operation is aborted.
const MULTIPLE_OPERATION_TIME_OUT: u32 = 120;

struct ServiceInner {
    state: PrinterState,
    jobs: Vec<Record>,
    next_id: u32,
    requests: u64,
}

/// An IPP Everywhere printer: its jobs, its conditions, and its answers to IPP requests.
pub struct PrintService {
    /// The make and model, as `printer-make-and-model` and the IEEE 1284 device id say.
    product: String,
    serial: String,
    started: Instant,
    inner: Mutex<ServiceInner>,
}

impl PrintService {
    pub fn new(product: &str, serial: &str) -> Arc<Self> {
        Arc::new(PrintService {
            product: product.into(),
            serial: serial.into(),
            started: Instant::now(),
            inner: Mutex::new(ServiceInner {
                state: PrinterState::default(),
                jobs: Vec::new(),
                next_id: 1,
                requests: 0,
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ServiceInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Seconds since the printer came up (`printer-up-time`, RFC 8011 §5.4.29), from 1.
    fn up_time(&self) -> u32 {
        self.started.elapsed().as_secs() as u32 + 1
    }

    pub fn make_and_model(&self) -> String {
        format!("agent-hardware {}", self.product)
    }

    /// The IEEE 1284 device id (IEEE 1284-2000 §7.6): manufacturer, model, the languages it
    /// reads, class. Driverless hosts match on CMD.
    pub fn device_id(&self) -> String {
        format!(
            "MFG:agent-hardware;MDL:{};CMD:PDF,PWGRaster,URF;CLS:PRINTER;DES:{};SN:{};",
            self.product,
            self.make_and_model(),
            self.serial
        )
    }

    /// A stable UUID for `printer-uuid` (PWG 5100.13): the serial, hashed.
    pub fn uuid(&self) -> String {
        name_uuid(&format!("agent-hardware printer {}", self.serial))
    }

    pub fn state(&self) -> PrinterState {
        self.lock().state
    }

    /// Put the printer in `state`. Clearing what stopped it finishes the jobs that waited.
    pub fn set_state(&self, state: PrinterState) {
        let now = self.up_time();
        let mut s = self.lock();
        s.state = state;
        if !state.stopped() {
            for r in s
                .jobs
                .iter_mut()
                .filter(|r| r.job.state == JobState::ProcessingStopped)
            {
                r.job.state = JobState::Completed;
                r.completed = Some(now);
            }
        }
    }

    /// GET_PORT_STATUS' byte (Printer Class 1.1 §4.2.2): bit 5 Paper Empty, bit 4 Select (on
    /// line), bit 3 Not Error.
    pub fn port_status(&self) -> u8 {
        let s = self.state();
        let mut b = 0;
        if s.out_of_paper {
            b |= 0x20;
        }
        if !s.offline {
            b |= 0x10;
        }
        if !s.stopped() {
            b |= 0x08;
        }
        b
    }

    /// Record a job whose document is complete.
    fn finish(&self, s: &mut ServiceInner, index: usize, data: Vec<u8>, format: Option<String>) {
        let format = match format.as_deref() {
            None | Some(OCTET_STREAM) => sniff(&data).to_string(),
            Some(f) => f.to_string(),
        };
        let now = self.up_time();
        let stopped = s.state.stopped();
        let id = s.jobs[index].job.id;
        let r = &mut s.jobs[index];
        r.job.pages = count_pages(&format, &data);
        r.job.format = format;
        r.job.bytes = data.len() as u64;
        r.job.kept = true;
        r.document = Some(Arc::new(data));
        if stopped {
            r.job.state = JobState::ProcessingStopped;
        } else {
            r.job.state = JobState::Completed;
            r.completed = Some(now);
        }
        // Drop the oldest documents past the limit; the one just received is always kept.
        let mut kept: usize = s
            .jobs
            .iter()
            .filter_map(|r| r.document.as_ref())
            .map(|d| d.len())
            .sum();
        for r in s.jobs.iter_mut() {
            if kept <= MAX_KEPT {
                break;
            }
            if r.job.id == id || r.job.state == JobState::Pending {
                continue;
            }
            if let Some(d) = r.document.take() {
                kept -= d.len();
                r.job.kept = false;
            }
        }
    }

    fn create(
        &self,
        s: &mut ServiceInner,
        name: String,
        user: Option<String>,
        channel: PrintChannel,
    ) -> usize {
        let id = s.next_id;
        s.next_id += 1;
        s.jobs.push(Record {
            job: PrintJob {
                id,
                name,
                user,
                format: OCTET_STREAM.into(),
                pages: None,
                bytes: 0,
                state: JobState::Pending,
                channel,
                kept: false,
            },
            document: None,
            created: self.up_time(),
            active: self.up_time(),
            completed: None,
        });
        s.jobs.len() - 1
    }

    /// Abort the Create-Job jobs whose documents stopped coming.
    pub fn expire(&self) {
        self.expire_at(self.up_time());
    }

    fn expire_at(&self, now: u32) {
        let mut s = self.lock();
        for r in s.jobs.iter_mut().filter(|r| {
            r.job.state == JobState::Pending
                && now.saturating_sub(r.active) > MULTIPLE_OPERATION_TIME_OUT
        }) {
            r.end_unfinished(JobState::Aborted, now);
        }
    }

    /// A job written to the raw interface.
    pub fn raw_job(&self, data: Vec<u8>) {
        let mut s = self.lock();
        let name = raw_title(&data).unwrap_or_else(|| format!("Raw job {}", s.next_id));
        let i = self.create(&mut s, name, None, PrintChannel::Raw);
        self.finish(&mut s, i, data, None);
    }

    /// What `get` reports.
    pub fn view(&self) -> Value {
        let s = self.lock();
        json!({
            "state": if s.state.stopped() { "stopped" } else { "idle" },
            "reasons": s.state.reasons(),
            "message": s.state.message(),
            "jobs": s.jobs.len(),
            // Enough to see a job arrive and finish; `jobs` lists the rest.
            "last_job": s.jobs.last().map(|r| json!({ "id": r.job.id, "name": r.job.name, "format": r.job.format, "pages": r.job.pages, "state": r.job.state })),
            "ipp": { "requests": s.requests },
        })
    }

    /// Answer one HTTP request: IPP, or the status page.
    pub fn http(&self, mut req: HttpRequest) -> Vec<u8> {
        let host = req
            .header("host")
            .filter(|h| !h.is_empty())
            .unwrap_or("localhost")
            .to_string();
        if req.method == "POST"
            && req
                .header("content-type")
                .is_some_and(|t| t.to_ascii_lowercase().starts_with("application/ipp"))
        {
            let Some((ipp_req, data)) = Request::parse(&req.body) else {
                return http::response(400, "Bad Request", "text/plain", b"not an IPP request\n");
            };
            // The document is the rest of the body: keep it in place rather than copy it.
            let attributes = req.body.len() - data.len();
            req.body.drain(..attributes);
            return http::response(
                200,
                "OK",
                "application/ipp",
                &self.ipp(&ipp_req, req.body, req.truncated, &host),
            );
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/") => http::response(
                200,
                "OK",
                "text/html; charset=utf-8",
                self.status_page().as_bytes(),
            ),
            _ => http::response(404, "Not Found", "text/plain", b"not found\n"),
        }
    }

    /// The printer's web page, as a printer's embedded server shows its status.
    fn status_page(&self) -> String {
        let s = self.lock();
        let rows: String = s
            .jobs
            .iter()
            .rev()
            .map(|r| {
                format!(
                    "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                    r.job.id,
                    escape(&r.job.name),
                    r.job.format,
                    job_state_name(r.job.state)
                )
            })
            .collect();
        format!(
            "<!DOCTYPE html><html><head><title>{0}</title></head><body><h1>{0}</h1><p>{1}</p><table><tr><th>Job</th><th>Name</th><th>Format</th><th>State</th></tr>{2}</table></body></html>",
            escape(&self.make_and_model()),
            escape(&s.state.message()),
            rows
        )
    }

    /// Answer one IPP request (RFC 8011 §4).
    pub fn ipp(&self, req: &Request, data: Vec<u8>, truncated: bool, host: &str) -> Vec<u8> {
        self.lock().requests += 1;
        if !matches!(req.version[0], 1 | 2) {
            return Writer::new(req, status::VERSION_NOT_SUPPORTED).finish();
        }
        let printer_uri = format!("ipp://{host}/ipp/print");
        let requested = req.op("requested-attributes").map(|a| a.texts());
        match req.operation {
            GET_PRINTER_ATTRIBUTES => {
                let mut w = Writer::new(req, status::OK);
                w.group(ipp::PRINTER_GROUP);
                self.printer_attributes(&mut w, &printer_uri, requested.as_deref());
                w.finish()
            }
            VALIDATE_JOB | PRINT_JOB | CREATE_JOB => {
                let format = req.op("document-format").and_then(|a| a.text());
                if let Some(f) = format.as_deref().filter(|f| !FORMATS.contains(f)) {
                    let mut w = Writer::new(req, status::FORMAT_NOT_SUPPORTED);
                    w.group(ipp::UNSUPPORTED_GROUP);
                    w.str(ipp::MIME, "document-format", f);
                    return w.finish();
                }
                if req.operation == VALIDATE_JOB {
                    return Writer::new(req, status::OK).finish();
                }
                if truncated {
                    return Writer::new(req, status::TOO_LARGE).finish();
                }
                let mut s = self.lock();
                let name = req
                    .op("job-name")
                    .and_then(|a| a.text())
                    .unwrap_or_else(|| format!("Job {}", s.next_id));
                let user = req.op("requesting-user-name").and_then(|a| a.text());
                let i = self.create(&mut s, name, user, PrintChannel::Ipp);
                if req.operation == PRINT_JOB {
                    self.finish(&mut s, i, data, format);
                } else if let Some(f) = format {
                    // Create-Job may name the format; Send-Document usually does.
                    s.jobs[i].job.format = f;
                }
                let mut w = Writer::new(req, status::OK);
                w.group(ipp::JOB_GROUP);
                job_attributes(&mut w, &s.jobs[i], &printer_uri, &s.state, None);
                w.finish()
            }
            SEND_DOCUMENT => {
                let now = self.up_time();
                let mut s = self.lock();
                let Some(i) = job_index(req, &s.jobs) else {
                    return Writer::new(req, status::NOT_FOUND).finish();
                };
                if s.jobs[i].job.state != JobState::Pending {
                    return Writer::new(req, status::NOT_POSSIBLE).finish();
                }
                // Too large, the document can never be whole: abort the job rather than leave
                // it pending (RFC 8011 §5.3.7.1, aborted by the system).
                let had = s.jobs[i].document.as_ref().map_or(0, |d| d.len());
                if truncated || had + data.len() > MAX_DOCUMENT {
                    s.jobs[i].end_unfinished(JobState::Aborted, now);
                    return Writer::new(req, status::TOO_LARGE).finish();
                }
                s.jobs[i].active = now;
                // One document a job (multiple-document-jobs-supported is false), sent at once
                // or in parts with last-document false until the last. Only this record holds
                // a pending job's parts (document() serves none), so they extend in place.
                let doc = match s.jobs[i]
                    .document
                    .take()
                    .map(|d| Arc::try_unwrap(d).unwrap_or_else(|d| (*d).clone()))
                {
                    Some(mut doc) => {
                        doc.extend_from_slice(&data);
                        doc
                    }
                    None => data,
                };
                let last = req
                    .op("last-document")
                    .and_then(|a| a.int())
                    .is_none_or(|v| v != 0);
                let format = req
                    .op("document-format")
                    .and_then(|a| a.text())
                    .or_else(|| Some(s.jobs[i].job.format.clone()));
                if last {
                    self.finish(&mut s, i, doc, format);
                } else {
                    s.jobs[i].document = Some(Arc::new(doc));
                }
                let mut w = Writer::new(req, status::OK);
                w.group(ipp::JOB_GROUP);
                job_attributes(&mut w, &s.jobs[i], &printer_uri, &s.state, None);
                w.finish()
            }
            CANCEL_JOB => {
                let now = self.up_time();
                let mut s = self.lock();
                let Some(i) = job_index(req, &s.jobs) else {
                    return Writer::new(req, status::NOT_FOUND).finish();
                };
                let r = &mut s.jobs[i];
                if r.job.state.done() {
                    return Writer::new(req, status::NOT_POSSIBLE).finish();
                }
                // A pending job's parts are no document: drop them, so jobs saves none.
                if r.job.state == JobState::Pending {
                    r.end_unfinished(JobState::Canceled, now);
                } else {
                    r.job.state = JobState::Canceled;
                    r.completed = Some(now);
                }
                Writer::new(req, status::OK).finish()
            }
            GET_JOB_ATTRIBUTES => {
                let s = self.lock();
                let Some(i) = job_index(req, &s.jobs) else {
                    return Writer::new(req, status::NOT_FOUND).finish();
                };
                let mut w = Writer::new(req, status::OK);
                w.group(ipp::JOB_GROUP);
                job_attributes(
                    &mut w,
                    &s.jobs[i],
                    &printer_uri,
                    &s.state,
                    requested.as_deref(),
                );
                w.finish()
            }
            GET_JOBS => {
                let s = self.lock();
                let which = req
                    .op("which-jobs")
                    .and_then(|a| a.text())
                    .unwrap_or_else(|| "not-completed".into());
                let limit = req
                    .op("limit")
                    .and_then(|a| a.int())
                    .filter(|l| *l > 0)
                    .map_or(usize::MAX, |l| l as usize);
                // Without requested-attributes, a job's id and URI only (RFC 8011 §4.2.6.1).
                let minimal = ["job-id".to_string(), "job-uri".to_string()];
                let wanted = requested.as_deref().unwrap_or(&minimal[..]);
                let mut w = Writer::new(req, status::OK);
                // Newest first, as printers list them.
                for r in s
                    .jobs
                    .iter()
                    .rev()
                    .filter(|r| match which.as_str() {
                        "completed" => r.job.state.done(),
                        "all" => true,
                        _ => !r.job.state.done(),
                    })
                    .take(limit)
                {
                    w.group(ipp::JOB_GROUP);
                    job_attributes(&mut w, r, &printer_uri, &s.state, Some(wanted));
                }
                w.finish()
            }
            _ => Writer::new(req, status::OPERATION_NOT_SUPPORTED).finish(),
        }
    }

    /// The printer's description and capabilities (RFC 8011 §5.4, PWG 5100.14 §5.4),
    /// limited to `requested`; group names and `all` give everything.
    fn printer_attributes(&self, w: &mut Writer, uri: &str, requested: Option<&[String]>) {
        let s = self.lock();
        let want = |name: &str| {
            requested.is_none_or(|r| {
                r.iter().any(|a| {
                    a == name
                        || matches!(
                            a.as_str(),
                            "all" | "printer-description" | "job-template" | "media-col-database"
                        )
                })
            })
        };
        use ipp::{CHARSET, KEYWORD, LANGUAGE, MIME, NAME, TEXT, URI as URI_TAG};
        macro_rules! put {
            ($name:literal, $w:ident => $body:expr) => {
                if want($name) {
                    let $w = &mut *w;
                    $body;
                }
            };
        }
        let state = s.state;
        let queued = s.jobs.iter().filter(|r| !r.job.state.done()).count() as i32;
        drop(s);
        put!("printer-uri-supported", w => w.str(URI_TAG, "printer-uri-supported", uri));
        put!("uri-security-supported", w => w.str(KEYWORD, "uri-security-supported", "none"));
        put!("uri-authentication-supported", w => w.str(KEYWORD, "uri-authentication-supported", "none"));
        put!("printer-name", w => w.str(NAME, "printer-name", &self.make_and_model()));
        put!("printer-info", w => w.str(TEXT, "printer-info", &self.make_and_model()));
        put!("printer-make-and-model", w => w.str(TEXT, "printer-make-and-model", &self.make_and_model()));
        put!("printer-location", w => w.str(TEXT, "printer-location", ""));
        put!("printer-device-id", w => w.str(TEXT, "printer-device-id", &self.device_id()));
        put!("printer-uuid", w => w.str(URI_TAG, "printer-uuid", &self.uuid()));
        put!("printer-state", w => w.enm("printer-state", if state.stopped() { 5 } else { 3 }));
        put!("printer-state-reasons", w => w.strs(KEYWORD, "printer-state-reasons", &state.reasons()));
        put!("printer-state-message", w => w.str(TEXT, "printer-state-message", &state.message()));
        put!("printer-is-accepting-jobs", w => w.bool("printer-is-accepting-jobs", true));
        put!("queued-job-count", w => w.int("queued-job-count", queued));
        put!("printer-up-time", w => w.int("printer-up-time", self.up_time() as i32));
        put!("printer-kind", w => w.str(KEYWORD, "printer-kind", "document"));
        put!("ipp-versions-supported", w => w.strs(KEYWORD, "ipp-versions-supported", &["1.1", "2.0"]));
        put!("ipp-features-supported", w => w.strs(KEYWORD, "ipp-features-supported", &["ipp-everywhere"]));
        put!("operations-supported", w => w.ints(ipp::ENUM, "operations-supported", &OPERATIONS.iter().map(|&o| i32::from(o)).collect::<Vec<_>>()));
        put!("charset-configured", w => w.str(CHARSET, "charset-configured", "utf-8"));
        put!("charset-supported", w => w.str(CHARSET, "charset-supported", "utf-8"));
        put!("natural-language-configured", w => w.str(LANGUAGE, "natural-language-configured", "en"));
        put!("generated-natural-language-supported", w => w.str(LANGUAGE, "generated-natural-language-supported", "en"));
        put!("document-format-default", w => w.str(MIME, "document-format-default", OCTET_STREAM));
        put!("document-format-supported", w => w.strs(MIME, "document-format-supported", FORMATS));
        put!("pdf-versions-supported", w => w.strs(KEYWORD, "pdf-versions-supported", &["adobe-1.3", "adobe-1.4", "adobe-1.5", "adobe-1.6", "adobe-1.7", "iso-32000-1_2008"]));
        put!("pdl-override-supported", w => w.str(KEYWORD, "pdl-override-supported", "attempted"));
        put!("compression-supported", w => w.str(KEYWORD, "compression-supported", "none"));
        put!("multiple-document-jobs-supported", w => w.bool("multiple-document-jobs-supported", false));
        put!("multiple-operation-time-out", w => w.int("multiple-operation-time-out", MULTIPLE_OPERATION_TIME_OUT as i32));
        put!("job-ids-supported", w => w.bool("job-ids-supported", true));
        put!("which-jobs-supported", w => w.strs(KEYWORD, "which-jobs-supported", &["completed", "not-completed", "all"]));
        put!("color-supported", w => w.bool("color-supported", true));
        put!("print-color-mode-default", w => w.str(KEYWORD, "print-color-mode-default", "auto"));
        put!("print-color-mode-supported", w => w.strs(KEYWORD, "print-color-mode-supported", &["auto", "color", "monochrome"]));
        put!("copies-default", w => w.int("copies-default", 1));
        put!("copies-supported", w => w.range("copies-supported", 1, 1));
        put!("finishings-default", w => w.enm("finishings-default", 3));
        put!("finishings-supported", w => w.ints(ipp::ENUM, "finishings-supported", &[3]));
        put!("orientation-requested-default", w => w.enm("orientation-requested-default", 3));
        put!("orientation-requested-supported", w => w.ints(ipp::ENUM, "orientation-requested-supported", &[3, 4, 5, 6]));
        put!("output-bin-default", w => w.str(KEYWORD, "output-bin-default", "face-down"));
        put!("output-bin-supported", w => w.str(KEYWORD, "output-bin-supported", "face-down"));
        put!("print-quality-default", w => w.enm("print-quality-default", 4));
        put!("print-quality-supported", w => w.ints(ipp::ENUM, "print-quality-supported", &[3, 4, 5]));
        put!("printer-resolution-default", w => w.dpi("printer-resolution-default", DPI));
        put!("printer-resolution-supported", w => w.dpi("printer-resolution-supported", DPI));
        put!("sides-default", w => w.str(KEYWORD, "sides-default", "one-sided"));
        put!("sides-supported", w => w.str(KEYWORD, "sides-supported", "one-sided"));
        put!("pwg-raster-document-resolution-supported", w => w.dpi("pwg-raster-document-resolution-supported", DPI));
        put!("pwg-raster-document-type-supported", w => w.strs(KEYWORD, "pwg-raster-document-type-supported", &["sgray_8", "srgb_8"]));
        put!("pwg-raster-document-sheet-back", w => w.str(KEYWORD, "pwg-raster-document-sheet-back", "normal"));
        put!("urf-supported", w => w.strs(KEYWORD, "urf-supported", URF_SUPPORTED));
        put!("media-default", w => w.str(KEYWORD, "media-default", MEDIA[0].0));
        put!("media-supported", w => w.strs(KEYWORD, "media-supported", &MEDIA.iter().map(|m| m.0).collect::<Vec<_>>()));
        put!("media-ready", w => w.strs(KEYWORD, "media-ready", &MEDIA.iter().map(|m| m.0).collect::<Vec<_>>()));
        put!("media-col-supported", w => w.strs(KEYWORD, "media-col-supported", &["media-size", "media-top-margin", "media-bottom-margin", "media-left-margin", "media-right-margin", "media-source", "media-type"]));
        put!("media-col-default", w => media_col(w, "media-col-default", MEDIA[0]));
        put!("media-col-ready", w => for (i, m) in MEDIA.iter().enumerate() { media_col(w, if i == 0 { "media-col-ready" } else { "" }, *m) });
        put!("media-col-database", w => for (i, m) in MEDIA.iter().enumerate() { media_col(w, if i == 0 { "media-col-database" } else { "" }, *m) });
        put!("media-size-supported", w => for (i, m) in MEDIA.iter().enumerate() {
            w.collection(if i == 0 { "media-size-supported" } else { "" }, |w| {
                w.member_int("x-dimension", m.1);
                w.member_int("y-dimension", m.2);
            })
        });
        for side in ["top", "bottom", "left", "right"] {
            let name = format!("media-{side}-margin-supported");
            if want(&name) {
                w.ints(ipp::INTEGER, &name, &[MARGIN]);
            }
        }
        put!("media-source-supported", w => w.str(KEYWORD, "media-source-supported", "main"));
        put!("media-type-supported", w => w.str(KEYWORD, "media-type-supported", "stationery"));
        // One toner cartridge, whose level follows the toner-low condition (PWG 5100.13 §6.5).
        put!("marker-names", w => w.str(NAME, "marker-names", "Black Toner"));
        put!("marker-colors", w => w.str(NAME, "marker-colors", "#000000"));
        put!("marker-types", w => w.str(KEYWORD, "marker-types", "toner"));
        put!("marker-levels", w => w.ints(ipp::INTEGER, "marker-levels", &[if state.toner_low { 5 } else { 80 }]));
        put!("marker-low-levels", w => w.ints(ipp::INTEGER, "marker-low-levels", &[10]));
        put!("marker-high-levels", w => w.ints(ipp::INTEGER, "marker-high-levels", &[100]));
        put!("job-creation-attributes-supported", w => w.strs(KEYWORD, "job-creation-attributes-supported", &["copies", "finishings", "media", "media-col", "orientation-requested", "output-bin", "print-color-mode", "print-quality", "printer-resolution", "sides"]));
    }
}

/// `name`, hashed, as a name-based UUID URN (RFC 9562 §5.5's layout, with SHA-256 for SHA-1).
pub fn name_uuid(name: &str) -> String {
    let h = Sha256::digest(name);
    let mut b = [0u8; 16];
    b.copy_from_slice(&h[..16]);
    b[6] = (b[6] & 0x0F) | 0x50;
    b[8] = (b[8] & 0x3F) | 0x80;
    let x: String = b.iter().map(|v| format!("{v:02x}")).collect();
    format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &x[..8],
        &x[8..12],
        &x[12..16],
        &x[16..20],
        &x[20..]
    )
}

/// A media-col value: size and margins (PWG 5100.7 §6.3).
fn media_col(w: &mut Writer, name: &str, (_, x, y): (&str, i32, i32)) {
    w.collection(name, |w| {
        w.member_collection("media-size", |w| {
            w.member_int("x-dimension", x);
            w.member_int("y-dimension", y);
        });
        for side in ["top", "bottom", "left", "right"] {
            w.member_int(&format!("media-{side}-margin"), MARGIN);
        }
        w.member(ipp::KEYWORD, "media-source", b"main");
        w.member(ipp::KEYWORD, "media-type", b"stationery");
    });
}

fn job_state_name(state: JobState) -> &'static str {
    match state {
        JobState::Pending => "pending",
        JobState::ProcessingStopped => "processing-stopped",
        JobState::Canceled => "canceled",
        JobState::Aborted => "aborted",
        JobState::Completed => "completed",
    }
}

/// A job's attributes (RFC 8011 §5.3), limited to `requested` when given.
fn job_attributes(
    w: &mut Writer,
    r: &Record,
    printer_uri: &str,
    state: &PrinterState,
    requested: Option<&[String]>,
) {
    let want = |name: &str| {
        requested.is_none_or(|q| {
            q.iter().any(|a| {
                a == name
                    || matches!(
                        a.as_str(),
                        "all" | "job-description" | "job-status" | "job-template"
                    )
            })
        })
    };
    let j = &r.job;
    if want("job-id") {
        w.int("job-id", j.id as i32);
    }
    if want("job-uri") {
        w.str(ipp::URI, "job-uri", &format!("{printer_uri}/{}", j.id));
    }
    if want("job-printer-uri") {
        w.str(ipp::URI, "job-printer-uri", printer_uri);
    }
    if want("job-name") {
        w.str(ipp::NAME, "job-name", &j.name);
    }
    if want("job-originating-user-name") {
        w.str(
            ipp::NAME,
            "job-originating-user-name",
            j.user.as_deref().unwrap_or("anonymous"),
        );
    }
    if want("job-state") {
        w.enm("job-state", j.state.ipp());
    }
    if want("job-state-reasons") {
        let reason = match j.state {
            JobState::Pending => "job-incoming",
            JobState::ProcessingStopped => "printer-stopped",
            JobState::Canceled => "job-canceled-by-user",
            JobState::Aborted => "aborted-by-system",
            JobState::Completed => "job-completed-successfully",
        };
        w.str(ipp::KEYWORD, "job-state-reasons", reason);
    }
    if want("job-state-message") {
        let message = match j.state {
            JobState::ProcessingStopped => state.message(),
            other => job_state_name(other).to_string(),
        };
        w.str(ipp::TEXT, "job-state-message", &message);
    }
    if want("document-format") && j.state != JobState::Pending {
        w.str(ipp::MIME, "document-format", &j.format);
    }
    if want("job-impressions-completed") {
        let done = if j.state == JobState::Completed {
            j.pages.unwrap_or(0)
        } else {
            0
        };
        w.int("job-impressions-completed", done as i32);
    }
    if want("job-k-octets") {
        w.int(
            "job-k-octets",
            j.bytes.div_ceil(1024).min(i32::MAX as u64) as i32,
        );
    }
    if want("time-at-creation") {
        w.int("time-at-creation", r.created as i32);
    }
    if want("time-at-processing") {
        w.int("time-at-processing", r.created as i32);
    }
    if want("time-at-completed") {
        match r.completed {
            Some(t) => w.int("time-at-completed", t as i32),
            // out-of-band no-value (RFC 8010 §3.5.2) until the job ends.
            None => w.attr(0x13, "time-at-completed", &[]),
        }
    }
}

/// The job a request names, by `job-id` or the number ending `job-uri`.
fn job_index(req: &Request, jobs: &[Record]) -> Option<usize> {
    let id = match req.op("job-id").and_then(|a| a.int()) {
        Some(id) => id as u32,
        None => req
            .op("job-uri")?
            .text()?
            .rsplit('/')
            .next()?
            .parse()
            .ok()?,
    };
    jobs.iter().position(|r| r.job.id == id)
}

/// A raw job's title, from a PJL `JOB NAME` or a PostScript `%%Title` comment near its start.
fn raw_title(data: &[u8]) -> Option<String> {
    let head = String::from_utf8_lossy(&data[..data.len().min(4096)]);
    let title = head.lines().find_map(|l| {
        let l = l.trim_start_matches('\u{1b}');
        if let Some(rest) = l.strip_prefix("%%Title:") {
            return Some(
                rest.trim()
                    .trim_matches(|c| c == '(' || c == ')')
                    .to_string(),
            );
        }
        let at = l.find("@PJL JOB NAME")?;
        Some(l[at..].split('"').nth(1)?.to_string())
    })?;
    (!title.is_empty()).then_some(title)
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

impl Printer for PrintService {
    fn jobs(&self) -> Vec<PrintJob> {
        self.lock().jobs.iter().map(|r| r.job.clone()).collect()
    }

    fn document(&self, id: u32) -> Option<Arc<Vec<u8>>> {
        let s = self.lock();
        let r = s.jobs.iter().find(|r| r.job.id == id)?;
        // A Send-Document in parts holds its start here too, but it is no document yet.
        if r.job.state == JobState::Pending {
            return None;
        }
        r.document.clone()
    }
}

/// The device and configuration descriptors: a raw interface when the device prints, and two
/// IPP-USB interfaces, each with a bulk OUT and a bulk IN endpoint (Printer Class 1.1 §4.1,
/// IPP-USB §4.1). Interfaces are numbered from 0 (USB 2.0 §9.6.5); the IPP-USB ones keep
/// their endpoints either way.
pub fn descriptors(identity: &Identity, raw: bool) -> (Vec<u8>, Vec<u8>) {
    let device = descriptors::device(identity, 64, 0, 0, 0);
    let mut body = Vec::new();
    let raw_interface = raw.then_some((RAW_EP, 2u8));
    let interfaces: Vec<(u8, u8)> = raw_interface
        .into_iter()
        .chain([(IPP_EPS[0], 4), (IPP_EPS[1], 4)])
        .collect();
    for (number, (ep, protocol)) in interfaces.iter().copied().enumerate() {
        body.extend_from_slice(&[
            9,
            descriptors::DT_INTERFACE,
            number as u8,
            0,
            2,
            0x07,
            0x01,
            protocol,
            0,
        ]);
        for address in [ep, 0x80 | ep] {
            body.extend_from_slice(&[7, descriptors::DT_ENDPOINT, address, 0x02]);
            body.extend_from_slice(&MAX_PACKET.to_le_bytes());
            body.push(0);
        }
    }
    let total = (9 + body.len()) as u16;
    let mut configuration = vec![9, descriptors::DT_CONFIGURATION];
    configuration.extend_from_slice(&total.to_le_bytes());
    // Self-powered, as printers and scanners are, drawing 2 mA from the bus.
    configuration.extend_from_slice(&[interfaces.len() as u8, 1, 0, 0xC0, 1]);
    configuration.extend_from_slice(&body);
    (device, configuration)
}

impl UsbInner {
    /// Start connection `i` afresh: nothing half-received, queued or left to answer.
    fn restart(&mut self, i: usize) {
        self.connections[i].reset();
        self.responses[i].clear();
        self.waiting[i].clear();
        self.answering[i] = false;
        self.generation[i] += 1;
    }
}

struct UsbInner {
    configured: bool,
    /// The HTTP connection on each IPP-USB interface, and the response bytes it has for the
    /// host.
    connections: [HttpConnection; 2],
    responses: [VecDeque<u8>; 2],
    /// What each connection asked and is not yet answered, in order, and whether it is being
    /// answered (a page may be rendering on its own thread). HTTP/1.1 answers in order, so
    /// a request waits behind a page; the other connection does not.
    waiting: [VecDeque<HttpEvent>; 2],
    answering: [bool; 2],
    /// Counts each connection's restarts, so a page that finishes rendering after one is
    /// dropped instead of answering the new connection.
    generation: [u64; 2],
    /// The raw interface's job so far, and when its last bytes came.
    raw: Vec<u8>,
    raw_last: Option<Instant>,
    raw_bytes: u64,
}

/// The printer, scanner or multifunction printer as a USB device.
/// What a printer or a scanner serves over HTTP, whatever carries the HTTP: IPP and a status
/// page from the printer, eSCL under `/eSCL/` from the scanner. [`UsbPrinter`] carries it over
/// IPP-USB; a TCP port carries it as a network printer's embedded server does.
pub struct PrinterServices {
    /// The IPP printer: absent on a scanner.
    service: Option<Arc<PrintService>>,
    /// The eSCL scanner: on a scanner, or a printer plugged with `--scanner`.
    scanner: Option<Arc<ScanService>>,
}

impl PrinterServices {
    /// A printer; with `scan`, one that scans too (a multifunction printer).
    pub fn printer(product: &str, serial: &str, scan: bool) -> Self {
        let service = PrintService::new(product, serial);
        // One device, one UUID: the scanner's is the printer's, as ipp-usb and Bonjour
        // advertise both under it.
        let scanner = scan.then(|| ScanService::new(product, serial, &service.uuid()));
        PrinterServices {
            service: Some(service),
            scanner,
        }
    }

    /// A scanner, with no printer.
    pub fn scanner(product: &str, serial: &str) -> Self {
        let scanner = ScanService::new(
            product,
            serial,
            &name_uuid(&format!("agent-hardware scanner {serial}")),
        );
        PrinterServices {
            service: None,
            scanner: Some(scanner),
        }
    }

    /// The print service, on a device that prints.
    pub fn service(&self) -> Option<&PrintService> {
        self.service.as_deref()
    }

    /// The scan service, on a device that scans.
    pub fn scan_service(&self) -> Option<&ScanService> {
        self.scanner.as_deref()
    }

    /// A printer's conditions, and its scanner's on a multifunction printer.
    pub fn set_state(&self, state: PrinterState) {
        if let Some(service) = &self.service {
            service.set_state(state);
        }
        if let (Some(scanner), Some(scan)) = (&self.scanner, state.scanner) {
            scanner.set_state(scan);
        }
    }

    pub fn set_scanner_state(&self, state: ScannerState) {
        if let Some(scanner) = &self.scanner {
            scanner.set_state(state);
        }
    }

    /// The printer's view with its scanner's under `scanner`, or a scanner's alone.
    pub fn view(&self) -> Value {
        match &self.service {
            Some(service) => {
                let mut v = service.view();
                if let Some(scanner) = &self.scanner {
                    v["scanner"] = scanner.view();
                }
                v
            }
            None => self.scanner.as_ref().map_or(Value::Null, |s| s.view()),
        }
    }

    /// Answer one HTTP request: eSCL to the scanner, IPP and the status page to the printer.
    /// A service the device lacks answers 404, as IPP-USB devices do for what they don't
    /// offer (ipp-usb then leaves that service out). A scanned page may be left to render.
    pub fn answer(&self, req: HttpRequest) -> Answer {
        let not_found = || http::response(404, "Not Found", "text/plain", b"not found\n");
        if req.path.starts_with("/eSCL/") {
            return self
                .scanner
                .as_ref()
                .map_or_else(|| Answer::Now(not_found()), |s| s.answer(&req));
        }
        Answer::Now(match (&self.service, &self.scanner) {
            (Some(service), _) => service.http(req),
            (None, Some(scanner)) if req.method == "GET" && req.path == "/" => {
                let page = format!(
                    "<!DOCTYPE html><html><head><title>{0}</title></head><body><h1>{0}</h1><p>{1}</p></body></html>",
                    escape(&scanner.make_and_model()),
                    escape(&scanner.status_line())
                );
                http::response(200, "OK", "text/html; charset=utf-8", page.as_bytes())
            }
            _ => not_found(),
        })
    }
}

pub struct UsbPrinter {
    identity: Identity,
    device_descriptor: Vec<u8>,
    configuration: Vec<u8>,
    /// The printer (with the raw interface) or scanner behind the IPP-USB interfaces.
    services: PrinterServices,
    inner: Mutex<UsbInner>,
    ready: Notify,
    /// Itself, for a page rendering on its own thread to answer through. wasm32 renders in
    /// place, having no threads.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    me: Weak<UsbPrinter>,
}

impl UsbPrinter {
    /// A printer; with `scan`, one that scans too (a multifunction printer).
    pub fn new(identity: Identity, scan: bool) -> Arc<Self> {
        let services = PrinterServices::printer(&identity.product, &identity.serial, scan);
        Self::build(identity, services)
    }

    /// A scanner: IPP-USB interfaces serving eSCL only.
    pub fn scanner(identity: Identity) -> Arc<Self> {
        let services = PrinterServices::scanner(&identity.product, &identity.serial);
        Self::build(identity, services)
    }

    fn build(identity: Identity, services: PrinterServices) -> Arc<Self> {
        let (device_descriptor, configuration) = descriptors(&identity, services.service.is_some());
        Arc::new_cyclic(|me| UsbPrinter {
            identity,
            device_descriptor,
            configuration,
            services,
            inner: Mutex::new(UsbInner {
                configured: false,
                connections: [
                    HttpConnection::new(MAX_DOCUMENT + 64 * 1024),
                    HttpConnection::new(MAX_DOCUMENT + 64 * 1024),
                ],
                responses: [VecDeque::new(), VecDeque::new()],
                waiting: [VecDeque::new(), VecDeque::new()],
                answering: [false; 2],
                generation: [0; 2],
                raw: Vec::new(),
                raw_last: None,
                raw_bytes: 0,
            }),
            ready: Notify::new(),
            me: me.clone(),
        })
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    pub fn services(&self) -> &PrinterServices {
        &self.services
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, UsbInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn configured(&self) -> bool {
        self.lock().configured
    }

    /// What `get` reports: the services' view, with the USB device's raw interface and port
    /// status on a printer.
    pub fn view(&self) -> Value {
        let (configured, raw_bytes, raw_waiting) = {
            let s = self.lock();
            (s.configured, s.raw_bytes, !s.raw.is_empty())
        };
        let mut v = self.services.view();
        if let Some(service) = &self.services.service {
            let port = service.port_status();
            v["raw"] = json!({ "bytes": raw_bytes, "receiving": raw_waiting });
            v["port_status"] = json!({ "paper_empty": port & 0x20 != 0, "selected": port & 0x10 != 0, "error": port & 0x08 == 0 });
        }
        v["configured"] = json!(configured);
        v
    }

    /// Answer one HTTP request, whichever interface carried it.
    pub fn http(&self, req: HttpRequest) -> Vec<u8> {
        self.services.answer(req).now()
    }

    /// Answer connection `i`'s waiting requests in order, until none is left or a page has
    /// to render. A page renders on a thread of its own, which goes on answering after it,
    /// so the USB device keeps serving the other connection and its control requests
    /// meanwhile. wasm32 has no threads: there the page renders here.
    fn answer_waiting(&self, i: usize) {
        loop {
            let (event, generation) = {
                let mut s = self.lock();
                let Some(event) = s.waiting[i].pop_front() else {
                    s.answering[i] = false;
                    return;
                };
                (event, s.generation[i])
            };
            let answer = match event {
                HttpEvent::Continue => Answer::Now(b"HTTP/1.1 100 Continue\r\n\r\n".to_vec()),
                HttpEvent::Request(req) => self.services.answer(req),
                HttpEvent::Malformed => Answer::Now(http::response(
                    400,
                    "Bad Request",
                    "text/plain",
                    b"malformed request\n",
                )),
            };
            let bytes = match answer {
                Answer::Now(bytes) => bytes,
                #[cfg(not(target_arch = "wasm32"))]
                Answer::Render(render) => {
                    let Some(me) = self.me.upgrade() else { return };
                    std::thread::spawn(move || {
                        if me.respond(i, generation, render()) {
                            me.answer_waiting(i);
                        }
                    });
                    return;
                }
                #[cfg(target_arch = "wasm32")]
                Answer::Render(render) => render(),
            };
            if !self.respond(i, generation, bytes) {
                return;
            }
        }
    }

    /// Queue `bytes` for the host on connection `i`, unless the connection restarted since
    /// `generation` (its new client asked nothing of them, and answering it is the caller
    /// of the restart's job now). Whether it was queued.
    fn respond(&self, i: usize, generation: u64, bytes: Vec<u8>) -> bool {
        {
            let mut s = self.lock();
            if s.generation[i] != generation {
                return false;
            }
            s.responses[i].extend(bytes);
        }
        self.ready.notify_one();
        true
    }

    /// The IEEE 1284 device id GET_DEVICE_ID returns: the printer's, or a scanner's.
    fn device_id(&self) -> String {
        match &self.services.service {
            Some(service) => service.device_id(),
            None => format!(
                "MFG:agent-hardware;MDL:{0};CLS:SCANNER;DES:agent-hardware {0};SN:{1};",
                self.identity.product, self.identity.serial
            ),
        }
    }

    /// GET_PORT_STATUS' byte: the printer's, or on a scanner on line with no error.
    fn port_status(&self) -> u8 {
        self.services
            .service
            .as_ref()
            .map_or(0x18, |s| s.port_status())
    }

    /// End the raw job if its bytes stopped coming, or at once with `force`.
    fn flush_raw(&self, force: bool) {
        let data = {
            let mut s = self.lock();
            let idle = s.raw_last.is_some_and(|t| t.elapsed() >= RAW_IDLE);
            if s.raw.is_empty() || !(force || idle) {
                return;
            }
            s.raw_last = None;
            std::mem::take(&mut s.raw)
        };
        if let Some(service) = &self.services.service {
            service.raw_job(data);
        }
    }

    /// Which IPP-USB interface `ep` belongs to.
    fn ipp_slot(ep: u32) -> Option<usize> {
        IPP_EPS.iter().position(|&e| u32::from(e) == ep)
    }
}

impl Function for UsbPrinter {
    fn control(&self, setup: Setup, _data: &[u8]) -> ControlReply {
        const SET_CONFIGURATION: u8 = 0x09;
        const SET_INTERFACE: u8 = 0x0B;
        // Printer Class 1.1 §4.2: class requests to an interface.
        const GET_DEVICE_ID: u8 = 0x00;
        const GET_PORT_STATUS: u8 = 0x01;
        const SOFT_RESET: u8 = 0x02;
        match (setup.kind(), setup.recipient(), setup.request) {
            // A new configuration starts every interface afresh (USB 2.0 §9.4.7), as MSC
            // resets its phase: a restarted ipp-usb or a rebooted host must not read the last
            // client's queued answers, or its HTTP stream is a response behind. A raw job cut
            // short ends with what arrived.
            (0, 0, SET_CONFIGURATION) => {
                {
                    let mut s = self.lock();
                    s.configured = setup.value == 1;
                    for i in 0..IPP_EPS.len() {
                        s.restart(i);
                    }
                }
                self.flush_raw(true);
                ControlReply::Ack
            }
            // Each interface has only alternate setting 0; ipp-usb selects it anyway.
            (0, 1, SET_INTERFACE) if setup.value == 0 => ControlReply::Ack,
            (1, 1, GET_DEVICE_ID) => {
                // Two bytes of length, big-endian and counting themselves, then the id.
                let id = self.device_id();
                let mut d = ((id.len() + 2) as u16).to_be_bytes().to_vec();
                d.extend_from_slice(id.as_bytes());
                ControlReply::Data(d)
            }
            (1, 1, GET_PORT_STATUS) => ControlReply::Data(vec![self.port_status()]),
            // Flush the interface's buffers without changing its configuration (§4.2.3).
            (1, 1 | 3, SOFT_RESET) => {
                let interface = (setup.index & 0xFF) as usize;
                // The IPP-USB interfaces follow the raw one where there is one.
                let first_ipp = usize::from(self.services.service.is_some());
                if interface == 0 && self.services.service.is_some() {
                    self.flush_raw(true);
                } else if let Some(i) = interface.checked_sub(first_ipp).filter(|i| *i < 2) {
                    let mut s = self.lock();
                    s.restart(i);
                }
                ControlReply::Ack
            }
            _ => standard(
                setup,
                &self.identity,
                &self.device_descriptor,
                &self.configuration,
            )
            .unwrap_or(ControlReply::Stall),
        }
    }

    fn poll_in(&self, ep: u32, max_len: usize) -> Option<Vec<u8>> {
        // The raw interface's back channel has nothing to say, as a printer that sends no
        // status unasked: the host's read waits.
        let i = Self::ipp_slot(ep)?;
        let mut s = self.lock();
        let out = &mut s.responses[i];
        if out.is_empty() {
            return None;
        }
        let n = out.len().min(max_len);
        Some(out.drain(..n).collect())
    }

    fn unpoll_in(&self, ep: u32, data: Vec<u8>) {
        let Some(i) = Self::ipp_slot(ep) else { return };
        let mut s = self.lock();
        data.into_iter()
            .rev()
            .for_each(|b| s.responses[i].push_front(b));
    }

    fn has_in(&self, ep: u32) -> bool {
        (ep == u32::from(RAW_EP) && self.services.service.is_some()) || Self::ipp_slot(ep).is_some()
    }

    fn ready(&self) -> &Notify {
        &self.ready
    }

    fn has_out(&self, ep: u32) -> bool {
        self.has_in(ep)
    }

    fn bulk_out(&self, ep: u32, data: &[u8]) -> bool {
        if ep == u32::from(RAW_EP) && self.services.service.is_some() {
            let mut s = self.lock();
            s.raw_bytes += data.len() as u64;
            let room = MAX_DOCUMENT.saturating_sub(s.raw.len());
            s.raw.extend_from_slice(&data[..data.len().min(room)]);
            s.raw_last = Some(Instant::now());
            return true;
        }
        let Some(i) = Self::ipp_slot(ep) else {
            return false;
        };
        let events = self.lock().connections[i].push(data);
        if events.is_empty() {
            return true;
        }
        {
            let mut s = self.lock();
            s.waiting[i].extend(events);
            if s.answering[i] {
                // Behind a page that is rendering: its thread answers these after it.
                return true;
            }
            s.answering[i] = true;
        }
        self.answer_waiting(i);
        true
    }

    fn tick_interval(&self) -> Option<std::time::Duration> {
        Some(std::time::Duration::from_millis(250))
    }

    fn tick(&self) {
        self.flush_raw(false);
        if let Some(service) = &self.services.service {
            service.expire();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Response bytes the host discarded are sent again, first.
    #[test]
    fn discarded_response_bytes_are_sent_again() {
        let p = UsbPrinter::new(identity(), false);
        let ep = u32::from(IPP_EPS[0]);
        p.lock().responses[0].extend(b"HTTP/1.1 200 OK\r\n");
        let first = p.poll_in(ep, 4).unwrap();
        p.unpoll_in(ep, first);
        assert_eq!(p.poll_in(ep, 512).unwrap(), b"HTTP/1.1 200 OK\r\n");
    }
    use agent_hardware_core::http::{HttpConnection, HttpEvent};

    fn identity() -> Identity {
        Identity {
            vendor_id: 0x1209,
            product_id: 0x0011,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "Printer".into(),
            serial: "AH-prn1".into(),
        }
    }

    fn ipp_request(op: u16, attrs: &[(u8, &str, &[u8])], data: &[u8]) -> Vec<u8> {
        let mut b = vec![2, 0];
        b.extend_from_slice(&op.to_be_bytes());
        b.extend_from_slice(&1u32.to_be_bytes());
        b.push(ipp::OPERATION_GROUP);
        for (tag, name, value) in [
            (ipp::CHARSET, "attributes-charset", &b"utf-8"[..]),
            (ipp::LANGUAGE, "attributes-natural-language", b"en"),
        ]
        .iter()
        .chain(attrs)
        {
            b.push(*tag);
            b.extend_from_slice(&(name.len() as u16).to_be_bytes());
            b.extend_from_slice(name.as_bytes());
            b.extend_from_slice(&(value.len() as u16).to_be_bytes());
            b.extend_from_slice(value);
        }
        b.push(ipp::END_OF_ATTRIBUTES);
        b.extend_from_slice(data);
        b
    }

    /// Send an IPP request as HTTP on the first IPP-USB interface and read the IPP response.
    fn call(p: &UsbPrinter, body: &[u8]) -> Request {
        let mut http = format!("POST /ipp/print HTTP/1.1\r\nHost: localhost:60000\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
        http.extend_from_slice(body);
        // In pieces, as bulk transfers split it.
        for piece in http.chunks(100) {
            assert!(p.bulk_out(2, piece));
        }
        let mut response = Vec::new();
        while let Some(d) = p.poll_in(0x2, 512) {
            response.extend(d);
        }
        let end = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        assert!(response.starts_with(b"HTTP/1.1 200 OK"));
        Request::parse(&response[end + 4..]).unwrap().0
    }

    #[test]
    fn descriptors_are_well_formed() {
        let (d, c) = descriptors(&identity(), true);
        assert_eq!(d.len(), 18);
        assert_eq!(u16::from_le_bytes([c[2], c[3]]) as usize, c.len());
        assert_eq!(c.len(), 9 + 3 * (9 + 2 * 7));
        // Interface 1 is IPP over USB.
        assert_eq!(&c[9 + 23 + 5..9 + 23 + 8], &[0x07, 0x01, 0x04]);
    }

    #[test]
    fn class_requests() {
        let p = UsbPrinter::new(identity(), false);
        let id = |p: &UsbPrinter| match p.control(
            Setup {
                request_type: 0xA1,
                request: 0,
                value: 0,
                index: 0,
                length: 1024,
            },
            &[],
        ) {
            ControlReply::Data(d) => d,
            other => panic!("{other:?}"),
        };
        let d = id(&p);
        assert_eq!(u16::from_be_bytes([d[0], d[1]]) as usize, d.len());
        assert!(String::from_utf8_lossy(&d[2..])
            .starts_with("MFG:agent-hardware;MDL:Printer;CMD:PDF,PWGRaster,URF;"));
        let status = |p: &UsbPrinter| {
            p.control(
                Setup {
                    request_type: 0xA1,
                    request: 1,
                    value: 0,
                    index: 0,
                    length: 1,
                },
                &[],
            )
        };
        assert_eq!(status(&p), ControlReply::Data(vec![0x18]));
        p.services().set_state(PrinterState {
            out_of_paper: true,
            ..Default::default()
        });
        assert_eq!(status(&p), ControlReply::Data(vec![0x30]));
        p.services().set_state(PrinterState {
            offline: true,
            ..Default::default()
        });
        assert_eq!(status(&p), ControlReply::Data(vec![0x00]));
    }

    #[test]
    fn prints_over_ipp_usb() {
        let p = UsbPrinter::new(identity(), false);
        let attrs = call(&p, &ipp_request(GET_PRINTER_ATTRIBUTES, &[], b""));
        assert_eq!(
            attrs
                .attr(ipp::PRINTER_GROUP, "printer-state")
                .unwrap()
                .int(),
            Some(3)
        );
        assert_eq!(
            attrs
                .attr(ipp::PRINTER_GROUP, "printer-uri-supported")
                .unwrap()
                .text()
                .as_deref(),
            Some("ipp://localhost:60000/ipp/print")
        );
        assert_eq!(
            attrs
                .attr(ipp::PRINTER_GROUP, "document-format-supported")
                .unwrap()
                .texts(),
            FORMATS
        );

        let pdf = b"%PDF-1.4\n<</Type /Page>> <</Type /Page>>";
        let r = call(
            &p,
            &ipp_request(
                PRINT_JOB,
                &[
                    (ipp::NAME, "job-name", b"report"),
                    (ipp::MIME, "document-format", PDF.as_bytes()),
                ],
                pdf,
            ),
        );
        assert_eq!(r.attr(ipp::JOB_GROUP, "job-id").unwrap().int(), Some(1));
        assert_eq!(r.attr(ipp::JOB_GROUP, "job-state").unwrap().int(), Some(9));
        let jobs = p.services().service().unwrap().jobs();
        assert_eq!(
            (
                jobs[0].name.as_str(),
                jobs[0].format.as_str(),
                jobs[0].pages,
                jobs[0].bytes
            ),
            ("report", PDF, Some(2), pdf.len() as u64)
        );
        assert_eq!(
            p.services()
                .service()
                .unwrap()
                .document(1)
                .unwrap()
                .as_slice(),
            pdf
        );

        let r = call(
            &p,
            &ipp_request(
                PRINT_JOB,
                &[(ipp::MIME, "document-format", b"text/plain")],
                b"hi",
            ),
        );
        let (version, status) = (r.version, r.operation);
        assert_eq!((version, status), ([2, 0], status::FORMAT_NOT_SUPPORTED));
    }

    #[test]
    fn stopped_printers_hold_jobs() {
        let p = UsbPrinter::new(identity(), false);
        p.services().set_state(PrinterState {
            jam: true,
            ..Default::default()
        });
        let attrs = call(
            &p,
            &ipp_request(
                GET_PRINTER_ATTRIBUTES,
                &[
                    (ipp::KEYWORD, "requested-attributes", b"printer-state"),
                    (ipp::KEYWORD, "", b"printer-state-reasons"),
                ],
                b"",
            ),
        );
        assert_eq!(
            attrs
                .attr(ipp::PRINTER_GROUP, "printer-state")
                .unwrap()
                .int(),
            Some(5)
        );
        assert_eq!(
            attrs
                .attr(ipp::PRINTER_GROUP, "printer-state-reasons")
                .unwrap()
                .texts(),
            ["media-jam-error"]
        );
        assert!(
            attrs.attr(ipp::PRINTER_GROUP, "printer-name").is_none(),
            "only what was asked"
        );

        // Create-Job, then Send-Document with the document, as CUPS sends it.
        let r = call(
            &p,
            &ipp_request(CREATE_JOB, &[(ipp::NAME, "job-name", b"memo")], b""),
        );
        assert_eq!(r.attr(ipp::JOB_GROUP, "job-state").unwrap().int(), Some(3));
        let r = call(
            &p,
            &ipp_request(
                SEND_DOCUMENT,
                &[
                    (ipp::INTEGER, "job-id", &1i32.to_be_bytes()),
                    (ipp::BOOLEAN, "last-document", &[1]),
                    (ipp::MIME, "document-format", OCTET_STREAM.as_bytes()),
                ],
                b"%PDF-1.7 x",
            ),
        );
        assert_eq!(r.attr(ipp::JOB_GROUP, "job-state").unwrap().int(), Some(6));
        assert_eq!(
            p.services().service().unwrap().jobs()[0].format,
            PDF,
            "sniffed"
        );

        let r = call(&p, &ipp_request(GET_JOBS, &[], b""));
        assert_eq!(
            r.groups
                .iter()
                .filter(|(g, _)| *g == ipp::JOB_GROUP)
                .count(),
            1,
            "one job not completed"
        );
        p.services().set_state(PrinterState::default());
        let r = call(
            &p,
            &ipp_request(
                GET_JOB_ATTRIBUTES,
                &[(ipp::URI, "job-uri", b"ipp://localhost/ipp/print/1")],
                b"",
            ),
        );
        assert_eq!(r.attr(ipp::JOB_GROUP, "job-state").unwrap().int(), Some(9));
        let r = call(
            &p,
            &ipp_request(
                CANCEL_JOB,
                &[(ipp::INTEGER, "job-id", &1i32.to_be_bytes())],
                b"",
            ),
        );
        assert_eq!(r.operation, status::NOT_POSSIBLE);
    }

    /// An IPP request straight to the service, as if its HTTP body had been cut short or not.
    fn direct(p: &PrintService, body: &[u8], truncated: bool) -> Request {
        let (req, data) = Request::parse(body).unwrap();
        Request::parse(&p.ipp(&req, data.to_vec(), truncated, "localhost"))
            .unwrap()
            .0
    }

    fn job_id(id: i32) -> (u8, &'static str, [u8; 4]) {
        (ipp::INTEGER, "job-id", id.to_be_bytes())
    }

    #[test]
    fn set_configuration_starts_afresh() {
        let p = UsbPrinter::new(identity(), false);
        // A client that left an answer unread and a request half sent, and a raw job.
        let body = ipp_request(GET_PRINTER_ATTRIBUTES, &[], b"");
        let mut http = format!("POST /ipp/print HTTP/1.1\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
        http.extend_from_slice(&body);
        assert!(p.bulk_out(2, &http));
        assert!(p.bulk_out(
            2,
            b"POST /ipp/print HTTP/1.1\r\nContent-Length: 500\r\n\r\nhalf"
        ));
        assert!(p.bulk_out(1, b"%!PS"));
        assert!(
            p.has_in(2) && p.poll_in(2, 1).is_some(),
            "an answer is queued"
        );

        assert_eq!(
            p.control(
                Setup {
                    request_type: 0x00,
                    request: 0x09,
                    value: 1,
                    index: 0,
                    length: 0
                },
                &[]
            ),
            ControlReply::Ack
        );
        assert_eq!(p.poll_in(2, 512), None, "the old answer is gone");
        let jobs = p.services().service().unwrap().jobs();
        assert_eq!(
            (jobs.len(), jobs[0].channel, jobs[0].format.as_str()),
            (1, PrintChannel::Raw, agent_hardware_core::POSTSCRIPT),
            "the raw job ended"
        );
        // The next client's request is answered from its first byte.
        let r = call(&p, &ipp_request(GET_PRINTER_ATTRIBUTES, &[], b""));
        assert_eq!(
            r.attr(ipp::PRINTER_GROUP, "printer-state").unwrap().int(),
            Some(3)
        );
    }

    #[test]
    fn send_document_too_large_aborts_the_job() {
        let p = PrintService::new("Printer", "AH-prn1");
        direct(&p, &ipp_request(CREATE_JOB, &[], b""), false);
        let (tag, name, id) = job_id(1);
        let r = direct(
            &p,
            &ipp_request(
                SEND_DOCUMENT,
                &[(tag, name, &id), (ipp::BOOLEAN, "last-document", &[0])],
                b"%PDF-1.7 part",
            ),
            false,
        );
        assert_eq!(r.operation, status::OK);
        let r = direct(
            &p,
            &ipp_request(
                SEND_DOCUMENT,
                &[(tag, name, &id), (ipp::BOOLEAN, "last-document", &[1])],
                b"and the rest",
            ),
            true,
        );
        assert_eq!(r.operation, status::TOO_LARGE);
        let job = &p.jobs()[0];
        assert_eq!((job.state, job.kept), (JobState::Aborted, false));
        assert!(p.document(1).is_none());
        let r = direct(
            &p,
            &ipp_request(GET_JOB_ATTRIBUTES, &[(tag, name, &id)], b""),
            false,
        );
        assert_eq!(r.attr(ipp::JOB_GROUP, "job-state").unwrap().int(), Some(8));
        assert!(r
            .attr(ipp::JOB_GROUP, "time-at-completed")
            .unwrap()
            .int()
            .is_some());
    }

    #[test]
    fn canceling_a_pending_job_drops_its_parts() {
        let p = PrintService::new("Printer", "AH-prn1");
        direct(&p, &ipp_request(CREATE_JOB, &[], b""), false);
        let (tag, name, id) = job_id(1);
        direct(
            &p,
            &ipp_request(
                SEND_DOCUMENT,
                &[(tag, name, &id), (ipp::BOOLEAN, "last-document", &[0])],
                b"%PDF-1.7 part",
            ),
            false,
        );
        let r = direct(
            &p,
            &ipp_request(CANCEL_JOB, &[(tag, name, &id)], b""),
            false,
        );
        assert_eq!(r.operation, status::OK);
        let job = &p.jobs()[0];
        assert_eq!((job.state, job.kept), (JobState::Canceled, false));
        assert!(
            p.document(1).is_none(),
            "the partial document is not served as the job's"
        );
    }

    #[test]
    fn documents_arrive_in_parts_and_stale_jobs_abort() {
        let p = PrintService::new("Printer", "AH-prn1");
        direct(&p, &ipp_request(CREATE_JOB, &[], b""), false);
        let (tag, name, id) = job_id(1);
        direct(
            &p,
            &ipp_request(
                SEND_DOCUMENT,
                &[(tag, name, &id), (ipp::BOOLEAN, "last-document", &[0])],
                b"%PDF-1.7 ",
            ),
            false,
        );
        direct(
            &p,
            &ipp_request(
                SEND_DOCUMENT,
                &[(tag, name, &id), (ipp::BOOLEAN, "last-document", &[1])],
                b"<</Type /Page>>",
            ),
            false,
        );
        assert_eq!(
            p.document(1).unwrap().as_slice(),
            b"%PDF-1.7 <</Type /Page>>"
        );

        direct(&p, &ipp_request(CREATE_JOB, &[], b""), false);
        p.expire_at(p.up_time() + MULTIPLE_OPERATION_TIME_OUT);
        assert_eq!(
            p.jobs()[1].state,
            JobState::Pending,
            "still within the time-out"
        );
        p.expire_at(p.up_time() + MULTIPLE_OPERATION_TIME_OUT + 1);
        assert_eq!(p.jobs()[1].state, JobState::Aborted);
        assert_eq!(
            p.jobs()[0].state,
            JobState::Completed,
            "a finished job stays"
        );
    }

    #[test]
    fn raw_jobs_end_when_bytes_stop() {
        let p = UsbPrinter::new(identity(), false);
        assert!(p.bulk_out(1, b"\x1b%-12345X@PJL JOB NAME=\"letter\"\r\n"));
        assert!(p.bulk_out(1, b"@PJL ENTER LANGUAGE=PDF\r\n%PDF-1.4 <</Type /Page>>"));
        p.tick();
        assert!(
            p.services().service().unwrap().jobs().is_empty(),
            "still coming"
        );
        p.flush_raw(true);
        let jobs = p.services().service().unwrap().jobs();
        assert_eq!(
            (
                jobs[0].name.as_str(),
                jobs[0].format.as_str(),
                jobs[0].channel
            ),
            ("letter", PDF, PrintChannel::Raw)
        );
    }

    #[test]
    fn http_status_page_and_unknown_paths() {
        let mut c = HttpConnection::new(1024);
        let ev = c.push(b"GET / HTTP/1.1\r\n\r\nGET /eSCL/ScannerCapabilities HTTP/1.1\r\n\r\n");
        let [HttpEvent::Request(page), HttpEvent::Request(scan)] = &ev[..] else {
            panic!("{ev:?}")
        };
        // A printer has no scanner; a multifunction printer and a scanner do.
        let p = UsbPrinter::new(identity(), false);
        assert!(p.http(page.clone()).starts_with(b"HTTP/1.1 200 OK"));
        assert!(p.http(scan.clone()).starts_with(b"HTTP/1.1 404"));
        let mfp = UsbPrinter::new(identity(), true);
        assert!(mfp.http(scan.clone()).starts_with(b"HTTP/1.1 200 OK"));
        let scanner = UsbPrinter::scanner(identity());
        assert!(scanner.http(scan.clone()).starts_with(b"HTTP/1.1 200 OK"));
        assert!(scanner.http(page.clone()).starts_with(b"HTTP/1.1 200 OK"));
    }

    #[test]
    fn scanners_have_no_raw_interface() {
        let (_, c) = descriptors(&identity(), false);
        assert_eq!((c.len(), c[4]), (9 + 2 * (9 + 2 * 7), 2));
        // Interface 0 is IPP over USB, on endpoint 2.
        assert_eq!(&c[9 + 2..9 + 8], &[0, 0, 2, 0x07, 0x01, 0x04]);
        assert_eq!(c[9 + 9 + 2], 0x02);
        let p = UsbPrinter::scanner(identity());
        assert!(!p.has_out(1) && p.has_out(2) && p.has_out(3));
        assert!(!p.bulk_out(1, b"%!PS"));
        // A scanner-only IPP request is not found: ipp-usb then advertises eSCL alone.
        let body = ipp_request(GET_PRINTER_ATTRIBUTES, &[], b"");
        let mut http = format!("POST /ipp/print HTTP/1.1\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
        http.extend_from_slice(&body);
        assert!(p.bulk_out(2, &http));
        assert!(p.poll_in(2, 512).unwrap().starts_with(b"HTTP/1.1 404"));
        let id = match p.control(
            Setup {
                request_type: 0xA1,
                request: 0,
                value: 0,
                index: 0,
                length: 1024,
            },
            &[],
        ) {
            ControlReply::Data(d) => d,
            other => panic!("{other:?}"),
        };
        assert!(String::from_utf8_lossy(&id[2..]).contains("CLS:SCANNER;"));
    }

    #[test]
    fn multifunction_conditions_reach_the_scanner() {
        let p = UsbPrinter::new(identity(), true);
        p.services().set_state(PrinterState {
            jam: true,
            scanner: Some(ScannerState {
                cover_open: true,
                ..Default::default()
            }),
            ..Default::default()
        });
        assert!(p.services().service().unwrap().state().jam);
        assert!(p.services().scan_service().unwrap().state().cover_open);
        assert_eq!(p.view()["scanner"]["adf"], "cover-open");
    }
    /// SET_CONFIGURATION 1 (USB 2.0 §9.4.7), as the host sends it on enumeration.
    fn configure(p: &UsbPrinter) {
        p.control(
            Setup {
                request_type: 0,
                request: 0x09,
                value: 1,
                index: 0,
                length: 0,
            },
            &[],
        );
    }

    /// Everything queued on bulk IN `ep`, waiting up to 30 s for `n` responses' status lines.
    fn read_responses(p: &UsbPrinter, ep: u32, n: usize) -> String {
        let mut got = Vec::new();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while String::from_utf8_lossy(&got).matches("HTTP/1.1 ").count() < n
            && std::time::Instant::now() < until
        {
            match p.poll_in(ep, 1 << 20) {
                Some(d) => got.extend(d),
                None => std::thread::sleep(std::time::Duration::from_millis(5)),
            }
        }
        String::from_utf8_lossy(&got).into_owned()
    }

    #[test]
    fn a_page_renders_while_the_other_connection_answers() {
        let p = UsbPrinter::scanner(identity());
        configure(&p);
        let settings = "<scan:ScanSettings><pwg:InputSource>Platen</pwg:InputSource><scan:XResolution>600</scan:XResolution>\
                        <scan:YResolution>600</scan:YResolution><pwg:DocumentFormat>image/png</pwg:DocumentFormat></scan:ScanSettings>";
        let post = format!("POST /eSCL/ScanJobs HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{settings}", settings.len());
        assert!(p.bulk_out(2, post.as_bytes()));
        let created = read_responses(&p, 2, 1);
        let location = created
            .lines()
            .find_map(|l| l.strip_prefix("Location: http://localhost"))
            .expect("a Location")
            .to_string();
        // A 600 dpi page, then a status request behind it on the same connection.
        let next = format!("GET {location}/NextDocument HTTP/1.1\r\nHost: localhost\r\n\r\nGET /eSCL/ScannerStatus HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(p.bulk_out(2, next.as_bytes()));
        // The other connection answers at once, the page still rendering or not.
        assert!(p.bulk_out(
            3,
            b"GET /eSCL/ScannerStatus HTTP/1.1\r\nHost: localhost\r\n\r\n"
        ));
        assert!(p
            .poll_in(3, 1 << 20)
            .is_some_and(|d| d.starts_with(b"HTTP/1.1 200 OK")));
        // On the first connection, in the order asked: the page, then the status.
        let answers = read_responses(&p, 2, 2);
        let page = answers.find("Content-Type: image/png").expect("the page");
        let status = answers.find("<scan:ScannerStatus").expect("the status");
        assert!(page < status, "answers in the order asked");
        assert_eq!(
            agent_hardware_core::Scanner::scans(p.services().scan_service().unwrap())[0].pages[0]
                .pixels,
            [5100, 7016]
        );
    }

    #[test]
    fn a_restart_drops_the_page_it_interrupted() {
        let p = UsbPrinter::scanner(identity());
        configure(&p);
        let settings = "<scan:ScanSettings><scan:XResolution>600</scan:XResolution><scan:YResolution>600</scan:YResolution></scan:ScanSettings>";
        let post = format!(
            "POST /eSCL/ScanJobs HTTP/1.1\r\nContent-Length: {}\r\n\r\n{settings}",
            settings.len()
        );
        assert!(p.bulk_out(2, post.as_bytes()));
        let created = read_responses(&p, 2, 1);
        let location = created
            .lines()
            .find_map(|l| l.strip_prefix("Location: http://localhost"))
            .expect("a Location")
            .to_string();
        assert!(p.bulk_out(
            2,
            format!("GET {location}/NextDocument HTTP/1.1\r\n\r\n").as_bytes()
        ));
        // ipp-usb restarts while the page renders: the new client's answers come alone.
        configure(&p);
        assert!(p.bulk_out(2, b"GET /eSCL/ScannerStatus HTTP/1.1\r\n\r\n"));
        std::thread::sleep(std::time::Duration::from_secs(3));
        let answers = read_responses(&p, 2, 1);
        assert!(
            answers.starts_with("HTTP/1.1 200 OK") && answers.contains("<scan:ScannerStatus"),
            "{}",
            &answers[..answers.len().min(200)]
        );
        assert!(!answers.contains("image/jpeg"), "the old page is not sent");
    }
}
