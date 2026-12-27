//! G-code as a filament 3D printer reads it: one command a line, the motion the commands ask
//! for, and what that motion leaves on the bed.
//!
//! The dialect is Marlin's (marlinfw.org/docs/gcode), which slicers call "Marlin" and most
//! printers and hosts speak. [`Toolhead`] is the kinematics alone, with no clock and no heat, so
//! the printer runs it as it prints, and [`trace`] runs it again over a finished print's
//! G-code to draw what was printed.

use std::collections::BTreeSet;
use std::f64::consts::{PI, TAU};

/// A line's command and its words: `G1 X10 E.5` is G, 1, and X and E. Words may touch
/// (`G1X10`), and are in any order.
#[derive(Debug, Clone, PartialEq)]
pub struct Command<'a> {
    /// `G`, `M` or `T`.
    pub letter: char,
    pub code: u32,
    words: Vec<(char, Option<f64>)>,
    /// Everything after the code, for the commands that take text (M117, M23, M28).
    pub text: &'a str,
}

impl<'a> Command<'a> {
    /// The command on `line`, or none on a blank line, a comment or what is not a command.
    pub fn parse(line: &'a str) -> Option<Command<'a>> {
        let line = line.split(';').next().unwrap_or("").trim();
        let letter = line.chars().next()?.to_ascii_uppercase();
        if !matches!(letter, 'G' | 'M' | 'T') {
            return None;
        }
        let rest = &line[1..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let code = rest[..digits].parse().ok()?;
        let text = rest[digits..].trim();
        Some(Command {
            letter,
            code,
            words: words(text),
            text,
        })
    }

    pub fn is(&self, letter: char, code: u32) -> bool {
        self.letter == letter && self.code == code
    }

    /// The number after `letter`, if it is there and has one.
    pub fn number(&self, letter: char) -> Option<f64> {
        self.words
            .iter()
            .find(|(l, _)| *l == letter)
            .and_then(|(_, v)| *v)
    }

    pub fn has(&self, letter: char) -> bool {
        self.words.iter().any(|(l, _)| *l == letter)
    }
}

fn words(text: &str) -> Vec<(char, Option<f64>)> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(|c: char| c.is_ascii_alphabetic()) {
        let letter = rest[at..]
            .chars()
            .next()
            .unwrap_or(' ')
            .to_ascii_uppercase();
        rest = rest[at + 1..].trim_start();
        let end = rest
            .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+')))
            .unwrap_or(rest.len());
        // A number too long to be finite is as wrong as one that does not parse.
        let value = rest[..end].parse::<f64>().ok().filter(|v| v.is_finite());
        out.push((letter, value));
        rest = &rest[end..];
    }
    out
}

/// Fastest each axis goes, mm/s: a move asked to go faster goes this fast (Marlin's
/// DEFAULT_MAX_FEEDRATE, for a current printer).
const MAX_FEED: [f64; 3] = [500.0, 500.0, 15.0];
const MAX_FEED_E: f64 = 60.0;
/// An arc is followed in chords of about this length, mm (Marlin's MIN_ARC_SEGMENT_MM to
/// MAX_ARC_SEGMENT_MM).
const CHORD: f64 = 1.0;
/// The most chords one arc makes.
const MAX_CHORDS: f64 = 10_000.0;

/// What a move did.
#[derive(Debug, Clone, PartialEq)]
pub struct Move {
    /// Where the nozzle went, from where it was, in mm.
    pub path: Vec<[f64; 3]>,
    /// Filament pushed (or, below 0, pulled back), mm.
    pub filament: f64,
    /// How long it takes: distance over feed rate. Acceleration is not modelled.
    pub seconds: f64,
    /// Part of it was outside the volume, and the printer's software endstops cut it short.
    pub clipped: bool,
}

impl Move {
    /// Whether it lays filament down: pushes while travelling.
    pub fn lays(&self) -> bool {
        self.filament > 0.0 && self.travel() > 0.0
    }

    fn travel(&self) -> f64 {
        length(&self.path)
    }
}

fn length(path: &[[f64; 3]]) -> f64 {
    path.windows(2).map(|w| distance(w[0], w[1])).sum()
}

fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    (0..3).map(|i| (b[i] - a[i]).powi(2)).sum::<f64>().sqrt()
}

/// Where the nozzle is and how the next coordinates are to be read.
#[derive(Debug, Clone, PartialEq)]
pub struct Toolhead {
    /// The nozzle, in mm from the bed's front left corner.
    pub at: [f64; 3],
    /// The extruder's position, as M114 reports it.
    pub e: f64,
    /// What G92 moved the origin by.
    offset: [f64; 3],
    relative: bool,
    e_relative: bool,
    /// 1, or 25.4 under G20.
    unit: f64,
    /// Feed rate, mm/s.
    feed: f64,
    /// M220 and M221, as factors.
    pub feed_factor: f64,
    pub flow_factor: f64,
    pub volume: [f64; 3],
}

impl Toolhead {
    pub fn new(volume: [f64; 3]) -> Toolhead {
        Toolhead {
            at: [0.0; 3],
            e: 0.0,
            offset: [0.0; 3],
            relative: false,
            e_relative: false,
            unit: 1.0,
            // Marlin starts at 1500 mm/min.
            feed: 25.0,
            feed_factor: 1.0,
            flow_factor: 1.0,
            volume,
        }
    }

    /// The position as the G-code's own coordinates, G92 included.
    pub fn logical(&self) -> [f64; 3] {
        std::array::from_fn(|i| self.at[i] - self.offset[i])
    }

    /// Take a command that moves or says how to read moves; the others change nothing. The
    /// move, if it made one.
    pub fn apply(&mut self, c: &Command) -> Option<Move> {
        match (c.letter, c.code) {
            ('G', 0..=3) => return self.go(c),
            ('G', 20) => self.unit = 25.4,
            ('G', 21) => self.unit = 1.0,
            ('G', 28) => return Some(self.home(c)),
            ('G', 90) => (self.relative, self.e_relative) = (false, false),
            ('G', 91) => (self.relative, self.e_relative) = (true, true),
            ('G', 92) => self.set(c),
            ('M', 82) => self.e_relative = false,
            ('M', 83) => self.e_relative = true,
            ('M', 220) => factor(&mut self.feed_factor, c),
            ('M', 221) => factor(&mut self.flow_factor, c),
            _ => {}
        }
        None
    }

    /// G92: the nozzle stays, and its coordinates become these. With none given, all are 0.
    fn set(&mut self, c: &Command) {
        let bare = !['X', 'Y', 'Z', 'E'].iter().any(|l| c.has(*l));
        for (i, letter) in ['X', 'Y', 'Z'].into_iter().enumerate() {
            if let Some(v) = c.number(letter).or(bare.then_some(0.0)) {
                self.offset[i] = self.at[i] - v * self.unit;
            }
        }
        if let Some(v) = c.number('E').or(bare.then_some(0.0)) {
            self.e = v * self.unit;
        }
    }

    /// G28: the axes named, or all, go to 0 and forget their G92.
    fn home(&mut self, c: &Command) -> Move {
        let all = !['X', 'Y', 'Z'].iter().any(|l| c.has(*l));
        let from = self.at;
        for (i, letter) in ['X', 'Y', 'Z'].into_iter().enumerate() {
            if all || c.has(letter) {
                self.at[i] = 0.0;
                self.offset[i] = 0.0;
            }
        }
        // Homing feed rates: 50 mm/s across, 4 mm/s up and down, and two seconds of bumps.
        let across = distance([from[0], from[1], 0.0], [self.at[0], self.at[1], 0.0]);
        Move {
            path: vec![from, self.at],
            filament: 0.0,
            seconds: across / 50.0 + (from[2] - self.at[2]).abs() / 4.0 + 2.0,
            clipped: false,
        }
    }

    /// G0 to G3.
    fn go(&mut self, c: &Command) -> Option<Move> {
        if let Some(f) = c.number('F').filter(|f| *f > 0.0) {
            self.feed = f * self.unit / 60.0;
        }
        let from = self.at;
        let mut to = from;
        let mut clipped = false;
        for (i, letter) in ['X', 'Y', 'Z'].into_iter().enumerate() {
            let Some(v) = c.number(letter) else { continue };
            let v = v * self.unit;
            let asked = if self.relative {
                from[i] + v
            } else {
                v + self.offset[i]
            };
            to[i] = asked.clamp(0.0, self.volume[i]);
            // A hair outside is the slicer's rounding, not a model that does not fit.
            clipped |= (asked - to[i]).abs() > 0.01;
        }
        let filament = match c.number('E') {
            None => 0.0,
            Some(v) => {
                let v = v * self.unit;
                let push = if self.e_relative { v } else { v - self.e };
                self.e += push;
                push * self.flow_factor
            }
        };
        let path = match c.code {
            2 | 3 => self.arc(from, to, c).unwrap_or_else(|| vec![from, to]),
            _ => vec![from, to],
        };
        self.at = to;
        let travel = length(&path);
        if travel == 0.0 && filament == 0.0 {
            return None;
        }
        let feed = (self.feed * self.feed_factor).max(0.01);
        let along = if travel > 0.0 { travel } else { filament.abs() };
        // The slowest axis sets the pace, as Marlin scales a move to its limits.
        let seconds = (0..3)
            .map(|i| (to[i] - from[i]).abs() / MAX_FEED[i])
            .chain([along / feed, filament.abs() / MAX_FEED_E])
            .fold(0.0, f64::max);
        Some(Move {
            path,
            filament,
            seconds,
            clipped,
        })
    }

    /// The chords of an arc in the XY plane: clockwise for G2, about a centre I and J away
    /// from the start, or of radius R.
    fn arc(&self, from: [f64; 3], to: [f64; 3], c: &Command) -> Option<Vec<[f64; 3]>> {
        let clockwise = c.code == 2;
        let (i, j) = match c.number('R') {
            Some(r) => {
                // The centre is on the perpendicular through the chord's middle; the sign of R
                // picks the short way round or the long one.
                let r = r * self.unit;
                let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
                let d = dx.hypot(dy);
                if d == 0.0 || r == 0.0 {
                    return None;
                }
                let h = (r * r - d * d / 4.0).max(0.0).sqrt();
                let side = if clockwise == (r > 0.0) { 1.0 } else { -1.0 };
                (dx / 2.0 + side * h * dy / d, dy / 2.0 - side * h * dx / d)
            }
            None => (
                c.number('I').unwrap_or(0.0) * self.unit,
                c.number('J').unwrap_or(0.0) * self.unit,
            ),
        };
        let radius = i.hypot(j);
        if radius < 1e-6 {
            return None;
        }
        let centre = [from[0] + i, from[1] + j];
        let start = (-j).atan2(-i);
        let end = (to[1] - centre[1]).atan2(to[0] - centre[0]);
        let mut sweep = (end - start).rem_euclid(TAU);
        if clockwise {
            sweep -= TAU;
        }
        // Back where it started is a whole circle.
        if sweep.abs() < 1e-9 || (TAU - sweep.abs()) < 1e-9 {
            sweep = if clockwise { -TAU } else { TAU };
        }
        let n = (radius * sweep.abs() / CHORD).ceil().clamp(1.0, MAX_CHORDS) as usize;
        let mut path = vec![from];
        for k in 1..n {
            let t = k as f64 / n as f64;
            let angle = start + sweep * t;
            path.push([
                (centre[0] + radius * angle.cos()).clamp(0.0, self.volume[0]),
                (centre[1] + radius * angle.sin()).clamp(0.0, self.volume[1]),
                from[2] + (to[2] - from[2]) * t,
            ]);
        }
        path.push(to);
        Some(path)
    }
}

fn factor(slot: &mut f64, c: &Command) {
    if let Some(percent) = c.number('S').filter(|p| *p > 0.0) {
        // Marlin's limits, 10% to 999%.
        *slot = percent.clamp(10.0, 999.0) / 100.0;
    }
}

/// What a slicer's comments say about the lines after them. They are comments, so a print
/// streamed over serial has lost them, and then only the motion itself is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Remark {
    /// `;LAYER_CHANGE` (PrusaSlicer, OrcaSlicer), `; CHANGE_LAYER` (Bambu Studio), `;LAYER:n`
    /// (Cura).
    Layer,
    /// `;TYPE:...` (PrusaSlicer, OrcaSlicer, Cura) or `; FEATURE: ...` (Bambu Studio): whether
    /// what follows is the model itself.
    Feature { model: bool },
}

impl Remark {
    fn of(line: &str) -> Option<Remark> {
        let (_, comment) = line.split_once(';')?;
        let comment = comment.trim();
        if comment == "LAYER_CHANGE" || comment == "CHANGE_LAYER" || comment.starts_with("LAYER:") {
            return Some(Remark::Layer);
        }
        let kind = comment
            .strip_prefix("TYPE:")
            .or_else(|| comment.strip_prefix("FEATURE:"))?
            .to_ascii_lowercase();
        let beside = [
            "skirt", "brim", "support", "custom", "prime", "wipe", "purge",
        ];
        Some(Remark::Feature {
            model: !beside.iter().any(|b| kind.contains(b)),
        })
    }
}

/// The box some extrusion fills.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Extent {
    min: [f64; 3],
    max: [f64; 3],
}

impl Extent {
    fn grow(slot: &mut Option<Extent>, p: [f64; 3]) {
        let b = slot.get_or_insert(Extent { min: p, max: p });
        for (i, v) in p.into_iter().enumerate() {
            b.min[i] = b.min[i].min(v);
            b.max[i] = b.max[i].max(v);
        }
    }
}

/// What a print has put down so far, counted as it goes.
#[derive(Debug, Clone, Default)]
pub struct Tally {
    remarked_layers: u32,
    /// Heights filament was laid at, in micrometres.
    heights: BTreeSet<i64>,
    /// Whether the lines now are the model's; none until a comment says.
    in_model: Option<bool>,
    model: Option<Extent>,
    all: Option<Extent>,
    /// Filament pulled back and not yet pushed again, mm.
    retracted: f64,
    /// Filament used, mm.
    pub filament: f64,
}

impl Tally {
    /// Take note of a line's comment, before its command.
    pub fn remark(&mut self, line: &str) {
        match Remark::of(line) {
            Some(Remark::Layer) => self.remarked_layers += 1,
            Some(Remark::Feature { model }) => self.in_model = Some(model),
            None => {}
        }
    }

    /// Count a move whose filament went through the nozzle.
    pub fn count(&mut self, m: &Move) {
        // Pushing back what was pulled is not use.
        let push = m.filament - self.retracted;
        self.retracted = (-push).max(0.0);
        self.filament += push.max(0.0);
        if !m.lays() {
            return;
        }
        for p in &m.path {
            Extent::grow(&mut self.all, *p);
            if self.in_model == Some(true) {
                Extent::grow(&mut self.model, *p);
            }
        }
        if let Some(p) = m.path.last() {
            self.heights.insert((p[2] * 1000.0).round() as i64);
        }
    }

    /// Layers begun, by the slicer's comments, or else heights filament was laid at.
    pub fn layers(&self) -> u32 {
        if self.remarked_layers > 0 {
            self.remarked_layers
        } else {
            self.heights.len() as u32
        }
    }

    /// The size of what was laid, to the middle of its outermost lines, and its height from the
    /// bed: the model alone where the slicer's comments tell it from skirts and supports.
    pub fn size(&self) -> Option<[f64; 3]> {
        let b = self.model.or(self.all)?;
        Some([b.max[0] - b.min[0], b.max[1] - b.min[1], b.max[2]])
    }

    /// Whether [`Tally::size`] is the model's alone.
    pub fn knows_model(&self) -> bool {
        self.model.is_some()
    }
}

/// A line of filament on the bed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bead {
    pub from: [f32; 3],
    pub to: [f32; 3],
    /// Part of the model, as far as is known, rather than its skirt or support.
    pub model: bool,
}

/// The most beads [`trace`] returns: past this a picture gains nothing.
const MAX_BEADS: usize = 4_000_000;

/// The filament the first `lines` lines of `gcode` laid, starting from `head`, leaving out
/// the lines in `missed` (first and last), which pushed none.
pub fn trace(gcode: &[u8], mut head: Toolhead, lines: u32, missed: &[[u32; 2]]) -> Vec<Bead> {
    let mut beads = Vec::new();
    let mut in_model = true;
    let mut missed = missed.iter().peekable();
    for (n, line) in gcode
        .split(|b| *b == b'\n')
        .take(lines as usize)
        .enumerate()
    {
        let n = n as u32;
        let line = String::from_utf8_lossy(line);
        if let Some(Remark::Feature { model }) = Remark::of(&line) {
            in_model = model;
        }
        let Some(m) = Command::parse(&line).and_then(|c| head.apply(&c)) else {
            continue;
        };
        while missed.next_if(|m| m[1] < n).is_some() {}
        if !m.lays() || missed.peek().is_some_and(|m| m[0] <= n) {
            continue;
        }
        let to_f32 = |p: [f64; 3]| p.map(|v| v as f32);
        beads.extend(m.path.windows(2).map(|w| Bead {
            from: to_f32(w[0]),
            to: to_f32(w[1]),
            model: in_model,
        }));
        if beads.len() >= MAX_BEADS {
            break;
        }
    }
    beads
}

/// A picture, 8-bit RGB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

/// The side of each of the picture's two views, pixels.
const VIEW: usize = 800;
const MARGIN: f64 = 40.0;
const PAPER: [u8; 3] = [0xF6, 0xF5, 0xF1];
const GRID: [u8; 3] = [0xDD, 0xDB, 0xD3];
/// About how wide a line of filament is, mm, from the usual 0.4 mm nozzle.
const BEAD_WIDTH: f64 = 0.45;

impl Picture {
    fn dot(&mut self, view: usize, x: f64, y: f64, radius: i64, colour: [u8; 3]) {
        let (cx, cy) = (x.round() as i64, y.round() as i64);
        let side = VIEW as i64;
        for py in (cy - radius).max(0)..=(cy + radius).min(side - 1) {
            for px in (cx - radius).max(0)..=(cx + radius).min(side - 1) {
                let at = (py as usize * self.width as usize + view * VIEW + px as usize) * 3;
                self.rgb[at..at + 3].copy_from_slice(&colour);
            }
        }
    }

    fn line(&mut self, view: usize, a: [f64; 2], b: [f64; 2], radius: i64, colour: [u8; 3]) {
        let steps = (b[0] - a[0]).abs().max((b[1] - a[1]).abs()).ceil().max(1.0);
        for s in 0..=steps as usize {
            let t = s as f64 / steps;
            self.dot(
                view,
                a[0] + (b[0] - a[0]) * t,
                a[1] + (b[1] - a[1]) * t,
                radius,
                colour,
            );
        }
    }
}

/// Draw `beads` twice, side by side: from the front left and above, as large as fits, and
/// straight down on the whole bed, its front edge at the bottom. None when nothing was laid.
///
/// The beads are drawn in the order they were printed. A printer works upwards, and from this
/// angle whatever covers a bead is nearer or higher, so later beads belong on top.
pub fn picture(beads: &[Bead], volume: [f64; 3]) -> Option<Picture> {
    // Isometric: x to the right and back, y to the left and back, z up; screen y grows down.
    let iso = |p: [f32; 3]| {
        let [x, y, z] = p.map(f64::from);
        [(x - y) * (PI / 6.0).cos(), -(z + (x + y) * 0.5)]
    };
    let mut around: Option<Extent> = None;
    for b in beads {
        for p in [iso(b.from), iso(b.to)] {
            Extent::grow(&mut around, [p[0], p[1], 0.0]);
        }
    }
    let around = around?;
    let room = VIEW as f64 - 2.0 * MARGIN;
    let span: [f64; 2] = std::array::from_fn(|i| (around.max[i] - around.min[i]).max(1.0));
    let near = room / span[0].max(span[1]);
    let far = room / volume[0].max(volume[1]);
    let place = |p: [f64; 2]| {
        std::array::from_fn(|i| {
            (p[i] - around.min[i]) * near + (VIEW as f64 - span[i] * near) / 2.0
        })
    };
    let above = |p: [f32; 3]| {
        [
            MARGIN + f64::from(p[0]) * far,
            VIEW as f64 - MARGIN - f64::from(p[1]) * far,
        ]
    };
    let mut pic = Picture {
        width: 2 * VIEW as u32,
        height: VIEW as u32,
        rgb: PAPER.repeat(2 * VIEW * VIEW),
    };
    // The bed: a line each 20 mm, and its edges.
    let (w, d) = (volume[0] as f32, volume[1] as f32);
    let rules = |end: f32| {
        (0..=(end / 20.0) as u32)
            .map(|n| n as f32 * 20.0)
            .chain([end])
    };
    for x in rules(w) {
        pic.line(1, above([x, 0.0, 0.0]), above([x, d, 0.0]), 0, GRID);
    }
    for y in rules(d) {
        pic.line(1, above([0.0, y, 0.0]), above([w, y, 0.0]), 0, GRID);
    }
    let top = beads
        .iter()
        .map(|b| b.to[2].max(b.from[2]))
        .fold(0.1, f32::max);
    let radius = |scale: f64| ((BEAD_WIDTH * scale / 2.0) as i64).clamp(0, 8);
    for b in beads {
        let (dx, dy) = (b.to[0] - b.from[0], b.to[1] - b.from[1]);
        // Lit from the left, so faces that point different ways differ.
        let light = 0.72 + 0.28 * (f64::from(dy).atan2(f64::from(dx)) * 2.0 - 0.6).cos().abs();
        let up = f64::from(b.to[2] / top);
        let (low, high) = if b.model {
            ([0x1F, 0x4E, 0x8C], [0xF0, 0x8A, 0x3C])
        } else {
            ([0x8A, 0x8A, 0x86], [0xB4, 0xB4, 0xAE])
        };
        let colour = std::array::from_fn(|i| {
            ((f64::from(low[i]) * (1.0 - up) + f64::from(high[i]) * up) * light) as u8
        });
        pic.line(
            0,
            place(iso(b.from)),
            place(iso(b.to)),
            radius(near),
            colour,
        );
        pic.line(1, above(b.from), above(b.to), radius(far), colour);
    }
    Some(pic)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VOLUME: [f64; 3] = [220.0, 220.0, 250.0];

    fn run(motion: &mut Toolhead, line: &str) -> Option<Move> {
        motion.apply(&Command::parse(line).unwrap())
    }

    #[test]
    fn commands_parse_as_marlin_reads_them() {
        let c = Command::parse("g1X10.5 Y-2E.4 F1800 ; a comment X99").unwrap();
        assert!(c.is('G', 1));
        assert_eq!(c.number('X'), Some(10.5));
        assert_eq!(c.number('Y'), Some(-2.0));
        assert_eq!(c.number('E'), Some(0.4));
        assert_eq!(c.number('Z'), None);
        let c = Command::parse("M117 Printing 50%").unwrap();
        assert_eq!(c.text, "Printing 50%");
        let c = Command::parse("G28 X Y").unwrap();
        assert!(c.has('X') && c.has('Y') && !c.has('Z'));
        for nothing in ["", "  ", "; only a comment", "hello", "G", "é1"] {
            assert_eq!(Command::parse(nothing), None, "{nothing:?}");
        }
        let huge = format!("G1 X{}", "9".repeat(400));
        assert_eq!(Command::parse(&huge).unwrap().number('X'), None);
    }

    #[test]
    fn modes_offsets_and_units() {
        let mut m = Toolhead::new(VOLUME);
        run(&mut m, "G1 X10 Y20 Z5 E1 F600").unwrap();
        run(&mut m, "G91");
        let step = run(&mut m, "G1 X5 E1").unwrap();
        assert_eq!((m.at, m.e), ([15.0, 20.0, 5.0], 2.0));
        assert!((step.seconds - 0.5).abs() < 1e-9, "5 mm at 10 mm/s");
        run(&mut m, "G90");
        run(&mut m, "G92 X0 E0");
        run(&mut m, "G1 X1 E3");
        assert_eq!((m.at[0], m.logical()[0], m.e), (16.0, 1.0, 3.0));
        run(&mut m, "G20");
        run(&mut m, "G1 Y1");
        assert_eq!(m.at[1], 25.4);
        run(&mut m, "G28 X");
        assert_eq!((m.at[0], m.logical()[0], m.at[1]), (0.0, 0.0, 25.4));
        assert_eq!(run(&mut m, "G1 F100"), None, "a feed rate alone is no move");
    }

    #[test]
    fn the_volume_is_kept() {
        let mut m = Toolhead::new(VOLUME);
        let out = run(&mut m, "G1 X500 Y10").unwrap();
        assert!(out.clipped);
        assert_eq!(m.at, [220.0, 10.0, 0.0]);
        assert!(!run(&mut m, "G1 X220.004").is_some_and(|m| m.clipped));
    }

    #[test]
    fn arcs_go_round_their_centre() {
        // A quarter turn anticlockwise about (50, 50), radius 10.
        let mut m = Toolhead::new(VOLUME);
        run(&mut m, "G1 X60 Y50");
        let arc = run(&mut m, "G3 X50 Y60 I-10 J0 E1").unwrap();
        let along = length(&arc.path);
        assert!((along - 10.0 * PI / 2.0).abs() < 0.02, "{along}");
        for p in &arc.path {
            assert!(((p[0] - 50.0).hypot(p[1] - 50.0) - 10.0).abs() < 1e-6);
        }
        // The same by radius, and clockwise the long way round.
        let mut m = Toolhead::new(VOLUME);
        run(&mut m, "G1 X60 Y50");
        let by_radius = run(&mut m, "G3 X50 Y60 R10").unwrap();
        assert!((length(&by_radius.path) - along).abs() < 1e-6);
        let mut m = Toolhead::new(VOLUME);
        run(&mut m, "G1 X60 Y50");
        let long = run(&mut m, "G2 X50 Y60 I-10 J0").unwrap();
        assert!((length(&long.path) - 10.0 * PI * 1.5).abs() < 0.05);
        // A whole circle ends where it starts.
        let circle = run(&mut m, "G2 X50 Y60 I0 J-10").unwrap();
        assert!((length(&circle.path) - 20.0 * PI).abs() < 0.05);
    }

    fn tally(gcode: &str) -> Tally {
        let mut t = Tally::default();
        let mut m = Toolhead::new(VOLUME);
        for line in gcode.lines() {
            t.remark(line);
            if let Some(mv) = Command::parse(line).and_then(|c| m.apply(&c)) {
                t.count(&mv);
            }
        }
        t
    }

    #[test]
    fn a_tally_counts_layers_size_and_filament() {
        let square =
            "G1 X10 Y10 Z0.2\nG91\nG1 X20 E1\nG1 Y20 E1\nG1 E-0.8\nG1 X-20\nG1 E0.8\nG1 Y-20 E1\n";
        let t = tally(square);
        assert_eq!(t.layers(), 1);
        assert_eq!(t.size(), Some([20.0, 20.0, 0.2]));
        assert!(!t.knows_model());
        assert!((t.filament - 3.0).abs() < 1e-9, "retraction is not use");
    }

    #[test]
    fn slicer_comments_tell_the_model_from_its_skirt() {
        for (skirt, wall, layer) in [
            (
                ";TYPE:Skirt/Brim",
                ";TYPE:External perimeter",
                ";LAYER_CHANGE",
            ),
            (";TYPE:SKIRT", ";TYPE:WALL-OUTER", ";LAYER:0"),
            ("; FEATURE: Brim", "; FEATURE: Outer wall", "; CHANGE_LAYER"),
        ] {
            let t = tally(&format!(
                "G1 X1 Y1 Z0.3\nG1 X1 Y200 E9\n{layer}\nG1 Z0.2\n{skirt}\nG1 X5 Y5\nG1 X60 Y60 E12\n{wall}\nG1 X10 Y10\nG1 X30 Y40 E13\n"
            ));
            assert_eq!(t.layers(), 1, "{layer}");
            assert_eq!(t.size(), Some([20.0, 30.0, 0.2]), "{wall}");
            assert!(t.knows_model());
        }
    }

    #[test]
    fn a_trace_leaves_out_what_was_missed_and_not_reached() {
        let gcode = b"G91\nG1 X1 E1\nG1 X1 E1\nG1 X1 E1\nG1 X1\nG1 X1 E1\n";
        let all = trace(gcode, Toolhead::new(VOLUME), 99, &[]);
        assert_eq!(all.len(), 4);
        assert_eq!(trace(gcode, Toolhead::new(VOLUME), 3, &[]).len(), 2);
        let some = trace(gcode, Toolhead::new(VOLUME), 99, &[[2, 3]]);
        assert_eq!(some.len(), 2);
        assert_eq!(some[1].from[0], 4.0);
        let pic = picture(&all, VOLUME).unwrap();
        assert_eq!(pic.rgb.len(), (pic.width * pic.height * 3) as usize);
        assert_eq!(picture(&[], VOLUME), None);
    }
}
