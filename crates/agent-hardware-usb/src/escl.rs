//! A scanner's eSCL service (Mopria eSCL Technical Specification 2.x, the protocol Apple calls
//! AirScan), as an IPP over USB device carries it: HTTP requests under `/eSCL/`.
//!
//! - `GET /eSCL/ScannerCapabilities`: the glass and the feeder, each with its sizes, colour
//!   modes, formats and resolutions.
//! - `GET /eSCL/ScannerStatus`: idle, processing or stopped, the feeder's state, and the jobs.
//! - `POST /eSCL/ScanJobs` with a `ScanSettings` document: `201 Created` and the job's URL in
//!   `Location`, or a refusal (`409 Conflict` for settings it cannot meet or a feeder that
//!   is empty, jammed or open; `503` while offline or busy).
//! - `GET <job>/NextDocument`: the next page, rendered when asked. The glass gives one page;
//!   the feeder one a request until it is empty, then `404`, as sane-airscan expects.
//! - `DELETE <job>`: cancel it, or forget it once done.
//!
//! A page is sampled from the agent's [`ScanPage`] over the region asked for, at the
//! resolution asked for, then converted to the colour mode and encoded: JPEG
//! (`jpeg-encoder`), PNG (`png`), or PDF (a JPEG in a one-page PDF written here). All are pure
//! Rust, so the service builds for wasm32 as the rest of this crate does.

use agent_hardware_core::http::{self, HttpRequest};
use agent_hardware_core::{
    ColorMode, ScanJob, ScanPage, ScanState, ScannedPage, Scanner, ScannerState, Tray,
    FEEDER_CAPACITY, JPEG, PDF, PNG, SCAN_BED, SCAN_UNITS_PER_INCH,
};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use web_time::{Duration, Instant};

/// The document formats served. sane-airscan asks for JPEG or PNG; PDF is what Windows' and
/// Apple's scan apps save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Jpeg,
    Pdf,
    Png,
}

impl Format {
    /// In the order offered.
    pub const ALL: [Format; 3] = [Format::Jpeg, Format::Pdf, Format::Png];

    /// Its MIME type, as eSCL names it and HTTP's Content-Type carries it.
    pub fn mime(self) -> &'static str {
        match self {
            Format::Jpeg => JPEG,
            Format::Pdf => PDF,
            Format::Png => PNG,
        }
    }

    pub fn parse(mime: &str) -> Option<Format> {
        Format::ALL.into_iter().find(|f| f.mime() == mime)
    }
}

/// Resolutions offered, dots per inch, the same across and down.
pub const RESOLUTIONS: &[u32] = &[75, 100, 150, 200, 300, 600];
/// The smallest region, three-hundredths of an inch (a sixth of an inch).
const MIN_SIZE: u32 = 50;
/// Scanned pages kept in all, to be saved; the oldest are dropped first.
const MAX_KEPT: usize = 256 * 1024 * 1024;
/// A job left processing this long without a request (a client that went away) no longer
/// keeps the scanner busy.
const STALE: Duration = Duration::from_secs(30);
/// JPEG quality: a document scanner's default, sharp text without large files.
const QUALITY: u8 = 85;

/// eSCL's two namespaces.
const NS_SCAN: &str = "http://schemas.hp.com/imaging/escl/2011/05/03";
const NS_PWG: &str = "http://www.pwg.org/schemas/2010/12/sm";

/// The answer to one eSCL request.
pub enum Answer {
    /// Ready now.
    Now(Vec<u8>),
    /// A page still to render: seconds of work at 600 dpi unoptimized, a fraction of one
    /// optimized. The caller runs it off the thread that serves the USB device, where it can.
    Render(Box<dyn FnOnce() -> Vec<u8> + Send>),
}

impl Answer {
    /// The answer, rendering it here if need be.
    pub fn now(self) -> Vec<u8> {
        match self {
            Answer::Now(bytes) => bytes,
            Answer::Render(render) => render(),
        }
    }
}

/// The document feeder's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdfState {
    Loaded,
    Empty,
    Jam,
    HatchOpen,
}

impl AdfState {
    /// Its `scan:AdfState`. `ScannerAdfHatchOpen` is the specification's name for an open
    /// cover (eSCL 2.x, AdfState).
    fn escl(self) -> &'static str {
        match self {
            AdfState::Loaded => "ScannerAdfLoaded",
            AdfState::Empty => "ScannerAdfEmpty",
            AdfState::Jam => "ScannerAdfJam",
            AdfState::HatchOpen => "ScannerAdfHatchOpen",
        }
    }

    /// Its name in `get`.
    fn name(self) -> &'static str {
        match self {
            AdfState::Loaded => "loaded",
            AdfState::Empty => "empty",
            AdfState::Jam => "jammed",
            AdfState::HatchOpen => "cover-open",
        }
    }
}

/// What a `ScanSettings` asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub source: Tray,
    pub color: ColorMode,
    pub format: Format,
    pub resolution: [u32; 2],
    pub region: [u32; 4],
    pub intent: Option<String>,
}

impl Settings {
    /// Read a `scan:ScanSettings` document. What it leaves out takes the scanner's default:
    /// the glass, colour, JPEG, 300 dpi, the whole glass.
    pub fn parse(xml: &str) -> Result<Settings, String> {
        let text = |name: &str| element(xml, name).filter(|v| !v.is_empty());
        let number = |name: &str| {
            text(name)
                .map(|v| {
                    v.parse::<u32>()
                        .map_err(|_| format!("{name} '{v}' is not a number"))
                })
                .transpose()
        };
        let source = match text("InputSource") {
            None | Some("Platen") => Tray::Platen,
            Some("Feeder") => Tray::Feeder,
            Some(other) => return Err(format!("no input source '{other}'")),
        };
        if text("Duplex").is_some_and(|d| d == "true" || d == "1") {
            return Err("the feeder scans one side only".into());
        }
        let color = match text("ColorMode") {
            None => ColorMode::Rgb24,
            Some(c) => ColorMode::parse(c).ok_or_else(|| format!("no colour mode '{c}'"))?,
        };
        // DocumentFormatExt is the format itself; DocumentFormat may name a container (eSCL
        // 2.x §8.1.3).
        let mime = text("DocumentFormatExt")
            .or_else(|| text("DocumentFormat"))
            .unwrap_or(JPEG);
        let format = Format::parse(mime).ok_or_else(|| format!("no document format '{mime}'"))?;
        let x = number("XResolution")?.unwrap_or(300);
        let y = number("YResolution")?.unwrap_or(x);
        for r in [x, y] {
            if !(RESOLUTIONS[0]..=RESOLUTIONS[RESOLUTIONS.len() - 1]).contains(&r) {
                return Err(format!("no resolution {r} dpi"));
            }
        }
        if let Some(units) =
            text("ContentRegionUnits").filter(|u| *u != "escl:ThreeHundredthsOfInches")
        {
            return Err(format!("no region units '{units}'"));
        }
        let [bw, bh] = SCAN_BED;
        let rx = number("XOffset")?.unwrap_or(0).min(bw - MIN_SIZE);
        let ry = number("YOffset")?.unwrap_or(0).min(bh - MIN_SIZE);
        // A region past the glass is cut to it, as a scanner can only see its glass.
        let rw = number("Width")?.unwrap_or(bw).clamp(MIN_SIZE, bw - rx);
        let rh = number("Height")?.unwrap_or(bh).clamp(MIN_SIZE, bh - ry);
        Ok(Settings {
            source,
            color,
            format,
            resolution: [x, y],
            region: [rx, ry, rw, rh],
            intent: text("Intent").map(str::to_string),
        })
    }
}

/// The text of the first element named `name` in any namespace prefix, as `ScanSettings`
/// holds each setting once. Entities are not expanded: no setting has any.
fn element<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let mut at = 0;
    while let Some(i) = xml[at..].find('<') {
        let start = at + i + 1;
        let rest = &xml[start..];
        let end = rest
            .find(|c: char| c == '>' || c == '/' || c.is_whitespace())
            .unwrap_or(rest.len());
        let tag = &rest[..end];
        if tag.rsplit(':').next() == Some(name) {
            let open = rest.find('>')?;
            if rest[..open].ends_with('/') {
                return Some("");
            }
            let body = &rest[open + 1..];
            return Some(body[..body.find('<')?].trim());
        }
        at = start;
    }
    None
}

struct Record {
    job: ScanJob,
    settings: Settings,
    created: Instant,
    /// When the host last asked anything of it.
    active: Instant,
    /// Each delivered page's bytes, while kept.
    images: Vec<Option<Arc<Vec<u8>>>>,
}

struct Inner {
    state: ScannerState,
    platen: Arc<ScanPage>,
    feeder: VecDeque<Arc<ScanPage>>,
    jobs: Vec<Record>,
    next_id: u32,
    requests: u64,
}

impl Inner {
    fn busy(&self) -> bool {
        self.jobs
            .iter()
            .any(|r| r.job.state == ScanState::Processing)
    }

    /// The feeder's state.
    fn adf_state(&self) -> AdfState {
        if self.state.jam {
            AdfState::Jam
        } else if self.state.cover_open {
            AdfState::HatchOpen
        } else if self.feeder.is_empty() {
            AdfState::Empty
        } else {
            AdfState::Loaded
        }
    }

    /// Why the feeder cannot feed, if it cannot.
    fn feeder_fault(&self) -> Option<&'static str> {
        if self.state.jam {
            Some("the document feeder jammed")
        } else if self.state.cover_open {
            Some("the document feeder's cover is open")
        } else {
            None
        }
    }

    fn end(&mut self, i: usize, state: ScanState, reason: Option<&str>) {
        let r = &mut self.jobs[i];
        r.job.state = state;
        r.job.reason = reason.map(str::to_string);
    }
}

/// An eSCL scanner: the agent's paper, its conditions, and its answers to eSCL requests.
pub struct ScanService {
    product: String,
    serial: String,
    uuid: String,
    inner: Mutex<Inner>,
}

impl ScanService {
    /// A scanner with the test page on its glass and an empty feeder. `uuid` is the
    /// device's (a multifunction printer's scanner shares its printer's).
    pub fn new(product: &str, serial: &str, uuid: &str) -> Arc<Self> {
        Arc::new(ScanService {
            product: product.into(),
            serial: serial.into(),
            uuid: uuid.into(),
            inner: Mutex::new(Inner {
                state: ScannerState::default(),
                platen: Arc::new(ScanPage::test_page()),
                feeder: VecDeque::new(),
                jobs: Vec::new(),
                next_id: 1,
                requests: 0,
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn make_and_model(&self) -> String {
        format!("agent-hardware {}", self.product)
    }

    /// Its UUID URN, which its capabilities and a Bonjour announcement give.
    pub fn uuid(&self) -> &str {
        &self.uuid
    }

    pub fn state(&self) -> ScannerState {
        self.lock().state
    }

    pub fn set_state(&self, state: ScannerState) {
        self.lock().state = state;
    }

    /// What `get` reports.
    pub fn view(&self) -> Value {
        let s = self.lock();
        json!({
            "state": if s.state.offline { "stopped" } else if s.busy() { "processing" } else { "idle" },
            "adf": s.adf_state().name(),
            "message": s.state.message(),
            "platen": s.platen.summary(),
            "feeder": { "pages": s.feeder.len(), "next": s.feeder.front().map(|p| p.summary()) },
            "scans": s.jobs.len(),
            // Enough to see a scan start and end; `scans` lists the rest.
            "last_scan": s.jobs.last().map(|r| json!({
                "id": r.job.id, "source": r.job.source, "format": r.job.format, "color_mode": r.job.color_mode,
                "resolution": r.job.resolution, "pages": r.job.pages.len(), "state": r.job.state, "reason": r.job.reason,
            })),
            "escl": { "requests": s.requests },
        })
    }

    /// Answer one HTTP request under `/eSCL/`.
    pub fn http(self: &Arc<Self>, req: &HttpRequest) -> Vec<u8> {
        self.answer(req).now()
    }

    /// Answer one request: at once, or, for a page, with the work that renders it, so the
    /// caller can run it where it holds nothing else up.
    pub fn answer(self: &Arc<Self>, req: &HttpRequest) -> Answer {
        self.lock().requests += 1;
        let host = req
            .header("host")
            .filter(|h| !h.is_empty())
            .unwrap_or("localhost");
        let path = req.path.split('?').next().unwrap_or("");
        let job = path
            .strip_prefix("/eSCL/ScanJobs/")
            .map(|rest| rest.trim_end_matches('/'));
        match (req.method.as_str(), path, job) {
            ("GET", "/eSCL/ScannerCapabilities", _) => {
                Answer::Now(xml_response(&self.capabilities(host)))
            }
            ("GET", "/eSCL/ScannerStatus", _) => Answer::Now(xml_response(&self.status())),
            ("POST", "/eSCL/ScanJobs", _) => {
                Answer::Now(self.create(&String::from_utf8_lossy(&req.body), host))
            }
            ("GET", _, Some(job)) if job.ends_with("/NextDocument") => {
                self.next_document(job.trim_end_matches("/NextDocument"))
            }
            ("DELETE", _, Some(job)) => Answer::Now(self.delete(job)),
            _ => Answer::Now(http::response(
                404,
                "Not Found",
                "text/plain",
                b"not found\n",
            )),
        }
    }

    /// `scan:ScannerCapabilities` (eSCL 2.x §8.1.1).
    fn capabilities(&self, host: &str) -> String {
        let mut x = String::with_capacity(4096);
        let _ = write!(
            x,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<scan:ScannerCapabilities xmlns:scan=\"{NS_SCAN}\" xmlns:pwg=\"{NS_PWG}\">\
             <pwg:Version>2.63</pwg:Version><pwg:MakeAndModel>{}</pwg:MakeAndModel><pwg:SerialNumber>{}</pwg:SerialNumber>\
             <scan:Manufacturer>agent-hardware</scan:Manufacturer><scan:UUID>{}</scan:UUID><scan:AdminURI>http://{}/</scan:AdminURI>",
            escape(&self.make_and_model()),
            escape(&self.serial),
            self.uuid.trim_start_matches("urn:uuid:"),
            escape(host),
        );
        let _ = write!(
            x,
            "<scan:Platen><scan:PlatenInputCaps>{}</scan:PlatenInputCaps></scan:Platen>",
            input_caps()
        );
        let _ = write!(
            x,
            "<scan:Adf><scan:AdfSimplexInputCaps>{}</scan:AdfSimplexInputCaps><scan:FeederCapacity>{FEEDER_CAPACITY}</scan:FeederCapacity>\
             <scan:AdfOptions><scan:AdfOption>DetectPaperLoaded</scan:AdfOption></scan:AdfOptions></scan:Adf>",
            input_caps()
        );
        x.push_str("</scan:ScannerCapabilities>\n");
        x
    }

    /// `scan:ScannerStatus` (eSCL 2.x §8.2): the scanner's state, the feeder's, and the jobs,
    /// newest first.
    fn status(&self) -> String {
        let s = self.lock();
        let state = if s.state.offline {
            "Stopped"
        } else if s.busy() {
            "Processing"
        } else {
            "Idle"
        };
        let mut x = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<scan:ScannerStatus xmlns:scan=\"{NS_SCAN}\" xmlns:pwg=\"{NS_PWG}\">\
             <pwg:Version>2.63</pwg:Version><pwg:State>{state}</pwg:State><scan:AdfState>{}</scan:AdfState><scan:Jobs>",
            s.adf_state().escl()
        );
        for r in s.jobs.iter().rev().take(16) {
            let left = match r.job.state {
                ScanState::Processing => match r.settings.source {
                    Tray::Platen => 1,
                    Tray::Feeder => s.feeder.len(),
                },
                ScanState::Completed | ScanState::Canceled | ScanState::Aborted => 0,
            };
            let reason = match r.job.state {
                ScanState::Processing => "JobScanning",
                ScanState::Completed => "JobCompletedSuccessfully",
                ScanState::Canceled => "JobCanceledByUser",
                ScanState::Aborted => "AbortedBySystem",
            };
            let _ = write!(
                x,
                "<scan:JobInfo><pwg:JobUri>/eSCL/ScanJobs/{0}</pwg:JobUri><pwg:JobUuid>{0}</pwg:JobUuid><scan:Age>{1}</scan:Age>\
                 <pwg:ImagesCompleted>{2}</pwg:ImagesCompleted><pwg:ImagesToTransfer>{3}</pwg:ImagesToTransfer>\
                 <pwg:JobState>{4}</pwg:JobState><pwg:JobStateReasons><pwg:JobStateReason>{5}</pwg:JobStateReason></pwg:JobStateReasons></scan:JobInfo>",
                r.job.uuid,
                r.created.elapsed().as_secs(),
                r.job.pages.len(),
                left,
                r.job.state.escl(),
                reason
            );
        }
        x.push_str("</scan:Jobs></scan:ScannerStatus>\n");
        x
    }

    /// `POST /eSCL/ScanJobs`.
    fn create(&self, body: &str, host: &str) -> Vec<u8> {
        let settings = match Settings::parse(body) {
            Ok(s) => s,
            Err(e) => {
                return http::response(409, "Conflict", "text/plain", format!("{e}\n").as_bytes())
            }
        };
        let mut s = self.lock();
        if s.state.offline {
            return http::response(
                503,
                "Service Unavailable",
                "text/plain",
                b"the scanner is offline\n",
            );
        }
        // A job whose client went away stops holding the scanner.
        for i in 0..s.jobs.len() {
            if s.jobs[i].job.state == ScanState::Processing && s.jobs[i].active.elapsed() >= STALE {
                s.end(
                    i,
                    ScanState::Aborted,
                    Some("the host stopped fetching its pages"),
                );
            }
        }
        if s.busy() {
            return http::response(
                503,
                "Service Unavailable",
                "text/plain",
                b"a scan is in progress\n",
            );
        }
        if settings.source == Tray::Feeder {
            // ScannerStatus says which: sane-airscan reads it after a refusal.
            if let Some(fault) = s.feeder_fault() {
                return http::response(
                    409,
                    "Conflict",
                    "text/plain",
                    format!("{fault}\n").as_bytes(),
                );
            }
            if s.feeder.is_empty() {
                return http::response(
                    409,
                    "Conflict",
                    "text/plain",
                    b"the document feeder is empty\n",
                );
            }
        }
        let id = s.next_id;
        s.next_id += 1;
        let uuid = name_uuid(&format!("agent-hardware scan {} {id}", self.serial));
        let now = Instant::now();
        s.jobs.push(Record {
            job: ScanJob {
                id,
                uuid: uuid.clone(),
                source: settings.source,
                format: settings.format.mime().into(),
                color_mode: settings.color,
                resolution: settings.resolution,
                region: settings.region,
                intent: settings.intent.clone(),
                state: ScanState::Processing,
                reason: None,
                pages: Vec::new(),
            },
            settings,
            created: now,
            active: now,
            images: Vec::new(),
        });
        let location = format!("http://{host}/eSCL/ScanJobs/{uuid}");
        http::response_with(201, "Created", &[("Location", &location)], None)
    }

    /// `GET <job>/NextDocument`: the job's next page, taken off the glass or the feeder now,
    /// and rendered by the [`Answer::Render`] this returns.
    fn next_document(self: &Arc<Self>, uuid: &str) -> Answer {
        let not_found = || {
            Answer::Now(http::response(
                404,
                "Not Found",
                "text/plain",
                b"no more pages\n",
            ))
        };
        let mut s = self.lock();
        let Some(i) = s.jobs.iter().position(|r| r.job.uuid == uuid) else {
            return not_found();
        };
        s.jobs[i].active = Instant::now();
        if s.jobs[i].job.state.done() {
            return not_found();
        }
        if s.state.offline {
            s.end(i, ScanState::Aborted, Some("the scanner went offline"));
            return Answer::Now(http::response(
                503,
                "Service Unavailable",
                "text/plain",
                b"the scanner is offline\n",
            ));
        }
        let page = match s.jobs[i].settings.source {
            Tray::Platen => s.platen.clone(),
            Tray::Feeder => {
                if let Some(fault) = s.feeder_fault() {
                    // The sheet stays in the feeder, as a jammed one does until cleared.
                    s.end(i, ScanState::Aborted, Some(fault));
                    return Answer::Now(http::response(
                        409,
                        "Conflict",
                        "text/plain",
                        format!("{fault}\n").as_bytes(),
                    ));
                }
                let Some(page) = s.feeder.pop_front() else {
                    // The stack ran out: the job is done, and 404 says so (sane-airscan then
                    // reads ScannerAdfEmpty and ends the batch).
                    s.end(i, ScanState::Completed, None);
                    return not_found();
                };
                page
            }
        };
        let settings = s.jobs[i].settings.clone();
        let (me, uuid) = (self.clone(), uuid.to_string());
        Answer::Render(Box::new(move || me.deliver(&uuid, &page, &settings)))
    }

    /// Render `page` as `settings` ask, record it in its job and answer with it. Runs
    /// without the lock: requests from the host's other connection go on meanwhile.
    fn deliver(&self, uuid: &str, page: &ScanPage, settings: &Settings) -> Vec<u8> {
        let (width, height, samples) = render(page, settings);
        let document = Arc::new(encode(settings, width, height, &samples));
        let mut s = self.lock();
        // A job canceled while its page rendered still gets the page it asked for, as a
        // scanner finishes the sheet under its lamp.
        if let Some(i) = s.jobs.iter().position(|r| r.job.uuid == uuid) {
            let r = &mut s.jobs[i];
            r.job.pages.push(ScannedPage {
                pixels: [width, height],
                bytes: document.len() as u64,
                of: page.source.clone(),
                kept: true,
            });
            r.images.push(Some(document.clone()));
            if r.settings.source == Tray::Platen && r.job.state == ScanState::Processing {
                // The glass holds one page: the job is done once it is delivered.
                s.end(i, ScanState::Completed, None);
            }
            Self::drop_oldest(&mut s);
        }
        http::response(200, "OK", settings.format.mime(), &document)
    }

    /// `DELETE <job>`: a job still processing is canceled; a finished one stays listed.
    fn delete(&self, uuid: &str) -> Vec<u8> {
        let mut s = self.lock();
        let Some(i) = s.jobs.iter().position(|r| r.job.uuid == uuid) else {
            return http::response(404, "Not Found", "text/plain", b"no such job\n");
        };
        if s.jobs[i].job.state == ScanState::Processing {
            // A feeder job whose pages were all fetched ended as the host meant it to.
            let state = if s.jobs[i].settings.source == Tray::Feeder
                && !s.jobs[i].job.pages.is_empty()
                && s.feeder.is_empty()
            {
                ScanState::Completed
            } else {
                ScanState::Canceled
            };
            s.end(i, state, None);
        }
        http::response_with(200, "OK", &[], None)
    }

    /// Forget the oldest pages' bytes past [`MAX_KEPT`]; the newest is always kept.
    fn drop_oldest(s: &mut Inner) {
        let mut kept: usize = s
            .jobs
            .iter()
            .flat_map(|r| r.images.iter().flatten())
            .map(|d| d.len())
            .sum();
        let last = s.jobs.len().saturating_sub(1);
        for (j, r) in s.jobs.iter_mut().enumerate() {
            for (n, image) in r.images.iter_mut().enumerate() {
                if kept <= MAX_KEPT {
                    return;
                }
                if j == last && n + 1 == r.job.pages.len() {
                    continue;
                }
                if let Some(d) = image.take() {
                    kept -= d.len();
                    r.job.pages[n].kept = false;
                }
            }
        }
    }

    /// The scanner's rows in the status page the printer's web server shows.
    pub fn status_line(&self) -> String {
        let s = self.lock();
        format!(
            "Scanner: {}; {} page(s) in the feeder; {} scan(s)",
            s.state.message(),
            s.feeder.len(),
            s.jobs.len()
        )
    }
}

impl Scanner for ScanService {
    fn load(&self, tray: Tray, pages: Vec<ScanPage>) -> agent_hardware_core::Result<()> {
        let mut s = self.lock();
        match tray {
            Tray::Platen => {
                let mut pages = pages.into_iter();
                let page = pages.next().unwrap_or_else(ScanPage::test_page);
                if pages.next().is_some() {
                    return Err(agent_hardware_core::Error::invalid(
                        "the glass holds one page: load --adf stacks several in the feeder",
                    ));
                }
                s.platen = Arc::new(page);
            }
            Tray::Feeder => {
                if pages.len() > FEEDER_CAPACITY {
                    return Err(agent_hardware_core::Error::invalid(format!(
                        "the feeder holds {FEEDER_CAPACITY} sheets; {} given",
                        pages.len()
                    )));
                }
                s.feeder = pages.into_iter().map(Arc::new).collect();
            }
        }
        Ok(())
    }

    fn scans(&self) -> Vec<ScanJob> {
        self.lock().jobs.iter().map(|r| r.job.clone()).collect()
    }

    fn scanned(&self, job: u32, page: usize) -> Option<Arc<Vec<u8>>> {
        let s = self.lock();
        s.jobs
            .iter()
            .find(|r| r.job.id == job)?
            .images
            .get(page)?
            .clone()
    }
}

/// One source's `scan:...InputCaps`: sizes, one setting profile, intents and resolutions.
fn input_caps() -> String {
    let [bw, bh] = SCAN_BED;
    let mut x = format!(
        "<scan:MinWidth>{MIN_SIZE}</scan:MinWidth><scan:MaxWidth>{bw}</scan:MaxWidth><scan:MinHeight>{MIN_SIZE}</scan:MinHeight>\
         <scan:MaxHeight>{bh}</scan:MaxHeight><scan:MaxScanRegions>1</scan:MaxScanRegions><scan:SettingProfiles><scan:SettingProfile><scan:ColorModes>"
    );
    for c in ["BlackAndWhite1", "Grayscale8", "RGB24"] {
        let _ = write!(x, "<scan:ColorMode>{c}</scan:ColorMode>");
    }
    x.push_str("</scan:ColorModes><scan:DocumentFormats>");
    for f in Format::ALL.map(Format::mime) {
        let _ = write!(x, "<pwg:DocumentFormat>{f}</pwg:DocumentFormat><scan:DocumentFormatExt>{f}</scan:DocumentFormatExt>");
    }
    x.push_str("</scan:DocumentFormats><scan:SupportedResolutions><scan:DiscreteResolutions>");
    for r in RESOLUTIONS {
        let _ = write!(x, "<scan:DiscreteResolution><scan:XResolution>{r}</scan:XResolution><scan:YResolution>{r}</scan:YResolution></scan:DiscreteResolution>");
    }
    x.push_str("</scan:DiscreteResolutions></scan:SupportedResolutions><scan:ColorSpaces><scan:ColorSpace>sRGB</scan:ColorSpace></scan:ColorSpaces>");
    x.push_str("</scan:SettingProfile></scan:SettingProfiles><scan:SupportedIntents>");
    for i in ["Document", "TextAndGraphic", "Photo", "Preview"] {
        let _ = write!(x, "<scan:Intent>{i}</scan:Intent>");
    }
    let max = RESOLUTIONS[RESOLUTIONS.len() - 1];
    let _ = write!(x, "</scan:SupportedIntents><scan:MaxOpticalXResolution>{max}</scan:MaxOpticalXResolution><scan:MaxOpticalYResolution>{max}</scan:MaxOpticalYResolution>");
    x.push_str("<scan:RiskyLeftMargin>0</scan:RiskyLeftMargin><scan:RiskyRightMargin>0</scan:RiskyRightMargin><scan:RiskyTopMargin>0</scan:RiskyTopMargin><scan:RiskyBottomMargin>0</scan:RiskyBottomMargin>");
    x
}

fn xml_response(xml: &str) -> Vec<u8> {
    http::response(200, "OK", "text/xml", xml.as_bytes())
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// A name-based UUID (RFC 9562 §5.5's layout over SHA-256), plain.
fn name_uuid(name: &str) -> String {
    crate::printer::name_uuid(name)
        .trim_start_matches("urn:uuid:")
        .to_string()
}

/// Sample `page` over the region asked for at the resolution asked for, in the colour mode
/// asked for: one byte a pixel for grey and black-and-white (0 or 255), three for colour.
/// Each output pixel is the average of the page's pixels under it, so shrinking a page keeps
/// its fine detail as grey, as a scanner's optics do; where the region runs past the paper,
/// the scan is white, as the lid is.
pub fn render(page: &ScanPage, s: &Settings) -> (u32, u32, Vec<u8>) {
    let [rx, ry, rw, rh] = s.region;
    let [xres, yres] = s.resolution;
    let out_w =
        ((u64::from(rw) * u64::from(xres) + 150) / u64::from(SCAN_UNITS_PER_INCH)).max(1) as u32;
    let out_h =
        ((u64::from(rh) * u64::from(yres) + 150) / u64::from(SCAN_UNITS_PER_INCH)).max(1) as u32;
    // Each output column's (or row's) span of page pixels, or None where it is past the
    // paper's edge.
    let spans =
        |out: u32, origin: u32, span: u32, paper: u32, pixels: u32| -> Vec<Option<(u32, u32)>> {
            // Paper to pixels as a multiply then a divide, so an edge that falls on a pixel's
            // edge lands there exactly.
            let to_pixels = |v: f64| v * f64::from(pixels) / f64::from(paper);
            (0..out)
                .map(|o| {
                    let a = f64::from(origin) + f64::from(o) * f64::from(span) / f64::from(out);
                    let b = f64::from(origin) + f64::from(o + 1) * f64::from(span) / f64::from(out);
                    if a >= f64::from(paper) {
                        return None;
                    }
                    let lo = (to_pixels(a) as u32).min(pixels - 1);
                    let hi =
                        (to_pixels(b.min(f64::from(paper))).ceil() as u32).clamp(lo + 1, pixels);
                    Some((lo, hi))
                })
                .collect()
        };
    let cols = spans(out_w, rx, rw, page.size[0], page.width);
    let rows = spans(out_h, ry, rh, page.size[1], page.height);
    let channels = if s.color == ColorMode::Rgb24 { 3 } else { 1 };
    let mut out = Vec::with_capacity((out_w * out_h) as usize * channels);
    let stride = page.width as usize * 3;
    for row in &rows {
        for col in &cols {
            let rgb = match (row, col) {
                (Some((y0, y1)), Some((x0, x1))) => {
                    let mut sum = [0u64; 3];
                    for y in *y0..*y1 {
                        let line = &page.rgb[y as usize * stride..][..stride];
                        for px in line[*x0 as usize * 3..*x1 as usize * 3].chunks_exact(3) {
                            sum[0] += u64::from(px[0]);
                            sum[1] += u64::from(px[1]);
                            sum[2] += u64::from(px[2]);
                        }
                    }
                    let n = u64::from((y1 - y0) * (x1 - x0));
                    [(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8]
                }
                // Past the paper's edge: the white of the lid.
                (None, _) | (_, None) => [0xFF; 3],
            };
            match s.color {
                ColorMode::Rgb24 => out.extend_from_slice(&rgb),
                ColorMode::Grayscale8 => out.push(luma(rgb)),
                ColorMode::BlackAndWhite1 => out.push(if luma(rgb) >= 128 { 0xFF } else { 0 }),
            }
        }
    }
    (out_w, out_h, out)
}

/// ITU-R BT.601 luma, as JFIF converts colour to grey.
fn luma([r, g, b]: [u8; 3]) -> u8 {
    ((299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b) + 500) / 1000) as u8
}

/// Encode rendered samples in the format asked for, carrying the resolution.
pub fn encode(s: &Settings, width: u32, height: u32, samples: &[u8]) -> Vec<u8> {
    match s.format {
        Format::Png => png(s, width, height, samples),
        Format::Pdf => pdf(s, width, height, &jpeg(s, width, height, samples)),
        Format::Jpeg => jpeg(s, width, height, samples),
    }
}

fn jpeg(s: &Settings, width: u32, height: u32, samples: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut e = jpeg_encoder::Encoder::new(&mut out, QUALITY);
    e.set_density(jpeg_encoder::Density::Inch {
        x: s.resolution[0] as u16,
        y: s.resolution[1] as u16,
    });
    let color = if s.color == ColorMode::Rgb24 {
        jpeg_encoder::ColorType::Rgb
    } else {
        jpeg_encoder::ColorType::Luma
    };
    // Sizes are at most 5100x7016 (600 dpi over the glass), inside JPEG's 65535.
    e.encode(samples, width as u16, height as u16, color)
        .expect("a JPEG of a valid size encodes");
    out
}

fn png(s: &Settings, width: u32, height: u32, samples: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, width, height);
    let packed;
    let data = match s.color {
        ColorMode::Rgb24 => {
            e.set_color(png::ColorType::Rgb);
            samples
        }
        ColorMode::Grayscale8 => {
            e.set_color(png::ColorType::Grayscale);
            samples
        }
        ColorMode::BlackAndWhite1 => {
            // One bit a pixel, leftmost in the high bit, 1 white (PNG 1.2 §2.3, greyscale).
            e.set_color(png::ColorType::Grayscale);
            e.set_depth(png::BitDepth::One);
            let row = width.div_ceil(8) as usize;
            let mut bits = vec![0u8; row * height as usize];
            for (y, line) in samples.chunks_exact(width as usize).enumerate() {
                for (x, v) in line.iter().enumerate() {
                    if *v != 0 {
                        bits[y * row + x / 8] |= 0x80 >> (x % 8);
                    }
                }
            }
            packed = bits;
            &packed
        }
    };
    // pHYs in pixels a metre: 39.3701 inches.
    let ppm = |dpi: u32| (f64::from(dpi) * 39.3701).round() as u32;
    e.set_pixel_dims(Some(png::PixelDimensions {
        xppu: ppm(s.resolution[0]),
        yppu: ppm(s.resolution[1]),
        unit: png::Unit::Meter,
    }));
    e.set_compression(png::Compression::Fast);
    let mut w = e.write_header().expect("a PNG header writes to memory");
    w.write_image_data(data)
        .expect("rows of the stated size write to memory");
    w.finish().expect("a PNG finishes in memory");
    out
}

/// A one-page PDF (ISO 32000-1 §7.5) showing `jpeg` at its size on paper: the page is the
/// region scanned, the picture an image XObject with the DCTDecode filter (§7.4.8).
fn pdf(s: &Settings, width: u32, height: u32, jpeg: &[u8]) -> Vec<u8> {
    let points = |px: u32, dpi: u32| f64::from(px) * 72.0 / f64::from(dpi);
    let (pw, ph) = (
        points(width, s.resolution[0]),
        points(height, s.resolution[1]),
    );
    let space = if s.color == ColorMode::Rgb24 {
        "DeviceRGB"
    } else {
        "DeviceGray"
    };
    let content = format!("q {pw:.2} 0 0 {ph:.2} 0 0 cm /Im0 Do Q\n");
    let mut out = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = Vec::new();
    let mut object = |out: &mut Vec<u8>, head: String, stream: Option<&[u8]>| {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{head}\n", offsets.len()).as_bytes());
        if let Some(data) = stream {
            out.extend_from_slice(b"stream\n");
            out.extend_from_slice(data);
            out.extend_from_slice(b"\nendstream\n");
        }
        out.extend_from_slice(b"endobj\n");
    };
    object(&mut out, "<< /Type /Catalog /Pages 2 0 R >>".into(), None);
    object(
        &mut out,
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        None,
    );
    object(&mut out, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pw:.2} {ph:.2}] /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>"), None);
    object(
        &mut out,
        format!("<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /{space} /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>", jpeg.len()),
        Some(jpeg),
    );
    object(
        &mut out,
        format!("<< /Length {} >>", content.len()),
        Some(content.as_bytes()),
    );
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
    );
    for o in &offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len() + 1
        )
        .as_bytes(),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_hardware_core::http::{HttpConnection, HttpEvent};

    const SETTINGS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<scan:ScanSettings xmlns:scan="http://schemas.hp.com/imaging/escl/2011/05/03" xmlns:pwg="http://www.pwg.org/schemas/2010/12/sm">
  <pwg:Version>2.0</pwg:Version>
  <scan:Intent>Document</scan:Intent>
  <pwg:ScanRegions><pwg:ScanRegion>
    <pwg:ContentRegionUnits>escl:ThreeHundredthsOfInches</pwg:ContentRegionUnits>
    <pwg:XOffset>0</pwg:XOffset><pwg:YOffset>0</pwg:YOffset><pwg:Width>2550</pwg:Width><pwg:Height>3300</pwg:Height>
  </pwg:ScanRegion></pwg:ScanRegions>
  <pwg:InputSource>SOURCE</pwg:InputSource>
  <scan:ColorMode>COLOR</scan:ColorMode>
  <pwg:DocumentFormat>FORMAT</pwg:DocumentFormat>
  <scan:XResolution>75</scan:XResolution><scan:YResolution>75</scan:YResolution>
</scan:ScanSettings>"#;

    fn settings(source: &str, color: &str, format: &str) -> String {
        SETTINGS
            .replace("SOURCE", source)
            .replace("COLOR", color)
            .replace("FORMAT", format)
    }

    fn request(method: &str, path: &str, body: &str) -> HttpRequest {
        let mut c = HttpConnection::new(1 << 20);
        let raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost:60000\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let ev = c.push(raw.as_bytes());
        let [HttpEvent::Request(r)] = &ev[..] else {
            panic!("{ev:?}")
        };
        r.clone()
    }

    /// The status line, a header's value, and the body.
    fn split(response: &[u8], header: &str) -> (u16, Option<String>, Vec<u8>) {
        let end = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&response[..end]);
        let status = head[9..12].parse().unwrap();
        let value = head.lines().find_map(|l| {
            l.split_once(": ")
                .filter(|(n, _)| n.eq_ignore_ascii_case(header))
                .map(|(_, v)| v.to_string())
        });
        (status, value, response[end + 4..].to_vec())
    }

    fn scanner() -> Arc<ScanService> {
        ScanService::new(
            "Scanner",
            "AH-scan1",
            "urn:uuid:00000000-0000-5000-8000-000000000000",
        )
    }

    fn start(s: &Arc<ScanService>, body: &str) -> (u16, Option<String>) {
        let (status, location, _) = split(
            &s.http(&request("POST", "/eSCL/ScanJobs", body)),
            "location",
        );
        (
            status,
            location.map(|l| l.trim_start_matches("http://localhost:60000").to_string()),
        )
    }

    #[test]
    fn parses_settings() {
        let s = Settings::parse(&settings("Feeder", "Grayscale8", "image/png")).unwrap();
        assert_eq!(
            (s.source, s.color, s.format, s.resolution, s.region),
            (
                Tray::Feeder,
                ColorMode::Grayscale8,
                Format::Png,
                [75, 75],
                [0, 0, 2550, 3300]
            )
        );
        assert_eq!(s.intent.as_deref(), Some("Document"));
        // Ext wins; defaults fill what is left out.
        let s = Settings::parse("<scan:ScanSettings><pwg:DocumentFormat>application/octet-stream</pwg:DocumentFormat><scan:DocumentFormatExt>application/pdf</scan:DocumentFormatExt></scan:ScanSettings>").unwrap();
        assert_eq!(
            (s.format, s.source, s.resolution, s.region),
            (Format::Pdf, Tray::Platen, [300, 300], [0, 0, 2550, 3508])
        );
        assert!(Settings::parse(&settings("Platen", "RGB24", "image/tiff")).is_err());
        assert!(Settings::parse(&settings("Platen", "Sepia", "image/jpeg")).is_err());
        assert!(Settings::parse("<x><scan:XResolution>1200</scan:XResolution></x>").is_err());
    }

    #[test]
    fn capabilities_and_status() {
        let s = scanner();
        let (status, _, body) = split(
            &s.http(&request("GET", "/eSCL/ScannerCapabilities", "")),
            "",
        );
        let xml = String::from_utf8(body).unwrap();
        assert_eq!(status, 200);
        for needle in [
            "<pwg:Version>2.63</pwg:Version>",
            "<scan:PlatenInputCaps>",
            "<scan:AdfSimplexInputCaps>",
            "<scan:ColorMode>RGB24</scan:ColorMode>",
            "<pwg:DocumentFormat>image/jpeg</pwg:DocumentFormat>",
            "<scan:XResolution>600</scan:XResolution>",
        ] {
            assert!(xml.contains(needle), "{needle}");
        }
        let (_, _, body) = split(&s.http(&request("GET", "/eSCL/ScannerStatus", "")), "");
        let xml = String::from_utf8(body).unwrap();
        assert!(
            xml.contains("<pwg:State>Idle</pwg:State>")
                && xml.contains("<scan:AdfState>ScannerAdfEmpty</scan:AdfState>"),
            "{xml}"
        );
    }

    #[test]
    fn scans_the_glass() {
        let s = scanner();
        let (status, job) = start(&s, &settings("Platen", "RGB24", "image/jpeg"));
        assert_eq!(status, 201);
        let job = job.unwrap();
        assert!(job.starts_with("/eSCL/ScanJobs/"));
        let status_xml = |s: &Arc<ScanService>| {
            String::from_utf8(split(&s.http(&request("GET", "/eSCL/ScannerStatus", "")), "").2)
                .unwrap()
        };
        assert!(status_xml(&s).contains("<pwg:State>Processing</pwg:State>"));
        let (status, kind, body) = split(
            &s.http(&request("GET", &format!("{job}/NextDocument"), "")),
            "content-type",
        );
        assert_eq!((status, kind.as_deref()), (200, Some("image/jpeg")));
        assert!(body.starts_with(&[0xFF, 0xD8]));
        assert!(
            status_xml(&s).contains("<pwg:State>Idle</pwg:State>"),
            "done once its page went"
        );
        // One page from the glass: then no more.
        assert_eq!(
            split(
                &s.http(&request("GET", &format!("{job}/NextDocument"), "")),
                ""
            )
            .0,
            404
        );
        assert_eq!(split(&s.http(&request("DELETE", &job, "")), "").0, 200);
        let scans = s.scans();
        assert_eq!(
            (
                scans[0].state,
                scans[0].pages.len(),
                scans[0].pages[0].pixels
            ),
            (ScanState::Completed, 1, [638, 825])
        );
        assert_eq!(s.scanned(1, 0).unwrap().as_slice(), body.as_slice());
    }

    #[test]
    fn feeds_a_stack_until_empty() {
        let s = scanner();
        assert_eq!(
            start(&s, &settings("Feeder", "RGB24", "image/jpeg")).0,
            409,
            "empty feeder"
        );
        s.load(Tray::Feeder, vec![ScanPage::blank(), ScanPage::test_page()])
            .unwrap();
        let (status, job) = start(&s, &settings("Feeder", "Grayscale8", "image/png"));
        assert_eq!(status, 201);
        let job = job.unwrap();
        assert_eq!(
            start(&s, &settings("Platen", "RGB24", "image/jpeg")).0,
            503,
            "busy"
        );
        for _ in 0..2 {
            let (status, _, body) = split(
                &s.http(&request("GET", &format!("{job}/NextDocument"), "")),
                "",
            );
            assert_eq!(status, 200);
            assert!(body.starts_with(b"\x89PNG"));
        }
        assert_eq!(
            split(
                &s.http(&request("GET", &format!("{job}/NextDocument"), "")),
                ""
            )
            .0,
            404
        );
        let scans = s.scans();
        assert_eq!(
            (scans[0].state, scans[0].pages.len()),
            (ScanState::Completed, 2)
        );
        assert_eq!(scans[0].pages[0].of, "blank");
    }

    #[test]
    fn jams_and_open_covers_stop_the_feeder() {
        let s = scanner();
        s.load(Tray::Feeder, vec![ScanPage::blank(), ScanPage::blank()])
            .unwrap();
        let (_, job) = start(&s, &settings("Feeder", "BlackAndWhite1", "application/pdf"));
        let job = job.unwrap();
        let (status, _, body) = split(
            &s.http(&request("GET", &format!("{job}/NextDocument"), "")),
            "",
        );
        assert_eq!(status, 200);
        assert!(body.starts_with(b"%PDF-1.4") && body.ends_with(b"%%EOF\n"));
        s.set_state(ScannerState {
            jam: true,
            ..Default::default()
        });
        assert_eq!(
            split(
                &s.http(&request("GET", &format!("{job}/NextDocument"), "")),
                ""
            )
            .0,
            409
        );
        let status =
            String::from_utf8(split(&s.http(&request("GET", "/eSCL/ScannerStatus", "")), "").2)
                .unwrap();
        assert!(
            status.contains("ScannerAdfJam")
                && status.contains("<pwg:JobState>Aborted</pwg:JobState>"),
            "{status}"
        );
        assert_eq!(
            s.scans()[0].reason.as_deref(),
            Some("the document feeder jammed")
        );
        // The jammed sheet is still there; the glass still scans.
        assert_eq!(start(&s, &settings("Feeder", "RGB24", "image/jpeg")).0, 409);
        assert_eq!(start(&s, &settings("Platen", "RGB24", "image/jpeg")).0, 201);
        s.set_state(ScannerState {
            offline: true,
            ..Default::default()
        });
        assert_eq!(start(&s, &settings("Platen", "RGB24", "image/jpeg")).0, 503);
    }

    #[test]
    fn renders_regions_and_modes() {
        // A page half red, half blue, 2x1 pixels, laid across the whole glass width.
        let page = ScanPage::picture(2, 1, vec![0xFF, 0, 0, 0, 0, 0xFF], "rb").unwrap();
        assert_eq!(page.size, [2550, 1275]);
        let mut s = Settings::parse("<x/>").unwrap();
        s.resolution = [100, 100];
        // The left half of the paper: red only.
        s.region = [0, 0, 1275, 1275];
        let (w, h, rgb) = render(&page, &s);
        assert_eq!((w, h), (425, 425));
        assert!(rgb.chunks_exact(3).all(|p| p == [0xFF, 0, 0]));
        // Past the paper's bottom edge: white.
        s.region = [0, 1300, 1275, 300];
        let (_, _, rgb) = render(&page, &s);
        assert!(rgb.iter().all(|v| *v == 0xFF));
        s.region = [1275, 0, 1275, 1275];
        s.color = ColorMode::Grayscale8;
        let (_, _, grey) = render(&page, &s);
        assert!(grey.iter().all(|v| *v == luma([0, 0, 0xFF])));
        s.color = ColorMode::BlackAndWhite1;
        let (_, _, bw) = render(&page, &s);
        assert!(bw.iter().all(|v| *v == 0), "blue is dark");
    }
}
