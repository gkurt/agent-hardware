//! Filament 3D printers: the conditions the agent puts one in, and the printer itself, a
//! simulated machine with Marlin's G-code and serial protocol (marlinfw.org/docs).
//!
//! [`Machine`] has no thread and no clock. Whoever holds it calls [`Machine::tick`] with the
//! time that passed, gives it the bytes the host sent, and takes the bytes it answers. So a
//! serial port, a network print server and a web page run the same printer.
//!
//! What is simulated: heaters that take time to warm and cool, moves that take their distance
//! over their feed rate, a planner that holds the host back once full, and the faults. What is
//! not: acceleration, so prints finish somewhat sooner than on a real printer, and the plastic
//! itself. A part that would warp or come loose prints fine here.

use crate::gcode::{picture, trace, Bead, Command, Picture, Tally, Toolhead};
use crate::{Error, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

/// The conditions the agent set, and how the simulation runs.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Printer3dState {
    /// The runout sensor sees no filament: a print pauses until there is some.
    pub out_of_filament: bool,
    /// The nozzle is blocked. No sensor sees it, as on most printers, so the print goes on
    /// and lays nothing.
    pub jam: bool,
    /// The heater's temperature stopped following: the firmware halts, heaters off, and
    /// answers nothing until it restarts (Marlin's THERMAL_PROTECTION).
    pub thermal_runaway: bool,
    /// The enclosure is open: a print pauses until it is closed.
    pub door_open: bool,
    /// No power: nothing answers, and a print is lost.
    pub offline: bool,
    /// Printer seconds in a second: 1 is real time.
    pub speed: f64,
    /// The build volume, mm.
    pub volume: [f64; 3],
}

impl Default for Printer3dState {
    fn default() -> Self {
        Printer3dState {
            out_of_filament: false,
            jam: false,
            thermal_runaway: false,
            door_open: false,
            offline: false,
            speed: 1.0,
            volume: [220.0, 220.0, 250.0],
        }
    }
}

/// The condition names `printer3d` takes, in the order `get` lists them.
pub const PRINTER3D_CONDITIONS: &[&str] = &[
    "out-of-filament",
    "jam",
    "thermal-runaway",
    "door-open",
    "offline",
];

/// The most printer seconds that pass in one: a ten-hour print in under four seconds.
pub const MAX_PRINT_SPEED: f64 = 10_000.0;

/// What a person does at the printer's own screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrintAction {
    Pause,
    Resume,
    Cancel,
}

impl Printer3dState {
    /// The state after `words`, and the actions among them, in order. A word is a condition
    /// (`jam`, `jam=off`), `ready` to clear them all, `speed=<n>`, `volume=<x>x<y>x<z>`,
    /// `pause`, `resume` or `cancel`.
    pub fn with(self, words: &[String]) -> Result<(Printer3dState, Vec<PrintAction>)> {
        let valid = || json!({ "valid": PRINTER3D_CONDITIONS.iter().chain(&["ready", "speed=<n>", "volume=<x>x<y>x<z>", "pause", "resume", "cancel"]).collect::<Vec<_>>() });
        if words.is_empty() {
            return Err(Error::invalid("name a condition: ready, out-of-filament, jam, thermal-runaway, door-open or offline (name=off clears one); or speed=<n>, volume=<x>x<y>x<z>, pause, resume, cancel").with_details(valid()));
        }
        let mut next = self;
        let mut actions = Vec::new();
        for word in words {
            let word = word.trim().to_ascii_lowercase();
            let (name, value) = match word.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (word.as_str(), None),
            };
            match (name, value) {
                ("ready" | "idle" | "ok", None) => {
                    next = Printer3dState {
                        speed: next.speed,
                        volume: next.volume,
                        ..Printer3dState::default()
                    };
                    continue;
                }
                ("pause", None) => {
                    actions.push(PrintAction::Pause);
                    continue;
                }
                ("resume", None) => {
                    actions.push(PrintAction::Resume);
                    continue;
                }
                ("cancel" | "stop", None) => {
                    actions.push(PrintAction::Cancel);
                    continue;
                }
                ("speed", Some(v)) => {
                    next.speed = v
                        .trim_end_matches('x')
                        .parse()
                        .ok()
                        .filter(|s| (0.1..=MAX_PRINT_SPEED).contains(s))
                        .ok_or_else(|| {
                            Error::invalid(format!(
                                "speed={v}: printer seconds in a second, 0.1 to {MAX_PRINT_SPEED}"
                            ))
                        })?;
                    continue;
                }
                ("volume", Some(v)) => {
                    next.volume = volume(v)?;
                    continue;
                }
                _ => {}
            }
            let on = match value {
                None | Some("on" | "true" | "1") => true,
                Some("off" | "false" | "0") => false,
                Some(v) => {
                    return Err(Error::invalid(format!("'{word}': {v} is not on or off"))
                        .with_details(valid()))
                }
            };
            let slot = match name {
                "out-of-filament" | "no-filament" | "filament-runout" | "runout" => {
                    &mut next.out_of_filament
                }
                "jam" | "clog" | "nozzle-jam" => &mut next.jam,
                "thermal-runaway" | "runaway" => &mut next.thermal_runaway,
                "door-open" | "door" => &mut next.door_open,
                "offline" => &mut next.offline,
                _ => {
                    return Err(
                        Error::invalid(format!("unknown 3D printer condition '{name}'"))
                            .with_details(valid()),
                    )
                }
            };
            *slot = on;
        }
        Ok((next, actions))
    }

    /// Why a print is held until the agent puts it right, in the words of the action that
    /// tells the host.
    fn hold(&self) -> Option<&'static str> {
        if self.out_of_filament {
            Some("filament_runout")
        } else if self.door_open {
            Some("door_open")
        } else {
            None
        }
    }
}

/// `220x220x250`, mm.
fn volume(text: &str) -> Result<[f64; 3]> {
    let sides: Vec<f64> = text.split('x').filter_map(|s| s.parse().ok()).collect();
    match <[f64; 3]>::try_from(sides) {
        Ok(v) if v.iter().all(|s| (10.0..=2000.0).contains(s)) => Ok(v),
        _ => Err(Error::invalid(format!(
            "volume={text}: width, depth and height in mm, each 10 to 2000 (volume=220x220x250)"
        ))),
    }
}

/// Where a print is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PrintState {
    Printing,
    Paused,
    Completed,
    Canceled,
    /// Lost to a halt or a power cut.
    Failed,
}

impl PrintState {
    fn over(self) -> bool {
        match self {
            PrintState::Printing | PrintState::Paused => false,
            PrintState::Completed | PrintState::Canceled | PrintState::Failed => true,
        }
    }
}

/// Where a print's G-code came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PrintSource {
    /// Sent line by line over the serial port while it printed.
    Host,
    /// A file the printer has: uploaded over the network, or written to its SD card.
    File,
}

/// One print, as `jobs` lists it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Print3d {
    pub id: u32,
    pub name: String,
    pub source: PrintSource,
    pub state: PrintState,
    /// How much of a file is done, 0 to 1. A host does not say how much is to come, except by
    /// M73.
    pub progress: Option<f64>,
    /// Lines of G-code run.
    pub lines: u32,
    /// The G-code so far, bytes.
    pub bytes: u64,
    pub layers: u32,
    /// Width, depth and height of what was laid, mm, to the middle of the outer lines.
    pub size_mm: Option<[f64; 3]>,
    /// What `size_mm` measures: `model` where the slicer's comments tell the model from its
    /// skirt and supports, `everything` otherwise.
    pub size_of: &'static str,
    pub filament_mm: f64,
    /// Printer seconds it moved and heated for: pauses, and waiting for the host, left out.
    pub seconds: f64,
    /// The hottest targets it set, °C.
    pub hotend_c: f64,
    pub bed_c: f64,
    /// Filament the G-code asked for that never came out, mm, and why.
    #[serde(skip_serializing_if = "Unfed::none")]
    pub not_laid: Unfed,
    /// Moves cut short at the edge of the volume.
    pub clipped_moves: u32,
    /// Whether its G-code is still held, to be saved.
    pub kept: bool,
}

/// Filament asked for and not laid, mm.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Unfed {
    /// The hotend was too cold to push (Marlin's PREVENT_COLD_EXTRUSION).
    pub cold_mm: f64,
    /// The nozzle was jammed.
    pub jammed_mm: f64,
}

impl Unfed {
    fn none(&self) -> bool {
        *self == Unfed::default()
    }
}

/// A 3D printer: what the host printed on it.
pub trait Printer3d: Send + Sync {
    /// Every print since the printer was plugged, oldest first.
    fn prints(&self) -> Vec<Print3d>;
    /// A print's G-code as the printer ran it, if it still holds it.
    fn gcode(&self, id: u32) -> Option<Arc<Vec<u8>>>;
    /// What a print laid on the bed.
    fn laid(&self, id: u32) -> Option<Laid>;
    /// Press a button on the printer.
    fn act(&self, action: PrintAction) -> Result<()>;
}

/// What a print laid, to be drawn: tracing a long print takes a moment, so it is done with
/// the printer let go.
pub struct Laid {
    gcode: Arc<Vec<u8>>,
    from: Toolhead,
    lines: u32,
    missed: Vec<[u32; 2]>,
}

impl Laid {
    pub fn beads(&self) -> Vec<Bead> {
        trace(&self.gcode, self.from.clone(), self.lines, &self.missed)
    }

    /// A picture of it: from the front and above, and straight down on the bed.
    pub fn picture(&self) -> Option<Picture> {
        picture(&self.beads(), self.from.volume)
    }
}

/// Room temperature, °C.
const AMBIENT: f64 = 22.0;
/// How far a temperature may be from its target and still count as there, °C.
const THERE: f64 = 0.5;
/// The hottest targets taken, °C (Marlin's HEATER_0_MAXTEMP and BED_MAXTEMP, less their
/// margins).
const MAX_HOTEND: f64 = 300.0;
const MAX_BED: f64 = 120.0;
/// Below this nothing is extruded, °C (Marlin's EXTRUDE_MINTEMP).
const MIN_EXTRUDE: f64 = 170.0;
/// The progress (M73) from which a streamed print whose heaters go off is done rather than
/// canceled: slicers say 100% only after their end G-code.
const NEARLY_DONE: f64 = 0.9;
/// The most filament one move may push, mm (Marlin's EXTRUDE_MAXLENGTH).
const MAX_EXTRUDE: f64 = 200.0;
/// Moves the planner holds before the next waits for room (Marlin's BLOCK_BUFFER_SIZE).
const PLANNER: usize = 16;
/// The longest line taken: past it a host is not sending G-code (Marlin's MAX_CMD_SIZE is 96,
/// and slicers' comments are longer).
const MAX_LINE: usize = 1024;
/// Commands run in one tick at most, so a fast simulation lets others at the printer.
const MAX_STEPS: usize = 50_000;
/// Answers kept for a host that does not read them.
const MAX_OUT: usize = 1 << 20;
/// Commands kept for a printer that is busy.
const MAX_QUEUE: usize = 100_000;
/// One file, and all files and prints' G-code together, bytes.
pub const MAX_GCODE: usize = 256 << 20;
const MAX_KEPT: usize = 1 << 30;
/// G-code kept from before a streamed print starts: its homing and heating, lines.
const MAX_PREAMBLE: usize = 4096;
/// How often a busy printer says so, seconds (Marlin's DEFAULT_KEEPALIVE_INTERVAL).
const KEEPALIVE: f64 = 2.0;

/// A heater, warming and cooling at a constant rate.
#[derive(Debug, Clone, Copy)]
struct Heater {
    now: f64,
    target: f64,
    /// °C a second.
    warms: f64,
    cools: f64,
}

impl Heater {
    fn pass(&mut self, seconds: f64) {
        let goal = self.target.max(AMBIENT);
        self.now = if self.now < goal {
            (self.now + self.warms * seconds).min(goal)
        } else {
            (self.now - self.cools * seconds).max(goal)
        };
    }

    /// Seconds until it is at its target, waiting for it to cool only if `cool`.
    fn eta(&self, cool: bool) -> f64 {
        let away = self.target - self.now;
        if self.target == 0.0 || away.abs() <= THERE {
            0.0
        } else if away > 0.0 {
            (away - THERE) / self.warms
        } else if cool {
            (-away - THERE) / self.cools
        } else {
            0.0
        }
    }
}

/// What the printer finishes before it takes the next command.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Wait {
    /// The planned moves (M400).
    Moves,
    Seconds(f64),
    Hotend {
        cool: bool,
    },
    Bed {
        cool: bool,
    },
    /// A person, or M108.
    Person,
}

/// What is due once the waits are over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Due {
    /// The host's `ok`.
    Ok,
    /// The end of the file being printed.
    End,
}

/// A file being printed.
struct Playing {
    name: String,
    data: Arc<Vec<u8>>,
    at: usize,
    paused: bool,
}

/// A print and what it takes to draw it.
struct Job {
    print: Print3d,
    gcode: Gcode,
    tally: Tally,
    from: Toolhead,
    missed: Vec<[u32; 2]>,
}

enum Gcode {
    File(Arc<Vec<u8>>),
    Streamed(Vec<u8>),
    Gone,
}

impl Job {
    fn new(id: u32, name: String, source: PrintSource, gcode: Gcode, from: Toolhead) -> Job {
        Job {
            print: Print3d {
                id,
                name,
                source,
                state: PrintState::Printing,
                progress: None,
                lines: 0,
                bytes: 0,
                layers: 0,
                size_mm: None,
                size_of: "everything",
                filament_mm: 0.0,
                seconds: 0.0,
                hotend_c: 0.0,
                bed_c: 0.0,
                not_laid: Unfed::default(),
                clipped_moves: 0,
                kept: true,
            },
            gcode,
            tally: Tally::default(),
            from,
            missed: Vec::new(),
        }
    }

    fn view(&self) -> Print3d {
        let round = |v: f64, places: i32| (v * 10f64.powi(places)).round() / 10f64.powi(places);
        let mut p = self.print.clone();
        p.layers = self.tally.layers();
        p.size_mm = self.tally.size().map(|s| s.map(|v| round(v, 2)));
        p.size_of = if self.tally.knows_model() {
            "model"
        } else {
            "everything"
        };
        p.filament_mm = round(self.tally.filament, 1);
        p.seconds = round(p.seconds, 1);
        p.progress = p.progress.map(|v| round(v, 4));
        p.not_laid.cold_mm = round(p.not_laid.cold_mm, 1);
        p.not_laid.jammed_mm = round(p.not_laid.jammed_mm, 1);
        p.kept = !matches!(self.gcode, Gcode::Gone);
        p
    }

    fn held(&self) -> usize {
        match &self.gcode {
            Gcode::File(d) => d.len(),
            Gcode::Streamed(d) => d.len(),
            Gcode::Gone => 0,
        }
    }

    /// The line just counted laid nothing.
    fn miss(&mut self) {
        let line = self.print.lines - 1;
        match self.missed.last_mut() {
            Some(last) if last[1] + 1 >= line => last[1] = line,
            _ => self.missed.push([line, line]),
        }
    }
}

/// The printer. See the module's documentation.
pub struct Machine {
    name: String,
    uuid: String,
    state: Printer3dState,
    head: Toolhead,
    hotend: Heater,
    bed: Heater,
    /// The part fan, 0 to 255.
    fan: u8,
    /// Seconds each planned move has left.
    planner: VecDeque<f64>,
    waits: VecDeque<Wait>,
    due: Option<Due>,
    /// The command being run has said its own `ok`.
    answered: bool,
    /// Why the print is held, as the host was last told.
    told: Option<&'static str>,
    /// Why the firmware halted (`kill()`), until it restarts.
    halted: Option<String>,

    /// The line being received, and whether it is already too long.
    line: Vec<u8>,
    /// Commands received and not run.
    queue: VecDeque<String>,
    last_line: i64,
    resends: u64,
    out: Vec<u8>,
    report_temps: Every,
    report_file: Every,
    busy: Every,
    heating: Every,

    files: BTreeMap<String, Arc<Vec<u8>>>,
    /// The file M23 or the network selected.
    selected: Option<String>,
    /// The file M28 is writing.
    writing: Option<(String, Vec<u8>)>,
    playing: Option<Playing>,

    jobs: Vec<Job>,
    /// The print in progress, by its place in `jobs`.
    current: Option<usize>,
    /// A streamed print that is over, whose end G-code is still coming.
    trailing: Option<usize>,
    /// Lines since the last print, and where they started from: the next print's homing and
    /// heating.
    preamble: VecDeque<String>,
    preamble_from: Toolhead,
    /// What M117 put on the screen.
    display: String,
    /// What M73 said, 0 to 1.
    host_progress: Option<f64>,
}

/// Something done each so many seconds, never at 0.
#[derive(Debug, Clone, Copy, Default)]
struct Every {
    period: f64,
    since: f64,
}

impl Every {
    fn of(period: f64) -> Every {
        Every { period, since: 0.0 }
    }

    fn due(&mut self, seconds: f64) -> bool {
        self.since += seconds;
        if self.period <= 0.0 || self.since < self.period {
            return false;
        }
        self.since = 0.0;
        true
    }
}

impl Machine {
    /// A printer at rest. `name` is what M115 calls the machine, and its UUID is made from
    /// `serial`.
    pub fn new(name: &str, serial: &str) -> Machine {
        let state = Printer3dState::default();
        let heater = |warms, cools| Heater {
            now: AMBIENT,
            target: 0.0,
            warms,
            cools,
        };
        let head = Toolhead::new(state.volume);
        Machine {
            name: name.to_string(),
            uuid: uuid(serial),
            state,
            preamble_from: head.clone(),
            head,
            hotend: heater(3.5, 1.2),
            bed: heater(0.8, 0.15),
            fan: 0,
            planner: VecDeque::new(),
            waits: VecDeque::new(),
            due: None,
            answered: false,
            told: None,
            halted: None,
            line: Vec::new(),
            queue: VecDeque::new(),
            last_line: 0,
            resends: 0,
            out: Vec::new(),
            report_temps: Every::default(),
            report_file: Every::default(),
            busy: Every::of(KEEPALIVE),
            heating: Every::of(1.0),
            files: BTreeMap::new(),
            selected: None,
            writing: None,
            playing: None,
            jobs: Vec::new(),
            current: None,
            trailing: None,
            preamble: VecDeque::new(),
            display: String::new(),
            host_progress: None,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn uuid(&self) -> &str {
        &self.uuid
    }

    pub fn state(&self) -> &Printer3dState {
        &self.state
    }

    /// Whether it runs commands: it has power and has not halted.
    pub fn operational(&self) -> bool {
        !self.state.offline && self.halted.is_none()
    }

    pub fn halted(&self) -> Option<&str> {
        self.halted.as_deref()
    }

    // The agent's side.

    /// Put the printer in `next`. Setting a state always restarts a printer that halted,
    /// unless what halted it is still there.
    pub fn set(&mut self, next: Printer3dState) -> Result<()> {
        if next.volume != self.state.volume {
            if self.current.is_some() {
                return Err(Error::invalid(
                    "the volume cannot change during a print: cancel it first",
                ));
            }
            self.head.volume = next.volume;
            self.preamble_from.volume = next.volume;
            for (at, side) in self.head.at.iter_mut().zip(next.volume) {
                *at = at.min(side);
            }
        }
        let was_off = self.state.offline;
        self.state = next;
        if next.offline {
            if !was_off {
                self.stop();
                self.out.clear();
                self.halted = None;
            }
            return Ok(());
        }
        if next.thermal_runaway {
            if self.halted.is_none() {
                self.say("Error:Thermal Runaway, system stopped! Heater_ID: 0");
                self.kill("Thermal Runaway, system stopped! Heater_ID: 0");
            }
            return Ok(());
        }
        if was_off || self.halted.is_some() {
            self.boot();
            return Ok(());
        }
        self.settle_state();
        Ok(())
    }

    /// Press a button on the printer's screen.
    pub fn act(&mut self, action: PrintAction) -> Result<()> {
        let refuse = |why: &str| Err(Error::invalid(why));
        if !self.operational() {
            return refuse("the printer is off or halted: printer3d <id> ready starts it again");
        }
        if action == PrintAction::Resume && self.waits.contains(&Wait::Person) {
            self.answer();
            return Ok(());
        }
        let Some(source) = self.current.map(|j| self.jobs[j].print.source) else {
            return refuse("nothing is printing");
        };
        match (source, action) {
            (PrintSource::File, PrintAction::Pause) => self.pause(true),
            (PrintSource::File, PrintAction::Resume) => self.pause(false),
            // The host has the G-code, so the printer can only ask it.
            (PrintSource::Host, PrintAction::Pause) => self.say("//action:pause"),
            (PrintSource::Host, PrintAction::Resume) => self.say("//action:resume"),
            (_, PrintAction::Cancel) => {
                if source == PrintSource::Host {
                    self.say("//action:cancel");
                }
                self.cancel();
            }
        }
        Ok(())
    }

    // Files, for the network and the SD card commands.

    pub fn files(&self) -> &BTreeMap<String, Arc<Vec<u8>>> {
        &self.files
    }

    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Keep `data` as `name`, in place of any file of that name.
    pub fn store(&mut self, name: &str, data: Vec<u8>) -> Result<()> {
        if data.len() > MAX_GCODE {
            return Err(Error::invalid(format!(
                "{name} is over {} MiB",
                MAX_GCODE >> 20
            )));
        }
        if self.playing.as_ref().is_some_and(|p| p.name == name) {
            return Err(Error::invalid(format!("{name} is being printed")));
        }
        let others: usize = self
            .files
            .iter()
            .filter(|(n, _)| *n != name)
            .map(|(_, d)| d.len())
            .sum();
        if others + data.len() > MAX_KEPT {
            return Err(Error::invalid(
                "the printer's storage is full: delete a file",
            ));
        }
        self.files.insert(name.to_string(), Arc::new(data));
        Ok(())
    }

    /// Delete a file; whether there was one. The one being printed stays.
    pub fn remove(&mut self, name: &str) -> Result<bool> {
        if self.playing.as_ref().is_some_and(|p| p.name == name) {
            return Err(Error::invalid(format!("{name} is being printed")));
        }
        if self.selected.as_deref() == Some(name) {
            self.selected = None;
        }
        Ok(self.files.remove(name).is_some())
    }

    pub fn select(&mut self, name: &str) -> Result<()> {
        if self.current.is_some() {
            return Err(Error::invalid("a print is in progress"));
        }
        if !self.files.contains_key(name) {
            return Err(Error::invalid(format!("the printer has no file {name}")));
        }
        self.selected = Some(name.to_string());
        Ok(())
    }

    /// Print the selected file from its start.
    pub fn start(&mut self) -> Result<()> {
        if !self.operational() {
            return Err(Error::invalid("the printer is off or halted"));
        }
        if self.current.is_some() {
            return Err(Error::invalid("a print is in progress"));
        }
        let Some((name, data)) = self
            .selected
            .as_ref()
            .and_then(|n| Some((n.clone(), self.files.get(n)?.clone())))
        else {
            return Err(Error::invalid("no file is selected"));
        };
        self.end_trailing();
        self.preamble.clear();
        let id = self.jobs.len() as u32 + 1;
        self.jobs.push(Job::new(
            id,
            name.clone(),
            PrintSource::File,
            Gcode::File(data.clone()),
            self.head.clone(),
        ));
        self.current = Some(self.jobs.len() - 1);
        self.host_progress = None;
        self.playing = Some(Playing {
            name,
            data,
            at: 0,
            paused: false,
        });
        self.forget_old();
        self.settle_state();
        Ok(())
    }

    /// Pause a file's print, or go on with it.
    pub fn pause(&mut self, pause: bool) {
        if let Some(p) = &mut self.playing {
            p.paused = pause;
        }
        self.settle_state();
    }

    /// Stop the print, with the heaters off.
    pub fn cancel(&mut self) {
        // What a host had sent by then still arrives, and is this print's, not a new one's.
        self.finish(PrintState::Canceled);
        self.halt_motion();
        self.cool();
    }

    /// Set a heater, as a person or a print server does: °C, 0 for off.
    pub fn heat(&mut self, hotend: Option<f64>, bed: Option<f64>) {
        if let Some(t) = hotend {
            self.set_hotend(t);
        }
        if let Some(t) = bed {
            self.set_bed(t);
        }
    }

    /// Run a line of G-code that came some other way than the serial port.
    pub fn command(&mut self, line: &str) {
        self.accept(line.trim().to_string());
    }

    // What it says of itself.

    /// `offline`, `halted`, `paused`, `printing` or `idle`.
    pub fn status(&self) -> &'static str {
        if self.state.offline {
            return "offline";
        }
        if self.halted.is_some() {
            return "halted";
        }
        match self.current {
            Some(j) if self.jobs[j].print.state == PrintState::Paused => "paused",
            Some(_) => "printing",
            None => "idle",
        }
    }

    /// The print in progress, or else the last one.
    pub fn print(&self) -> Option<Print3d> {
        self.current
            .map(|j| &self.jobs[j])
            .or(self.jobs.last())
            .map(Job::view)
    }

    /// The hotend's temperature and target, then the bed's, °C.
    pub fn temperatures(&self) -> [[f64; 2]; 2] {
        [self.hotend, self.bed].map(|h| [(h.now * 100.0).round() / 100.0, h.target])
    }

    /// How far the file being printed is, bytes, and its length.
    pub fn file_position(&self) -> Option<(usize, usize)> {
        self.playing.as_ref().map(|p| (p.at, p.data.len()))
    }

    /// For `get`.
    pub fn view(&self) -> Value {
        let [hotend, bed] = self
            .temperatures()
            .map(|[now, target]| json!({ "celsius": now, "target": target }));
        let at = self.head.at.map(|v| (v * 1000.0).round() / 1000.0);
        json!({
            "state": self.status(),
            "halted": self.halted,
            "waiting_for_person": self.waits.contains(&Wait::Person),
            "hotend": hotend,
            "bed": bed,
            "fan": (f64::from(self.fan) / 255.0 * 100.0).round(),
            "head": at,
            "display": self.display,
            "prints": self.jobs.len(),
            "print": self.print(),
            "files": self.files.keys().collect::<Vec<_>>(),
            "resends": self.resends,
        })
    }

    pub fn prints(&self) -> Vec<Print3d> {
        self.jobs.iter().map(Job::view).collect()
    }

    fn job(&self, id: u32) -> Option<&Job> {
        self.jobs.iter().find(|j| j.print.id == id)
    }

    pub fn gcode(&self, id: u32) -> Option<Arc<Vec<u8>>> {
        match &self.job(id)?.gcode {
            Gcode::File(d) => Some(d.clone()),
            Gcode::Streamed(d) => Some(Arc::new(d.clone())),
            Gcode::Gone => None,
        }
    }

    pub fn laid(&self, id: u32) -> Option<Laid> {
        let job = self.job(id)?;
        Some(Laid {
            gcode: self.gcode(id)?,
            from: job.from.clone(),
            lines: job.print.lines,
            missed: job.missed.clone(),
        })
    }

    // The serial port.

    /// The bytes it has to say, taken.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }

    /// Bytes from the host.
    pub fn receive(&mut self, data: &[u8]) {
        if !self.operational() {
            self.line.clear();
            return;
        }
        for &b in data {
            if b != b'\n' && b != b'\r' {
                if self.line.len() < MAX_LINE {
                    self.line.push(b);
                }
                continue;
            }
            let line = std::mem::take(&mut self.line);
            let line = String::from_utf8_lossy(&line).trim().to_string();
            if line.is_empty() || line.starts_with(';') {
                // Marlin skips an empty line without an ok.
                continue;
            }
            match self.numbered(&line) {
                Ok(command) => self.accept(command),
                Err(why) => {
                    // Marlin's gcode_line_error and flush_and_request_resend.
                    self.resends += 1;
                    self.say(&format!("Error:{why}, Last Line: {}", self.last_line));
                    self.say(&format!("Resend: {}", self.last_line + 1));
                    self.say("ok");
                }
            }
            if !self.operational() {
                return;
            }
        }
    }

    /// Check a line's number and checksum, `N<n> <command>*<sum>`, and take them off. The
    /// checksum is each byte before the `*`, XORed.
    fn numbered(&mut self, line: &str) -> std::result::Result<String, &'static str> {
        let Some(rest) = line.strip_prefix(['N', 'n']) else {
            // M110 counts from here, not from when its turn comes: the lines after it may
            // have arrived by then.
            if let Some(n) = Command::parse(line)
                .filter(|c| c.is('M', 110))
                .and_then(|c| c.number('N'))
            {
                self.last_line = n as i64;
            }
            return Ok(line.to_string());
        };
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let Ok(number) = rest[..digits].parse::<i64>() else {
            return Ok(line.to_string());
        };
        let Some((text, sum)) = line.rsplit_once('*') else {
            return Err("No Checksum with line number");
        };
        let actual = text.bytes().fold(0u8, |a, b| a ^ b);
        if sum.trim().parse::<u8>() != Ok(actual) {
            return Err("checksum mismatch");
        }
        let command = rest[digits..]
            .rsplit_once('*')
            .map_or("", |(c, _)| c)
            .trim()
            .to_string();
        // M110 says what the line number is, so its own is not checked.
        if let Some(c) = Command::parse(&command).filter(|c| c.is('M', 110)) {
            self.last_line = c.number('N').map_or(number, |n| n as i64);
            return Ok(command);
        }
        if number != self.last_line + 1 {
            return Err("Line Number is not Last Line Number+1");
        }
        self.last_line = number;
        Ok(command)
    }

    /// Queue a command. The few that cannot wait their turn act now (Marlin's
    /// EMERGENCY_PARSER).
    fn accept(&mut self, line: String) {
        if !self.operational() {
            return;
        }
        // Inside a file being written they are the file's.
        if self.writing.is_none() {
            match Command::parse(&line).map(|c| (c.letter, c.code)) {
                Some(('M', 108)) => self.answer(),
                Some(('M', 112)) => {
                    self.kill("M112 Shutdown");
                    return;
                }
                Some(('M', 410)) => self.halt_motion(),
                _ => {}
            }
        }
        if self.queue.len() < MAX_QUEUE {
            self.queue.push_back(line);
        }
    }

    fn say(&mut self, line: &str) {
        if self.state.offline || self.out.len() > MAX_OUT {
            return;
        }
        self.out.extend_from_slice(line.as_bytes());
        self.out.push(b'\n');
    }

    // Time.

    /// Let `seconds` pass.
    pub fn tick(&mut self, seconds: f64) {
        let mut left = seconds * self.state.speed;
        let mut steps = MAX_STEPS;
        loop {
            if !self.feed(&mut steps) {
                // Out of steps: the rest of this tick is given up, not saved for the next.
                break;
            }
            match self.next_change() {
                Some(dt) if dt <= left => {
                    self.pass(dt);
                    left -= dt;
                }
                _ => {
                    self.pass(left);
                    break;
                }
            }
        }
        self.settle_state();
        self.report(seconds);
    }

    /// Why the print is held, if one is under way and something holds it.
    fn held(&self) -> Option<&'static str> {
        self.current?;
        self.state.hold()
    }

    /// Seconds until a wait or a planned move ends.
    fn next_change(&self) -> Option<f64> {
        if !self.operational() {
            return None;
        }
        let moving = match self.held() {
            Some(_) => None,
            None => self.planner.front().copied(),
        };
        let waiting = match self.waits.front() {
            None | Some(Wait::Moves | Wait::Person) => None,
            Some(Wait::Seconds(_)) if self.held().is_some() => None,
            Some(Wait::Seconds(s)) => Some(*s),
            Some(Wait::Hotend { cool }) => Some(self.hotend.eta(*cool)),
            Some(Wait::Bed { cool }) => Some(self.bed.eta(*cool)),
        };
        match (moving, waiting) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn pass(&mut self, seconds: f64) {
        self.hotend.pass(seconds);
        self.bed.pass(seconds);
        if !self.operational() || self.held().is_some() {
            return;
        }
        // Neither a pause nor waiting for the host's next line is printing: sped up, the
        // printer waits for the host most of the time.
        let busy =
            !self.planner.is_empty() || self.waits.front().is_some_and(|w| *w != Wait::Person);
        if let (Some(j), true) = (self.current, busy) {
            self.jobs[j].print.seconds += seconds;
        }
        if let Some(Wait::Seconds(s)) = self.waits.front_mut() {
            *s -= seconds;
        }
        let mut left = seconds;
        while let Some(front) = self.planner.front_mut() {
            *front -= left;
            if *front > 1e-9 {
                break;
            }
            left = -*front;
            self.planner.pop_front();
        }
    }

    /// Whether the front wait is over.
    fn over(&self, wait: Wait) -> bool {
        match wait {
            Wait::Moves => self.planner.is_empty(),
            Wait::Seconds(s) => s <= 1e-9,
            Wait::Hotend { cool } => self.hotend.eta(cool) <= 1e-9,
            Wait::Bed { cool } => self.bed.eta(cool) <= 1e-9,
            Wait::Person => false,
        }
    }

    /// Run every command that can run now. False once `steps` are used up.
    fn feed(&mut self, steps: &mut usize) -> bool {
        while self.operational() && self.held().is_none() {
            while self.waits.front().is_some_and(|w| self.over(*w)) {
                self.waits.pop_front();
            }
            if !self.waits.is_empty() {
                return true;
            }
            match self.due.take() {
                Some(Due::Ok) => self.say("ok"),
                Some(Due::End) => {
                    self.say("Done printing file");
                    self.finish(PrintState::Completed);
                }
                None => {}
            }
            if self.planner.len() >= PLANNER {
                return true;
            }
            if *steps == 0 {
                return false;
            }
            *steps -= 1;
            if let Some(line) = self.queue.pop_front() {
                self.run_queued(&line);
            } else if !self.play() {
                return true;
            }
        }
        true
    }

    fn run_queued(&mut self, line: &str) {
        if self.writing.is_some() {
            self.write(line);
        } else {
            self.stream(line);
            self.run(line);
        }
        if !self.operational() {
            return;
        }
        if std::mem::take(&mut self.answered) {
            return;
        }
        if self.waits.is_empty() {
            self.say("ok");
        } else {
            self.due = Some(Due::Ok);
        }
    }

    /// Run the next line of the file being printed. False when there is none to run.
    fn play(&mut self) -> bool {
        let (line, at, len) = {
            let Some(p) = self.playing.as_mut().filter(|p| !p.paused) else {
                return false;
            };
            if p.at >= p.data.len() {
                self.waits.push_back(Wait::Moves);
                self.due = Some(Due::End);
                self.playing = None;
                return true;
            }
            let rest = &p.data[p.at..];
            let end = rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len());
            let line = String::from_utf8_lossy(&rest[..end.min(MAX_LINE)]).into_owned();
            p.at = (p.at + end + 1).min(p.data.len());
            (line, p.at, p.data.len())
        };
        if let Some(j) = self.current {
            let job = &mut self.jobs[j];
            job.print.lines += 1;
            job.print.bytes = at as u64;
            job.print.progress = Some(at as f64 / len as f64);
            job.tally.remark(&line);
        }
        self.run(&line);
        true
    }

    // Prints.

    /// Note a line the host streams: into the print it is part of, or for the next one's
    /// start. Marlin calls a print started when M109 or M190 waits for heat, and over when
    /// both heaters are turned off (PRINTJOB_TIMER_AUTOSTART); M75 and M77 say so outright.
    fn stream(&mut self, line: &str) {
        let Some(c) = Command::parse(line) else {
            return;
        };
        if self.playing.is_some() || asks(&c) {
            return;
        }
        let heats = c.number('S').or(c.number('R')).unwrap_or(0.0) > 0.0;
        let begins = c.is('M', 75) || ((c.is('M', 109) || c.is('M', 190)) && heats);
        if self.current.is_none() {
            let prepares = begins || c.is('G', 28) || ((c.is('M', 104) || c.is('M', 140)) && heats);
            if prepares {
                self.end_trailing();
            }
            if let Some(j) = self.trailing {
                self.append(j, line);
                if c.is('M', 84) || c.is('M', 18) {
                    self.trailing = None;
                }
                return;
            }
            // Extruding along a path is printing, whoever waited for the heat.
            let extrudes = matches!((c.letter, c.code), ('G', 1..=3))
                && c.number('E').is_some()
                && (c.has('X') || c.has('Y'))
                && self.hotend.now >= MIN_EXTRUDE;
            if !begins && !extrudes {
                if self.preamble.is_empty() {
                    self.preamble_from = self.head.clone();
                }
                if self.preamble.len() == MAX_PREAMBLE {
                    self.preamble.pop_front();
                }
                self.preamble.push_back(line.to_string());
                return;
            }
            self.begin_streamed();
        }
        if let Some(j) = self.current {
            self.append(j, line);
        }
    }

    fn begin_streamed(&mut self) {
        let from = if self.preamble.is_empty() {
            self.head.clone()
        } else {
            self.preamble_from.clone()
        };
        let id = self.jobs.len() as u32 + 1;
        self.jobs.push(Job::new(
            id,
            format!("print {id}"),
            PrintSource::Host,
            Gcode::Streamed(Vec::new()),
            from,
        ));
        let j = self.jobs.len() - 1;
        for line in std::mem::take(&mut self.preamble) {
            self.append(j, &line);
        }
        // Nothing hot enough to extrude came before the print, so nothing was laid.
        if let Some(last) = self.jobs[j].print.lines.checked_sub(1) {
            self.jobs[j].missed.push([0, last]);
        }
        self.current = Some(j);
        self.host_progress = None;
        self.forget_old();
    }

    fn append(&mut self, j: usize, line: &str) {
        let job = &mut self.jobs[j];
        if let Gcode::Streamed(g) = &mut job.gcode {
            if g.len() + line.len() < MAX_GCODE {
                g.extend_from_slice(line.as_bytes());
                g.push(b'\n');
            }
            job.print.bytes = g.len() as u64;
        }
        job.print.lines += 1;
        job.tally.remark(line);
    }

    fn end_trailing(&mut self) {
        self.trailing = None;
    }

    /// End the print in progress, if there is one.
    fn finish(&mut self, state: PrintState) {
        self.playing = None;
        let Some(j) = self.current.take() else { return };
        let print = &mut self.jobs[j].print;
        print.state = state;
        if state == PrintState::Completed && print.source == PrintSource::File {
            print.progress = Some(1.0);
        }
        if print.source == PrintSource::Host {
            self.trailing = Some(j);
        }
    }

    /// Drop the oldest prints' G-code once too much is held. A file's is shared with the file.
    fn forget_old(&mut self) {
        let mut held: usize = self.jobs.iter().map(Job::held).sum();
        let last = self.jobs.len().saturating_sub(1);
        for job in &mut self.jobs[..last] {
            if held <= MAX_KEPT {
                return;
            }
            held -= job.held();
            job.gcode = Gcode::Gone;
            job.missed = Vec::new();
        }
    }

    /// Say in the print in progress whether it is paused.
    fn settle_state(&mut self) {
        // Marlin's host actions: `paused`, with why, tells the host the printer has paused
        // itself, and `resumed` that it goes on.
        let hold = self.held();
        match (std::mem::replace(&mut self.told, hold), hold) {
            (None, Some(why)) => self.say(&format!("//action:paused {why} 0")),
            (Some(_), None) if self.current.is_some() => self.say("//action:resumed"),
            _ => {}
        }
        let Some(j) = self.current else { return };
        let paused = hold.is_some()
            || self.waits.contains(&Wait::Person)
            || self.playing.as_ref().is_some_and(|p| p.paused);
        let print = &mut self.jobs[j].print;
        if !print.state.over() {
            print.state = if paused {
                PrintState::Paused
            } else {
                PrintState::Printing
            };
        }
    }

    // Stopping.

    fn halt_motion(&mut self) {
        self.planner.clear();
        self.waits.clear();
        if self.due == Some(Due::End) {
            self.due = None;
        }
    }

    fn cool(&mut self) {
        self.hotend.target = 0.0;
        self.bed.target = 0.0;
        self.fan = 0;
    }

    /// Everything the printer was doing is lost.
    fn stop(&mut self) {
        self.finish(PrintState::Failed);
        self.trailing = None;
        self.halt_motion();
        self.cool();
        self.due = None;
        self.queue.clear();
        self.line.clear();
        self.writing = None;
        self.preamble.clear();
    }

    /// Marlin's `kill()`: say so, turn everything off, and answer nothing until a restart.
    fn kill(&mut self, why: &str) {
        self.say("Error:Printer halted. kill() called!");
        self.stop();
        self.halted = Some(why.to_string());
    }

    /// Power on: what a board says as it starts, with what it was told before forgotten.
    fn boot(&mut self) {
        self.halted = None;
        self.head = Toolhead::new(self.state.volume);
        self.last_line = 0;
        self.report_temps = Every::default();
        self.report_file = Every::default();
        self.display.clear();
        self.host_progress = None;
        self.selected = None;
        self.say("start");
        self.say("echo:SD card ok");
    }

    /// A person said go on: end a wait for one, or for heat (M108).
    fn answer(&mut self) {
        self.waits
            .retain(|w| !matches!(w, Wait::Person | Wait::Hotend { .. } | Wait::Bed { .. }));
        self.settle_state();
    }

    // What it says unasked.

    fn report(&mut self, seconds: f64) {
        if !self.operational() {
            return;
        }
        if self.report_temps.due(seconds) {
            let t = self.temperature_line();
            self.say(&t);
        }
        if self.report_file.due(seconds) {
            let p = self.file_line();
            self.say(&p);
        }
        // While a command of the host's is not done, so that it does not take the silence for
        // a lost printer.
        if self.due != Some(Due::Ok) && self.queue.is_empty() {
            return;
        }
        if self.held().is_some() || self.waits.front() == Some(&Wait::Person) {
            if self.busy.due(seconds) {
                self.say("echo:busy: paused for user");
            }
        } else if matches!(
            self.waits.front(),
            Some(Wait::Hotend { .. } | Wait::Bed { .. })
        ) {
            // M109 and M190 report the temperature each second while they wait.
            if self.heating.due(seconds) {
                let t = self.temperature_line();
                self.say(&format!("{t} W:?"));
            }
        } else if self.busy.due(seconds) {
            self.say("echo:busy: processing");
        }
    }

    /// ` T:24.50 /200.00 B:22.00 /60.00 @:127 B@:127`, the last two the heaters' power.
    fn temperature_line(&self) -> String {
        let power = |h: &Heater| if h.now < h.target - THERE { 127 } else { 0 };
        format!(
            " T:{:.2} /{:.2} B:{:.2} /{:.2} @:{} B@:{}",
            self.hotend.now,
            self.hotend.target,
            self.bed.now,
            self.bed.target,
            power(&self.hotend),
            power(&self.bed)
        )
    }

    fn file_line(&self) -> String {
        match &self.playing {
            Some(p) => format!("SD printing byte {}/{}", p.at, p.data.len()),
            None => "Not SD printing".into(),
        }
    }

    // Commands.

    fn set_hotend(&mut self, celsius: f64) {
        self.hotend.target = celsius.clamp(0.0, MAX_HOTEND);
        let t = self.hotend.target;
        if let Some(j) = self.current {
            let p = &mut self.jobs[j].print;
            p.hotend_c = p.hotend_c.max(t);
        }
        self.maybe_over();
    }

    fn set_bed(&mut self, celsius: f64) {
        self.bed.target = celsius.clamp(0.0, MAX_BED);
        let t = self.bed.target;
        if let Some(j) = self.current {
            let p = &mut self.jobs[j].print;
            p.bed_c = p.bed_c.max(t);
        }
        self.maybe_over();
    }

    /// A streamed print is over once both heaters are off.
    fn maybe_over(&mut self) {
        if self.hotend.target == 0.0 && self.bed.target == 0.0 {
            self.streamed_over();
        }
    }

    fn streamed_over(&mut self) {
        let streamed = self
            .current
            .is_some_and(|j| self.jobs[j].print.source == PrintSource::Host);
        if streamed {
            // A host that cancels turns the heaters off as it does at the end. Where the slicer
            // says how far the print is, that tells the two apart.
            let short = self.host_progress.is_some_and(|p| p < NEARLY_DONE);
            self.finish(if short {
                PrintState::Canceled
            } else {
                PrintState::Completed
            });
        }
    }

    fn run(&mut self, line: &str) {
        let Some(c) = Command::parse(line) else {
            // A file's blank lines and comments. A host's line that is no command is unknown.
            let text = line.split(';').next().unwrap_or("").trim();
            if !text.is_empty() {
                self.unknown(text);
            }
            return;
        };
        let target = c.number('S').or(c.number('R'));
        match (c.letter, c.code) {
            ('G', 0..=3) => self.go(&c),
            ('G', 4) => {
                let seconds = c
                    .number('S')
                    .or(c.number('P').map(|ms| ms / 1000.0))
                    .unwrap_or(0.0)
                    .max(0.0);
                self.waits.extend([Wait::Moves, Wait::Seconds(seconds)]);
            }
            ('G', 28) => {
                if let Some(m) = self.head.apply(&c) {
                    self.waits.extend([Wait::Moves, Wait::Seconds(m.seconds)]);
                }
            }
            // Bed levelling: a probe each 1.5 s or so on a 5 by 5 grid.
            ('G', 29) => self.waits.extend([Wait::Moves, Wait::Seconds(40.0)]),
            ('G', 20 | 21 | 90 | 91 | 92) | ('M', 82 | 83 | 220 | 221) => {
                self.head.apply(&c);
            }
            // Firmware retraction, plane selection, probe docking and the like: nothing to see.
            ('G', 10 | 11 | 17 | 18 | 19 | 27 | 30 | 31 | 32) => {}
            ('M', 0 | 1) => {
                if !c.text.is_empty() {
                    self.display = c.text.to_string();
                }
                self.ask_person("M0/M1");
            }
            ('M', 600) => self.ask_person("filament change"),
            ('M', 18 | 84) => {
                let laid = self
                    .current
                    .is_some_and(|j| self.jobs[j].tally.layers() > 0);
                if laid {
                    self.streamed_over();
                    self.end_trailing();
                }
            }
            ('M', 20) => {
                self.say("Begin file list");
                let list: Vec<String> = self
                    .files
                    .iter()
                    .map(|(n, d)| format!("{n} {}", d.len()))
                    .collect();
                for f in list {
                    self.say(&f);
                }
                self.say("End file list");
            }
            ('M', 21) => self.say("echo:SD card ok"),
            ('M', 23) => self.select_card(c.text),
            ('M', 24) => {
                if self.playing.is_some() {
                    self.pause(false);
                } else if self.start().is_err() {
                    self.say("echo:No file selected");
                }
            }
            ('M', 25) => self.pause(true),
            ('M', 27) => {
                if let Some(s) = c.number('S') {
                    self.report_file = Every::of(s.clamp(0.0, 60.0));
                } else {
                    let p = self.file_line();
                    self.say(&p);
                }
            }
            ('M', 28) => match card_name(c.text) {
                Some(name) => {
                    self.say(&format!("Writing to file: {name}"));
                    self.writing = Some((name, Vec::new()));
                }
                None => self.say(&format!("open failed, File: {}.", c.text)),
            },
            ('M', 29) => {}
            ('M', 30) => {
                let gone = card_name(c.text).is_some_and(|n| self.remove(&n).unwrap_or(false));
                self.say(&if gone {
                    format!("File deleted:{}", c.text)
                } else {
                    format!("Deletion failed, File: {}.", c.text)
                });
            }
            ('M', 31) => {
                let s = self.print().map_or(0.0, |p| p.seconds) as u64;
                self.say(&format!(
                    "echo:Print time: {}h {}m {}s",
                    s / 3600,
                    s / 60 % 60,
                    s % 60
                ));
            }
            ('M', 73) => {
                if let Some(p) = c.number('P') {
                    let p = p.clamp(0.0, 100.0) / 100.0;
                    self.host_progress = Some(p);
                    if let Some(j) = self.current {
                        let print = &mut self.jobs[j].print;
                        if print.source == PrintSource::Host {
                            print.progress = Some(p);
                        }
                    }
                }
            }
            ('M', 77) => self.streamed_over(),
            ('M', 104) => self.set_hotend(target.unwrap_or(self.hotend.target)),
            ('M', 140) => self.set_bed(target.unwrap_or(self.bed.target)),
            ('M', 109) => {
                self.set_hotend(target.unwrap_or(self.hotend.target));
                self.waits
                    .extend([Wait::Moves, Wait::Hotend { cool: c.has('R') }]);
            }
            ('M', 190) => {
                self.set_bed(target.unwrap_or(self.bed.target));
                self.waits
                    .extend([Wait::Moves, Wait::Bed { cool: c.has('R') }]);
            }
            // The one answer that has its ok on the same line, before it.
            ('M', 105) => {
                let t = self.temperature_line();
                self.say(&format!("ok{t}"));
                self.answered = true;
            }
            ('M', 106) => self.fan = c.number('S').unwrap_or(255.0).clamp(0.0, 255.0) as u8,
            ('M', 107) => self.fan = 0,
            ('M', 113) => {
                if let Some(s) = c.number('S') {
                    self.busy = Every::of(s.clamp(0.0, 60.0));
                }
            }
            ('M', 114) => {
                let [x, y, z] = self.head.logical();
                // The steps of each axis: 80 a millimetre, 400 for Z.
                let [cx, cy, cz] = self.head.at;
                self.say(&format!(
                    "X:{x:.2} Y:{y:.2} Z:{z:.2} E:{:.2} Count X:{} Y:{} Z:{}",
                    self.head.e,
                    (cx * 80.0) as i64,
                    (cy * 80.0) as i64,
                    (cz * 400.0) as i64
                ));
            }
            ('M', 115) => self.describe(),
            ('M', 117) => self.display = c.text.to_string(),
            ('M', 118) => {
                let text = c.text.to_string();
                self.say(&text);
            }
            ('M', 119) => {
                self.say("Reporting endstop status");
                for (i, axis) in ["x", "y", "z"].into_iter().enumerate() {
                    let hit = if self.head.at[i] == 0.0 {
                        "TRIGGERED"
                    } else {
                        "open"
                    };
                    self.say(&format!("{axis}_min: {hit}"));
                }
                let filament = if self.state.out_of_filament {
                    "open"
                } else {
                    "TRIGGERED"
                };
                self.say(&format!("filament: {filament}"));
            }
            ('M', 155) => {
                self.report_temps = Every::of(c.number('S').unwrap_or(0.0).clamp(0.0, 60.0));
            }
            ('M', 400) => self.waits.push_back(Wait::Moves),
            ('M', 524) => {
                if self.playing.is_some() {
                    self.cancel();
                }
            }
            // Done as they came in (numbered, accept), or for hardware and settings that change nothing
            // here: timers, limits, steps, probes, drivers, EEPROM, lights and sounds.
            (
                'M',
                17
                | 42
                | 75
                | 76
                | 78
                | 80
                | 81
                | 85
                | 92
                | 108
                | 110
                | 111
                | 120
                | 121
                | 122
                | 141
                | 145
                | 149
                | 150
                | 191
                | 200..=211
                | 217
                | 218
                | 226
                | 280
                | 300..=305
                | 350
                | 355
                | 401
                | 402
                | 404
                | 405
                | 406
                | 407
                | 410
                | 412
                | 413
                | 420
                | 421
                | 425
                | 428
                | 486
                | 500..=504
                | 540
                | 569
                | 572
                | 575
                | 593
                | 603
                | 605
                | 665
                | 666
                | 701
                | 702
                | 851
                | 862
                | 876
                | 900
                | 906..=919
                | 928,
            )
            | ('T', 0) => {}
            ('T', n) => self.say(&format!("echo:T{n} Invalid extruder")),
            _ => {
                let text = line.split(';').next().unwrap_or("").trim().to_string();
                self.unknown(&text);
            }
        }
    }

    fn unknown(&mut self, text: &str) {
        self.say(&format!("echo:Unknown command: \"{text}\""));
    }

    fn ask_person(&mut self, why: &str) {
        self.say(&format!("//action:paused {why}"));
        self.waits.extend([Wait::Moves, Wait::Person]);
    }

    fn go(&mut self, c: &Command) {
        let Some(m) = self.head.apply(c) else { return };
        self.planner.push_back(m.seconds);
        let too_long = m.filament > MAX_EXTRUDE;
        let cold = self.hotend.now < MIN_EXTRUDE;
        if m.filament > 0.0 && too_long {
            self.say("echo: too long extrusion prevented");
        } else if m.filament > 0.0 && cold {
            self.say("echo: cold extrusion prevented");
        }
        let jam = self.state.jam;
        let Some(j) = self.current.or(self.trailing) else {
            return;
        };
        let job = &mut self.jobs[j];
        job.print.clipped_moves += u32::from(m.clipped);
        if m.filament > 0.0 && (cold || too_long || jam) {
            let lost = if cold || too_long {
                &mut job.print.not_laid.cold_mm
            } else {
                &mut job.print.not_laid.jammed_mm
            };
            *lost += m.filament;
            job.miss();
            return;
        }
        // What is pulled back while cold or jammed was never pushed.
        if cold || jam {
            return;
        }
        job.tally.count(&m);
    }

    /// M23. Marlin's words for a file opened and for one that is not there.
    fn select_card(&mut self, name: &str) {
        let found = card_name(name).and_then(|n| {
            let size = self.files.get(&n)?.len();
            self.select(&n).ok()?;
            Some((n, size))
        });
        match found {
            Some((n, size)) => {
                self.say(&format!("echo:Now fresh file: {n}"));
                self.say(&format!("File opened: {n} Size: {size}"));
                self.say("File selected");
            }
            None => self.say(&format!("open failed, File: {name}.")),
        }
    }

    /// A line between M28 and M29.
    fn write(&mut self, line: &str) {
        let Some((name, mut data)) = self.writing.take() else {
            return;
        };
        if Command::parse(line).is_some_and(|c| c.is('M', 29)) {
            match self.store(&name, data) {
                Ok(()) => self.say("Done saving file."),
                Err(e) => self.say(&format!("Error:error writing to file: {}", e.message)),
            }
            return;
        }
        if data.len() + line.len() < MAX_GCODE {
            data.extend_from_slice(line.as_bytes());
            data.push(b'\n');
        }
        self.writing = Some((name, data));
    }

    /// M115. The name starts with Marlin, whose dialect this is, because hosts choose how to
    /// talk to a printer by it; the machine type and the name both say what it really is.
    fn describe(&mut self) {
        let [x, y, z] = self.state.volume;
        self.say(&format!(
            "FIRMWARE_NAME:Marlin-compatible (agent-hardware {}) SOURCE_CODE_URL:github.com/gkurt/agent-hardware PROTOCOL_VERSION:1.0 MACHINE_TYPE:{} EXTRUDER_COUNT:1 UUID:{}",
            env!("CARGO_PKG_VERSION"),
            self.name,
            self.uuid
        ));
        for (capability, yes) in [
            ("SERIAL_XON_XOFF", false),
            ("BINARY_FILE_TRANSFER", false),
            ("EEPROM", false),
            ("VOLUMETRIC", false),
            ("AUTOREPORT_POS", false),
            ("AUTOREPORT_TEMP", true),
            ("PROGRESS", false),
            ("PRINT_JOB", true),
            ("AUTOLEVEL", true),
            ("RUNOUT", true),
            ("Z_PROBE", true),
            ("LEVELING_DATA", false),
            ("BUILD_PERCENT", true),
            ("SOFTWARE_POWER", false),
            ("TOGGLE_LIGHTS", false),
            ("CASE_LIGHT_BRIGHTNESS", false),
            ("EMERGENCY_PARSER", true),
            ("HOST_ACTION_COMMANDS", true),
            ("PROMPT_SUPPORT", false),
            ("SDCARD", true),
            ("REPEAT", false),
            ("SD_WRITE", true),
            ("AUTOREPORT_SD_STATUS", true),
            ("LONG_FILENAME", false),
            ("THERMAL_PROTECTION", true),
            ("MOTION_MODES", false),
            ("ARCS", true),
            ("BABYSTEPPING", false),
            ("CHAMBER_TEMPERATURE", false),
            ("COOLER_TEMPERATURE", false),
            ("MEATPACK", false),
        ] {
            self.say(&format!("Cap:{capability}:{}", u8::from(yes)));
        }
        self.say(&format!(
            "area:{{full:{{min:{{x:0.0000,y:0.0000,z:0.0000}},max:{{x:{x:.4},y:{y:.4},z:{z:.4}}}}},work:{{min:{{x:0.0000,y:0.0000,z:0.0000}},max:{{x:{x:.4},y:{y:.4},z:{z:.4}}}}}}}"
        ));
    }
}

/// Commands that only ask, or talk about the connection: no part of a print.
fn asks(c: &Command) -> bool {
    matches!(
        (c.letter, c.code),
        (
            'M',
            20 | 21 | 23..=31 | 105 | 108 | 110 | 111 | 113 | 114 | 115 | 118 | 119 | 155 | 503
        )
    )
}

/// A name as the SD card commands give it: a leading `/` dropped, and no folders.
fn card_name(text: &str) -> Option<String> {
    let name = text.trim().trim_start_matches('/');
    let fine = !name.is_empty()
        && name.len() <= 200
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control);
    fine.then(|| name.to_string())
}

/// A UUID (version 8, RFC 9562 §5.8: made as the maker likes) from the device's serial, so a
/// host that remembers the printer finds it again. The hash is FNV-1a.
fn uuid(serial: &str) -> String {
    let hash = |salt: u8| {
        [salt]
            .into_iter()
            .chain(serial.bytes())
            .fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
            })
    };
    let (a, b) = (hash(1), hash(2));
    format!(
        "{:08x}-{:04x}-8{:03x}-{:04x}-{:012x}",
        a >> 32,
        (a >> 16) & 0xFFFF,
        a & 0xFFF,
        0x8000 | ((b >> 48) & 0x3FFF),
        b & 0xFFFF_FFFF_FFFF
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(w: &[&str]) -> Vec<String> {
        w.iter().map(|s| s.to_string()).collect()
    }

    fn set(m: &mut Machine, w: &[&str]) {
        let (next, actions) = m.state().with(&words(w)).unwrap();
        m.set(next).unwrap();
        for a in actions {
            m.act(a).unwrap();
        }
    }

    fn printer() -> Machine {
        let mut m = Machine::new("agent-hardware 3D Printer", "AH1");
        set(&mut m, &["speed=1000"]);
        m
    }

    /// Send a line and let time pass until it is answered.
    fn ask(m: &mut Machine, line: &str) -> String {
        m.receive(format!("{line}\n").as_bytes());
        let mut said = String::new();
        for _ in 0..1000 {
            m.tick(0.01);
            said += &String::from_utf8(m.take_output()).unwrap();
            if said.lines().any(|l| l == "ok" || l.starts_with("ok ")) {
                return said;
            }
        }
        panic!("no ok for {line}: {said}");
    }

    const CUBE: &str = "G28\nM140 S60\nM104 S210\nM190 S60\nM109 S210\nG90\nM83\n;LAYER_CHANGE\n;TYPE:Skirt\nG1 X5 Y5 Z0.2 F6000\nG1 X95 E3\n;TYPE:External perimeter\nG1 X10 Y10\nG1 X30 E1 F1200\nG1 Y30 E1\nG1 X10 E1\nG1 Y10 E1\n;LAYER_CHANGE\n;TYPE:External perimeter\nG1 Z0.4\nG1 X30 E1\nG1 Y30 E1\nG1 X10 E1\nG1 Y10 E1\nM104 S0\nM140 S0\nG1 X0 Y200\nM84\n";

    fn play(m: &mut Machine) -> Print3d {
        for _ in 0..1000 {
            m.tick(0.01);
            let p = m.print().unwrap();
            if p.state.over() {
                return p;
            }
        }
        panic!("the print never ended: {}", m.view());
    }

    #[test]
    fn conditions_and_actions_parse() {
        let s = Printer3dState::default();
        let (next, actions) = s
            .with(&words(&["jam", "speed=60x", "volume=256x256x256", "pause"]))
            .unwrap();
        assert!(next.jam);
        assert_eq!((next.speed, next.volume), (60.0, [256.0; 3]));
        assert_eq!(actions, [PrintAction::Pause]);
        let (next, _) = next.with(&words(&["ready"])).unwrap();
        assert_eq!((next.jam, next.speed), (false, 60.0));
        for bad in [
            "",
            "speed=0",
            "speed=1e9",
            "volume=1x2",
            "ready=off",
            "jam=maybe",
            "speed",
        ] {
            assert!(s.with(&words(&[bad])).is_err(), "{bad:?}");
        }
        assert!(s.with(&[]).is_err());
    }

    #[test]
    fn a_host_is_answered_as_marlin_answers() {
        let mut m = printer();
        assert_eq!(
            ask(&mut m, "M105"),
            "ok T:22.00 /0.00 B:22.00 /0.00 @:0 B@:0\n"
        );
        let about = ask(&mut m, "M115");
        assert!(about.starts_with("FIRMWARE_NAME:Marlin"), "{about}");
        assert!(about.contains("Cap:EMERGENCY_PARSER:1"));
        assert_eq!(ask(&mut m, "M999"), "echo:Unknown command: \"M999\"\nok\n");
        ask(&mut m, "G28");
        ask(&mut m, "G1 X10 Y20 F6000");
        assert!(ask(&mut m, "M114").starts_with("X:10.00 Y:20.00 Z:0.00 E:0.00 Count X:800 Y:1600"));
    }

    #[test]
    fn numbered_lines_are_checked() {
        let mut m = printer();
        let numbered = |n: i64, c: &str| {
            let text = format!("N{n} {c}");
            let sum = text.bytes().fold(0u8, |a, b| a ^ b);
            format!("{text}*{sum}")
        };
        ask(&mut m, &numbered(0, "M110 N0"));
        ask(&mut m, &numbered(1, "G28"));
        assert_eq!(
            ask(&mut m, "N2 G1 X5*1"),
            "Error:checksum mismatch, Last Line: 1\nResend: 2\nok\n"
        );
        assert!(ask(&mut m, &numbered(5, "G1 X5")).contains("Resend: 2"));
        assert!(ask(&mut m, "N2 G1 X5").contains("No Checksum"));
        assert_eq!(ask(&mut m, &numbered(2, "G1 X5")), "ok\n");
        assert_eq!(m.view()["resends"], 3);
        m.receive(format!("M110 N0\n{}\n", numbered(1, "M105")).as_bytes());
        m.tick(0.1);
        assert_eq!(m.last_line, 1, "counted as they arrive");
    }

    #[test]
    fn heating_takes_time_and_reports() {
        let mut m = Machine::new("p", "s");
        m.receive(b"M109 S60\n");
        m.tick(1.0);
        m.tick(1.0);
        let said = String::from_utf8(m.take_output()).unwrap();
        assert!(
            said.contains("T:29.00 /60.00") && said.contains("W:?"),
            "{said}"
        );
        assert!(!said.contains("ok"));
        for _ in 0..10 {
            m.tick(1.0);
        }
        assert!(String::from_utf8(m.take_output())
            .unwrap()
            .ends_with("ok\n"));
    }

    #[test]
    fn the_planner_holds_the_host_back() {
        let mut m = Machine::new("p", "s");
        // 22 one-second moves: 16 fit, and the 17th waits for the first to end.
        for i in 1..=22 {
            m.receive(format!("G1 X{} F600\n", i * 10 % 200).as_bytes());
        }
        m.tick(0.001);
        let oks = |m: &mut Machine| {
            String::from_utf8(m.take_output())
                .unwrap()
                .matches("ok")
                .count()
        };
        assert_eq!(oks(&mut m), PLANNER);
        m.tick(1.0);
        assert_eq!(oks(&mut m), 1);
    }

    #[test]
    fn a_file_prints_and_is_measured() {
        let mut m = printer();
        m.store("cube.gcode", CUBE.into()).unwrap();
        m.select("cube.gcode").unwrap();
        m.start().unwrap();
        assert!(m.start().is_err(), "one print at a time");
        assert!(m.remove("cube.gcode").is_err(), "it is being printed");
        let p = play(&mut m);
        assert_eq!(p.state, PrintState::Completed);
        assert_eq!((p.layers, p.progress), (2, Some(1.0)));
        assert_eq!((p.size_mm, p.size_of), (Some([20.0, 20.0, 0.4]), "model"));
        assert_eq!((p.filament_mm, p.hotend_c, p.bed_c), (11.0, 210.0, 60.0));
        assert_eq!(m.gcode(1).unwrap().as_slice(), CUBE.as_bytes());
        assert_eq!(m.laid(1).unwrap().beads().len(), 9);
        assert!(m.laid(1).unwrap().picture().is_some());
    }

    #[test]
    fn a_streamed_print_begins_and_ends_with_its_heat() {
        let mut m = printer();
        ask(&mut m, "M105");
        for line in CUBE.lines().filter(|l| !l.starts_with(';')) {
            ask(&mut m, line);
        }
        ask(&mut m, "M105");
        let prints = m.prints();
        assert_eq!(prints.len(), 1);
        let p = &prints[0];
        assert_eq!(
            (p.state, p.source),
            (PrintState::Completed, PrintSource::Host)
        );
        assert_eq!((p.layers, p.filament_mm), (2, 11.0));
        assert!((40.0..100.0).contains(&p.seconds), "{}", p.seconds);
        // Homing before the heat and parking after it are its G-code too.
        let gcode = String::from_utf8(m.gcode(1).unwrap().to_vec()).unwrap();
        assert!(gcode.starts_with("G28\nM140 S60"), "{gcode}");
        assert!(gcode.ends_with("G1 X0 Y200\nM84\n"), "{gcode}");
        assert_eq!(m.laid(1).unwrap().beads().len(), 9);
        for line in CUBE.lines().filter(|l| !l.starts_with(';')) {
            ask(&mut m, line);
        }
        assert_eq!(m.prints().len(), 2);
    }

    /// A long print, under way.
    fn printing(speed: &str) -> Machine {
        let mut m = printer();
        let mut gcode = String::from("M109 S200\nG91\n");
        for i in 0..500 {
            gcode += if i % 2 == 0 {
                "G1 X50 E1 F600\n"
            } else {
                "G1 X-50 E1\n"
            };
        }
        m.store("long.gcode", gcode.into_bytes()).unwrap();
        m.select("long.gcode").unwrap();
        m.start().unwrap();
        m.tick(0.1);
        assert!(m.temperatures()[0][0] > 199.0);
        set(&mut m, &[speed]);
        m.take_output();
        m
    }

    #[test]
    fn running_out_of_filament_pauses_until_there_is_some() {
        let mut m = printing("speed=1");
        set(&mut m, &["out-of-filament"]);
        assert_eq!(m.status(), "paused");
        let at = m.file_position();
        m.tick(5.0);
        assert_eq!(m.file_position(), at);
        let said = String::from_utf8(m.take_output()).unwrap();
        assert!(
            said.starts_with("//action:paused filament_runout 0\n"),
            "{said}"
        );
        set(&mut m, &["ready", "speed=1000"]);
        assert_eq!(m.take_output(), b"//action:resumed\n");
        assert_eq!(play(&mut m).state, PrintState::Completed);
    }

    #[test]
    fn a_jam_goes_unnoticed_and_lays_nothing() {
        let mut m = printing("speed=1");
        m.tick(5.0);
        set(&mut m, &["jam", "speed=1000"]);
        let p = play(&mut m);
        assert_eq!(p.state, PrintState::Completed);
        assert!(p.not_laid.jammed_mm > 400.0, "{p:?}");
        assert!((p.filament_mm + p.not_laid.jammed_mm - 500.0).abs() < 0.5);
        assert!(m.laid(1).unwrap().beads().len() < 100);
    }

    #[test]
    fn a_halt_loses_the_print_and_ready_restarts() {
        for how in ["thermal-runaway", "offline", "M112"] {
            let mut m = printing("speed=1");
            if how == "M112" {
                m.receive(b"M112\n");
            } else {
                set(&mut m, &[how]);
            }
            assert_eq!(m.prints()[0].state, PrintState::Failed, "{how}");
            assert_eq!(m.temperatures()[0][1], 0.0);
            let said = String::from_utf8(m.take_output()).unwrap();
            assert_eq!(said.contains("kill() called"), how != "offline", "{said}");
            m.receive(b"M105\n");
            m.tick(1.0);
            assert_eq!(m.take_output(), b"", "{how}: a halted printer is silent");
            assert!(m.start().is_err());
            set(&mut m, &["ready"]);
            assert!(m.take_output().starts_with(b"start\n"));
            assert!(ask(&mut m, "M105").starts_with("ok T:"));
        }
    }

    #[test]
    fn a_print_is_paused_resumed_and_cancelled_at_the_printer() {
        let mut m = printing("speed=1");
        set(&mut m, &["pause"]);
        assert_eq!(m.status(), "paused");
        set(&mut m, &["resume"]);
        assert_eq!(m.status(), "printing");
        set(&mut m, &["cancel"]);
        assert_eq!(m.status(), "idle");
        assert_eq!(m.prints()[0].state, PrintState::Canceled);
        assert!(m.act(PrintAction::Pause).is_err(), "nothing is printing");
    }

    #[test]
    fn a_streamed_print_that_is_cancelled_is_one_canceled_print() {
        let start = "M190 S60\nM109 S210\nM83\nG28\nG1 X10 Y10 Z0.2 F6000\nM73 P40\nG1 X30 E1\n";
        // By the host, as OctoPrint does.
        let mut m = printer();
        for line in start.lines().chain(["M84", "M104 S0", "M140 S0"]) {
            ask(&mut m, line);
        }
        assert_eq!(m.prints()[0].state, PrintState::Canceled);
        // At the printer: what the host had sent already is no print of its own.
        let mut m = printer();
        start.lines().for_each(|l| drop(ask(&mut m, l)));
        set(&mut m, &["cancel"]);
        assert_eq!(m.take_output(), b"//action:cancel\n");
        for line in ["G1 X50 E1", "G1 X60 E1", "M84", "M104 S0", "M140 S0"] {
            ask(&mut m, line);
        }
        let prints = m.prints();
        assert_eq!((prints.len(), prints[0].state), (1, PrintState::Canceled));
    }

    #[test]
    fn a_filament_change_waits_for_a_person() {
        let mut m = printer();
        m.receive(b"M600\n");
        m.tick(0.1);
        assert_eq!(m.view()["waiting_for_person"], true);
        assert!(!String::from_utf8(m.take_output()).unwrap().contains("ok"));
        m.receive(b"M108\n");
        m.tick(0.1);
        assert_eq!(m.take_output(), b"ok\nok\n", "M600's and M108's");
    }

    #[test]
    fn cold_filament_does_not_move() {
        let mut m = printer();
        assert!(ask(&mut m, "G1 X50 E5 F600").contains("cold extrusion prevented"));
        m.store(
            "cold.gcode",
            b"G92 E0\nG1 X10 E5 F600\nG1 X90 E5\n".to_vec(),
        )
        .unwrap();
        m.select("cold.gcode").unwrap();
        m.start().unwrap();
        let p = play(&mut m);
        assert_eq!((p.filament_mm, p.not_laid.cold_mm), (0.0, 5.0));
        assert_eq!(m.laid(1).unwrap().beads(), []);
    }

    #[test]
    fn the_sd_card_is_written_listed_and_printed_over_serial() {
        let mut m = printer();
        ask(&mut m, "M28 CUBE.GCO");
        for line in ["G28", "M112", "G1 X10 F600"] {
            assert_eq!(ask(&mut m, line), "ok\n", "M112 in a file is the file's");
        }
        assert!(ask(&mut m, "M29").starts_with("Done saving file."));
        assert!(ask(&mut m, "M20").contains("CUBE.GCO 21\n"));
        assert!(ask(&mut m, "M23 /nope.gco").contains("open failed"));
        assert!(ask(&mut m, "M23 CUBE.GCO").contains("File selected"));
        ask(&mut m, "M30 CUBE.GCO");
        assert!(!ask(&mut m, "M20").contains("CUBE"));
    }

    #[test]
    fn limits_hold() {
        let mut m = printer();
        m.receive(&vec![b'x'; 1 << 20]);
        assert!(m.line.len() <= MAX_LINE);
        m.receive(b"\n");
        for _ in 0..10 {
            m.tick(0.1);
        }
        assert!(card_name("../etc/passwd").is_none());
        assert_eq!(card_name("/a b.gcode").as_deref(), Some("a b.gcode"));
        assert_eq!(uuid("AH1").len(), 36);
        assert_ne!(uuid("AH1"), uuid("AH2"));
    }
}
