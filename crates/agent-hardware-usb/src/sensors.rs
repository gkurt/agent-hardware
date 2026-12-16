//! A HID sensor hub (HID Usage Tables, Sensors page 0x20): an accelerometer, a gyroscope, a
//! magnetometer, an ambient light sensor and a device orientation behind one HID interface. Windows binds its
//! in-box sensor class driver (Windows.Devices.Sensors); Linux binds `hid-sensor-hub`, whose
//! `hid-sensor-*` drivers make each sensor an IIO device (what iio-sensor-proxy reads).
//!
//! The descriptor follows Microsoft's layout for several sensors in one device: a top-level
//! Sensor Collection holding one physical collection per sensor, each with its own report ID
//! for a feature report (its properties) and an input report (its state, an event, its data).
//! Linux finds a sensor's fields by that physical collection and its properties by the
//! logical collection around each named array (hid-sensor-hub.c,
//! sensor_hub_input_get_attribute_info), so the nesting matters as much as the bytes.
//!
//! Windows drops a sensor that lacks a field it requires, and what it requires comes from
//! Microsoft's "HID Sensors Usages" paper: a Compass 3D must report Heading Compensated
//! Magnetic North and should report Magnetometer Accuracy, and a per-field property must sit
//! on a usage the paper lists for that sensor (Magnetic Flux for the compass; Illuminance,
//! relative, for the light sensor, as in its sample ALS). Windows makes the compass a raw
//! Compass 3D sensor; WinRT's Magnetometer and Compass read other sensor types
//! (Magnetometer 3D, and the aggregated Device Orientation, HID 0x8A), so they do not see it.
//!
//! The device orientation is that aggregated sensor, what a tablet's sensor hub computes from
//! its own accelerometer and magnetometer: here it is computed from the accelerometer and
//! magnetometer readings the agent set, so the two always agree, and WinRT's Compass and
//! OrientationSensor read it.

use crate::descriptors::Identity;
use crate::hid_reports::{
    HidShell, Items, ReportKind, ReportRequest, APPLICATION, DATA_ARRAY, DATA_VAR, LOGICAL,
    PHYSICAL,
};
use crate::server::{ControlReply, Function, Setup};
use agent_hardware_core::{Readings, Sensor, G};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;
use web_time::{Duration, Instant};

const PAGE_SENSOR: u16 = 0x20;
const SENSOR_COLLECTION: u16 = 0x01;

// Properties (HUT, Sensors page, 0x0300 block) and their named-array selectors.
const PROP_MIN_REPORT_INTERVAL: u16 = 0x0304;
const PROP_CONNECTION_TYPE: u16 = 0x0309;
const CONNECTION_TYPES: [u16; 3] = [0x0830, 0x0831, 0x0832]; // integrated, attached, external
const PROP_REPORT_INTERVAL: u16 = 0x030E;
const PROP_REPORTING_STATE: u16 = 0x0316;
/// No events, all events, threshold events, and the same three with wake.
const REPORTING_STATES: [u16; 6] = [0x0840, 0x0841, 0x0842, 0x0843, 0x0844, 0x0845];
const PROP_POWER_STATE: u16 = 0x0319;
/// Undefined, D0 full power, D1 low power, D2 standby with wake, D3 sleep with wake, D4 off.
const POWER_STATES: [u16; 6] = [0x0850, 0x0851, 0x0852, 0x0853, 0x0854, 0x0855];
const SENSOR_STATE: u16 = 0x0201;
/// Undefined, ready, not available, no data, initializing, access denied, error.
const SENSOR_STATES: [u16; 7] = [0x0800, 0x0801, 0x0802, 0x0803, 0x0804, 0x0805, 0x0806];
const SENSOR_EVENT: u16 = 0x0202;
/// Unknown, state changed, property changed, data updated, poll response, change sensitivity.
const SENSOR_EVENTS: [u16; 6] = [0x0810, 0x0811, 0x0812, 0x0813, 0x0814, 0x0815];
/// A data field's usage with these modifiers names its change sensitivity: absolute, or
/// relative in percent of the value.
const MOD_CHANGE_SENSITIVITY_ABS: u16 = 0x1000;
const MOD_CHANGE_SENSITIVITY_REL_PCT: u16 = 0xE000;

/// Heading Compensated Magnetic North, degrees clockwise from magnetic north.
const COMPASS_HEADING: u16 = 0x0475;
/// The device orientation's one data field: a quaternion, four 16-bit values in the order x,
/// y, z, w ("HID Sensors Usages", Quaternion and the sample Device Orientation report).
const QUATERNION: u16 = 0x0483;
const MAGNETOMETER_ACCURACY: u16 = 0x0488;
/// Low, medium, high.
const ACCURACIES: [u16; 3] = [0x08E0, 0x08E1, 0x08E2];
const ACCURACY_HIGH: u8 = 3;

/// Named arrays count from 1. Linux writes a state as its selector's index plus 1 whatever
/// the descriptor says (hid-sensor-attributes.c sets logical_minimum = 1 for the power and
/// reporting states), so the descriptor says 1 too and both readings agree. The values
/// below are those indices plus 1.
const REPORTING_NONE: u8 = 1;
const REPORTING_ALL: u8 = 2;
const REPORTING_ALL_WAKE: u8 = 5;
const POWER_D0: u8 = 2;
const STATE_READY: u8 = 2;
const EVENT_DATA_UPDATED: u8 = 4;
const EVENT_POLL_RESPONSE: u8 = 5;

/// The fastest a sensor reports, and the interval it starts with.
const MIN_INTERVAL_MS: u32 = 10;
const DEFAULT_INTERVAL_MS: u32 = 100;

/// Where a sensor's values come from.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Source {
    /// A reading the agent sets.
    Reading(Sensor),
    /// The device's attitude, from the accelerometer and magnetometer readings.
    Orientation,
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Source::Reading(sensor) => sensor.name(),
            Source::Orientation => "orientation",
        }
    }
}

/// One sensor's place in the descriptor and how its readings become report fields.
struct Kind {
    source: Source,
    usage: u16,
    /// The usage of its change sensitivity property: a data usage with a modifier.
    sensitivity: u16,
    axes: &'static [u16],
    /// Each axis usage is `count` fields of `bits` bits: one 32-bit field, or the quaternion's
    /// four 16-bit ones.
    count: u8,
    bits: u8,
    /// Fields are integers in the sensor's HID unit times 10^exponent.
    exponent: i8,
    /// The agent's units to the HID unit (unit 0 means the Sensors page's default for the
    /// usage: g, degrees a second, milligauss, lux).
    scale: f32,
    min: i32,
    max: i32,
    /// Magnetometer-derived sensors report how good their heading is; a compass reports the
    /// heading itself.
    accuracy: bool,
    heading: bool,
}

const KINDS: [Kind; 5] = [
    Kind {
        source: Source::Reading(Sensor::Accel),
        usage: 0x0073,
        sensitivity: 0x0452 | MOD_CHANGE_SENSITIVITY_ABS,
        axes: &[0x0453, 0x0454, 0x0455],
        count: 1,
        bits: 32,
        exponent: -3,
        scale: 1.0 / G,
        min: -16_000,
        max: 16_000,
        accuracy: false,
        heading: false,
    },
    Kind {
        source: Source::Reading(Sensor::Gyro),
        usage: 0x0076,
        sensitivity: 0x0456 | MOD_CHANGE_SENSITIVITY_ABS,
        axes: &[0x0457, 0x0458, 0x0459],
        count: 1,
        bits: 32,
        exponent: -3,
        scale: 1.0,
        min: -2_000_000,
        max: 2_000_000,
        accuracy: false,
        heading: false,
    },
    // Microtesla to milligauss: 1 µT = 10 mG.
    Kind {
        source: Source::Reading(Sensor::Magnet),
        usage: 0x0083,
        sensitivity: 0x0484 | MOD_CHANGE_SENSITIVITY_ABS,
        axes: &[0x0485, 0x0486, 0x0487],
        count: 1,
        bits: 32,
        exponent: -3,
        scale: 10.0,
        min: -49_000_000,
        max: 49_000_000,
        accuracy: true,
        heading: true,
    },
    Kind {
        source: Source::Reading(Sensor::Light),
        usage: 0x0041,
        sensitivity: 0x04D1 | MOD_CHANGE_SENSITIVITY_REL_PCT,
        axes: &[0x04D1],
        count: 1,
        bits: 32,
        exponent: -2,
        scale: 1.0,
        min: 0,
        max: 20_000_000,
        accuracy: false,
        heading: false,
    },
    // A unit quaternion in ten-thousandths.
    Kind {
        source: Source::Orientation,
        usage: 0x008A,
        sensitivity: QUATERNION | MOD_CHANGE_SENSITIVITY_ABS,
        axes: &[QUATERNION],
        count: 4,
        bits: 16,
        exponent: -4,
        scale: 1.0,
        min: -10_000,
        max: 10_000,
        accuracy: true,
        heading: false,
    },
];

/// Report IDs are the sensor's place in KINDS, from 1.
fn report_id(k: usize) -> u8 {
    k as u8 + 1
}

/// A named array: one byte choosing among `selectors`, inside a logical collection named by
/// `usage`.
fn named_array(d: &mut Items, usage: u16, selectors: &[u16], input: bool) {
    d.usage(usage)
        .logical(1, selectors.len() as i32)
        .fields(8, 1)
        .collection(LOGICAL);
    for s in selectors {
        d.usage(*s);
    }
    if input {
        d.input(DATA_ARRAY);
    } else {
        d.feature(DATA_ARRAY);
    }
    d.end();
}

pub fn report_descriptor() -> Vec<u8> {
    let mut d = Items::default();
    d.usage_page(PAGE_SENSOR)
        .usage(SENSOR_COLLECTION)
        .collection(APPLICATION);
    for (i, k) in KINDS.iter().enumerate() {
        d.usage_page(PAGE_SENSOR)
            .usage(k.usage)
            .collection(PHYSICAL)
            .report_id(report_id(i));
        // Feature report: [id, connection, reporting, power, state, min interval, interval,
        // sensitivity].
        d.unit_exponent(0);
        named_array(&mut d, PROP_CONNECTION_TYPE, &CONNECTION_TYPES, false);
        named_array(&mut d, PROP_REPORTING_STATE, &REPORTING_STATES, false);
        named_array(&mut d, PROP_POWER_STATE, &POWER_STATES, false);
        named_array(&mut d, SENSOR_STATE, &SENSOR_STATES, false);
        // Intervals in milliseconds: unit 0 is the property's default unit, which Linux
        // takes as milliseconds (hid_sensor_parse_common_attributes).
        d.usage(PROP_MIN_REPORT_INTERVAL)
            .logical(0, i32::MAX)
            .fields(32, 1)
            .feature(DATA_VAR);
        d.usage(PROP_REPORT_INTERVAL)
            .logical(0, i32::MAX)
            .fields(32, 1)
            .feature(DATA_VAR);
        d.usage(k.sensitivity)
            .logical(0, k.max)
            .fields(32, 1)
            .unit_exponent(k.exponent)
            .feature(DATA_VAR);
        // Input report: [id, state, event, data...].
        d.unit_exponent(0);
        named_array(&mut d, SENSOR_STATE, &SENSOR_STATES, true);
        named_array(&mut d, SENSOR_EVENT, &SENSOR_EVENTS, true);
        d.unit_exponent(k.exponent);
        for axis in k.axes {
            d.usage(*axis)
                .logical(k.min, k.max)
                .fields(k.bits, k.count)
                .input(DATA_VAR);
        }
        // After the axes, so the axes keep their offsets: Linux and the tests read them there.
        if k.heading {
            d.usage(COMPASS_HEADING)
                .logical(0, 360_000)
                .fields(32, 1)
                .input(DATA_VAR);
        }
        if k.accuracy {
            d.unit_exponent(0);
            named_array(&mut d, MAGNETOMETER_ACCURACY, &ACCURACIES, true);
        }
        d.end();
    }
    d.end();
    d.0
}

/// What the host set for one sensor.
#[derive(Debug, Clone, Copy)]
struct Props {
    reporting: u8,
    power: u8,
    interval_ms: u32,
    sensitivity: i32,
    /// When it last reported on its own.
    last: Option<Instant>,
}

struct Hub {
    readings: Readings,
    props: [Props; KINDS.len()],
    /// Feature reports the host set, and input reports it asked for.
    sets: u64,
    polls: u64,
}

pub struct SensorHub {
    shell: HidShell,
    hub: Mutex<Hub>,
}

impl SensorHub {
    pub fn new(identity: Identity) -> Arc<Self> {
        // Reporting every change at full power until told otherwise, so a host that never
        // configures the sensors (a program reading the raw HID device) still sees data.
        let props = Props {
            reporting: REPORTING_ALL,
            power: POWER_D0,
            interval_ms: DEFAULT_INTERVAL_MS,
            sensitivity: 0,
            last: None,
        };
        let hub = Arc::new(SensorHub {
            shell: HidShell::new(identity, report_descriptor(), 10, Vec::new()),
            hub: Mutex::new(Hub {
                readings: Readings::default(),
                props: [props; KINDS.len()],
                sets: 0,
                polls: 0,
            }),
        });
        // A web page has no threads: there agent-hardware-wasm calls `tick` when it asks.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let weak = Arc::downgrade(&hub);
            std::thread::Builder::new()
                .name("sensors".into())
                .spawn(move || run(weak))
                .expect("spawning the sensor thread");
        }
        hub
    }

    pub fn identity(&self) -> &Identity {
        self.shell.identity()
    }

    pub fn configured(&self) -> bool {
        self.shell.configured()
    }

    fn lock(&self) -> MutexGuard<'_, Hub> {
        self.hub.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Read these values from now on; sensors whose value changed report it at once, unless
    /// the host turned their events off.
    pub fn set(&self, readings: &Readings) {
        let mut hub = self.lock();
        let before = hub.readings;
        hub.readings = *readings;
        for (i, k) in KINDS.iter().enumerate() {
            let p = hub.props[i];
            if values(&before, k.source) != values(readings, k.source)
                && p.reporting != REPORTING_NONE
                && p.power == POWER_D0
            {
                self.shell
                    .push_latest(input_report(i, readings, EVENT_DATA_UPDATED));
                hub.props[i].last = Some(Instant::now());
            }
        }
    }

    /// Report every sensor due by its interval; returns how long until the next is due.
    pub fn tick(&self) -> Duration {
        let mut hub = self.lock();
        let now = Instant::now();
        let mut next = Duration::from_millis(100);
        for i in 0..KINDS.len() {
            let p = hub.props[i];
            if !matches!(p.reporting, REPORTING_ALL | REPORTING_ALL_WAKE) || p.power != POWER_D0 {
                continue;
            }
            let every = Duration::from_millis(p.interval_ms.max(MIN_INTERVAL_MS) as u64);
            let due = p
                .last
                .map_or(Duration::ZERO, |l| every.saturating_sub(now - l));
            if due.is_zero() {
                self.shell
                    .push_latest(input_report(i, &hub.readings, EVENT_DATA_UPDATED));
                hub.props[i].last = Some(now);
                next = next.min(every);
            } else {
                next = next.min(due);
            }
        }
        next
    }

    pub fn view(&self) -> Value {
        let hub = self.lock();
        let sensors: serde_json::Map<String, Value> = KINDS
            .iter()
            .zip(hub.props.iter())
            .map(|(k, p)| {
                let reporting = [
                    "none",
                    "all",
                    "threshold",
                    "none-wake",
                    "all-wake",
                    "threshold-wake",
                ];
                let power = ["undefined", "D0", "D1", "D2", "D3", "D4"];
                let name = |names: &[&'static str], v: u8| -> &'static str {
                    names
                        .get((v as usize).wrapping_sub(1))
                        .copied()
                        .unwrap_or("invalid")
                };
                (
                    k.source.name().to_string(),
                    json!({
                        "reporting": name(&reporting, p.reporting),
                        "power": name(&power, p.power),
                        "interval_ms": p.interval_ms,
                        "sensitivity": p.sensitivity,
                    }),
                )
            })
            .collect();
        json!({
            "configured": self.shell.configured(),
            "reports_delivered": self.shell.delivered(),
            "features_set": hub.sets,
            "polls": hub.polls,
            "sensors": sensors,
        })
    }

    fn report(&self, request: ReportRequest) -> ControlReply {
        let index = |id: u8| {
            (1..=KINDS.len() as u8)
                .contains(&id)
                .then(|| id as usize - 1)
        };
        match request {
            ReportRequest::Get {
                kind: ReportKind::Input,
                id,
            } => match index(id) {
                Some(i) => {
                    let mut hub = self.lock();
                    hub.polls += 1;
                    ControlReply::Data(input_report(i, &hub.readings, EVENT_POLL_RESPONSE))
                }
                None => ControlReply::Stall,
            },
            ReportRequest::Get {
                kind: ReportKind::Feature,
                id,
            } => match index(id) {
                Some(i) => ControlReply::Data(feature_report(i, &self.lock().props[i])),
                None => ControlReply::Stall,
            },
            ReportRequest::Set {
                kind: ReportKind::Feature,
                id,
                data,
            } => {
                let (Some(i), Some(body)) = (index(id), data.get(1..17)) else {
                    return ControlReply::Stall;
                };
                let word = |at: usize| {
                    i32::from_le_bytes([body[at], body[at + 1], body[at + 2], body[at + 3]])
                };
                let mut hub = self.lock();
                hub.sets += 1;
                let p = &mut hub.props[i];
                // body: connection, reporting, power, state, min interval, interval, sensitivity.
                if (1..=REPORTING_STATES.len() as u8).contains(&body[1]) {
                    p.reporting = body[1];
                }
                if (1..=POWER_STATES.len() as u8).contains(&body[2]) {
                    p.power = body[2];
                }
                p.interval_ms = (word(8).max(0) as u32).max(MIN_INTERVAL_MS);
                p.sensitivity = word(12).max(0);
                // Back at full power with events on, a sensor reports its value at once.
                p.last = None;
                ControlReply::Ack
            }
            ReportRequest::Get {
                kind: ReportKind::Output,
                ..
            }
            | ReportRequest::Set {
                kind: ReportKind::Input | ReportKind::Output,
                ..
            } => ControlReply::Stall,
        }
    }
}

/// A sensor's values in its own units.
fn values(r: &Readings, source: Source) -> Vec<f32> {
    match source {
        Source::Reading(Sensor::Accel) => r.accel.to_vec(),
        Source::Reading(Sensor::Gyro) => r.gyro.to_vec(),
        Source::Reading(Sensor::Magnet) => r.magnet.to_vec(),
        Source::Reading(Sensor::Light) => vec![r.light],
        Source::Orientation => orientation(&r.accel, &r.magnet).to_vec(),
    }
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn unit(v: [f32; 3]) -> Option<[f32; 3]> {
    let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    (n > 1e-6).then(|| v.map(|c| c / n))
}

/// The rotation from the device frame (x right, y up the screen, z out of it) to the earth
/// frame (east, north, up), as a quaternion [x, y, z, w]: identity lying face up with the top
/// to magnetic north. Up is against the accelerometer's gravity; east is the field crossed
/// with up, north is up crossed with east, as a sensor hub computes it from the same two
/// sensors. Those are the rows of the rotation matrix, made a quaternion by Shepperd's
/// method. With no gravity, or a field along it, there is no heading: identity.
fn orientation(accel: &[f32; 3], field: &[f32; 3]) -> [f32; 4] {
    const IDENTITY: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
    let Some(up) = unit(accel.map(|a| -a)) else {
        return IDENTITY;
    };
    let Some(east) = unit(cross(*field, up)) else {
        return IDENTITY;
    };
    let north = cross(up, east);
    // r[i][j]: how much device axis j points along earth axis i.
    let r = [east, north, up];
    let trace = r[0][0] + r[1][1] + r[2][2];
    let q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        [
            (r[2][1] - r[1][2]) / s,
            (r[0][2] - r[2][0]) / s,
            (r[1][0] - r[0][1]) / s,
            s / 4.0,
        ]
    } else if r[0][0] > r[1][1] && r[0][0] > r[2][2] {
        let s = (1.0 + r[0][0] - r[1][1] - r[2][2]).sqrt() * 2.0;
        [
            s / 4.0,
            (r[0][1] + r[1][0]) / s,
            (r[0][2] + r[2][0]) / s,
            (r[2][1] - r[1][2]) / s,
        ]
    } else if r[1][1] > r[2][2] {
        let s = (1.0 + r[1][1] - r[0][0] - r[2][2]).sqrt() * 2.0;
        [
            (r[0][1] + r[1][0]) / s,
            s / 4.0,
            (r[1][2] + r[2][1]) / s,
            (r[0][2] - r[2][0]) / s,
        ]
    } else {
        let s = (1.0 + r[2][2] - r[0][0] - r[1][1]).sqrt() * 2.0;
        [
            (r[0][2] + r[2][0]) / s,
            (r[1][2] + r[2][1]) / s,
            s / 4.0,
            (r[1][0] - r[0][1]) / s,
        ]
    };
    // q and -q are the same attitude: w not negative, so an unchanged one reports the same.
    if q[3] < 0.0 {
        q.map(|c| -c)
    } else {
        q
    }
}

fn input_report(i: usize, readings: &Readings, event: u8) -> Vec<u8> {
    let k = &KINDS[i];
    let mut r = vec![report_id(i), STATE_READY, event];
    for v in values(readings, k.source) {
        let raw = (v * k.scale * 10f32.powi(-k.exponent as i32))
            .round()
            .clamp(k.min as f32, k.max as f32) as i32;
        // Little-endian: the low bytes are the field, for 16 bits as for 32.
        r.extend_from_slice(&raw.to_le_bytes()[..k.bits as usize / 8]);
    }
    if k.heading {
        let raw = (heading(&readings.magnet) * 10f32.powi(-k.exponent as i32)).round() as i32;
        r.extend_from_slice(&raw.to_le_bytes());
    }
    if k.accuracy {
        // The field is whatever the agent set, exactly: nothing to calibrate.
        r.push(ACCURACY_HIGH);
    }
    r
}

/// Degrees clockwise from magnetic north of the device's top (+Y), from the field in the
/// device frame (x right, y up the screen, z out of it): with the top facing north the
/// field's horizontal part lies along +y; turned to face east, along -x. Assumes the device
/// lies flat, as the agent's field has no tilt to compensate against.
fn heading(field: &[f32; 3]) -> f32 {
    let degrees = (-field[0]).atan2(field[1]).to_degrees();
    let degrees = if degrees < 0.0 {
        degrees + 360.0
    } else {
        degrees
    };
    // 359.9996 rounds to 360, which is north again.
    if degrees >= 359.9995 {
        0.0
    } else {
        degrees
    }
}

fn feature_report(i: usize, p: &Props) -> Vec<u8> {
    // Connection type 1: integrated, as a laptop's or tablet's own sensors are; Windows uses
    // only integrated sensors for things like auto-rotation.
    let mut r = vec![report_id(i), 1, p.reporting, p.power, STATE_READY];
    r.extend_from_slice(&MIN_INTERVAL_MS.to_le_bytes());
    r.extend_from_slice(&p.interval_ms.to_le_bytes());
    r.extend_from_slice(&p.sensitivity.to_le_bytes());
    r
}

#[cfg(not(target_arch = "wasm32"))]
fn run(hub: std::sync::Weak<SensorHub>) {
    loop {
        let wait = match hub.upgrade() {
            Some(h) => h.tick(),
            None => return,
        };
        std::thread::sleep(wait);
    }
}

impl Function for SensorHub {
    fn control(&self, setup: Setup, data: &[u8]) -> ControlReply {
        self.shell
            .control(setup, data, |request| self.report(request))
    }

    fn poll_in(&self, ep: u32, max_len: usize) -> Option<Vec<u8>> {
        self.shell.poll_in(ep, max_len)
    }

    fn unpoll_in(&self, ep: u32, data: Vec<u8>) {
        self.shell.unpoll_in(ep, data);
    }

    fn has_in(&self, ep: u32) -> bool {
        self.shell.has_in(ep)
    }

    fn ready(&self) -> &Notify {
        self.shell.ready()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn identity() -> Identity {
        Identity {
            vendor_id: 0x1209,
            product_id: 0x000D,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "Sensors".into(),
            serial: "AH-sensors1".into(),
        }
    }

    /// Walk a report descriptor as a host parser does, summing each report's bits by type
    /// and ID, and checking every collection closes.
    pub(crate) fn report_bits(d: &[u8]) -> std::collections::BTreeMap<(u8, u8), u32> {
        let mut bits = std::collections::BTreeMap::new();
        let (mut size, mut count, mut id, mut depth) = (0u32, 0u32, 0u8, 0i32);
        let mut at = 0;
        while at < d.len() {
            let prefix = d[at];
            let len = [0, 1, 2, 4][(prefix & 3) as usize];
            let mut v = 0u32;
            for (n, b) in d[at + 1..at + 1 + len].iter().enumerate() {
                v |= (*b as u32) << (8 * n);
            }
            match prefix & 0xFC {
                0x74 => size = v,
                0x94 => count = v,
                0x84 => id = v as u8,
                0xA0 => depth += 1,
                0xC0 => depth -= 1,
                0x80 => *bits.entry((1, id)).or_default() += size * count,
                0x90 => *bits.entry((2, id)).or_default() += size * count,
                0xB0 => *bits.entry((3, id)).or_default() += size * count,
                _ => {}
            }
            at += 1 + len;
        }
        assert_eq!(
            (at, depth),
            (d.len(), 0),
            "items end exactly and every collection closes"
        );
        bits
    }

    #[test]
    fn reports_match_the_descriptor() {
        let bits = report_bits(&report_descriptor());
        let readings = Readings::default();
        for i in 0..KINDS.len() {
            let id = report_id(i);
            assert_eq!(
                bits[&(1, id)],
                (input_report(i, &readings, 0).len() as u32 - 1) * 8,
                "input {id}"
            );
            let p = Props {
                reporting: 2,
                power: 2,
                interval_ms: 100,
                sensitivity: 0,
                last: None,
            };
            assert_eq!(
                bits[&(3, id)],
                (feature_report(i, &p).len() as u32 - 1) * 8,
                "feature {id}"
            );
        }
        // Flat on its back: z is -1 g, in milli-g.
        let accel = input_report(0, &readings, EVENT_DATA_UPDATED);
        assert_eq!(i32::from_le_bytes(accel[11..15].try_into().unwrap()), -1000);
        // The field along the top: facing north. Along -x: facing east.
        let compass = |field: [f32; 3]| {
            let r = input_report(
                2,
                &Readings {
                    magnet: field,
                    ..readings
                },
                EVENT_DATA_UPDATED,
            );
            (i32::from_le_bytes(r[15..19].try_into().unwrap()), r[19])
        };
        assert_eq!(compass([0.0, 30.0, -40.0]), (0, ACCURACY_HIGH));
        assert_eq!(compass([-30.0, 0.0, -40.0]).0, 90_000);
        assert_eq!(compass([0.0, -30.0, -40.0]).0, 180_000);
        assert_eq!(compass([30.0, 0.0, -40.0]).0, 270_000);
        // Face up, top to magnetic north: no rotation. Top to the east: a quarter turn
        // clockwise seen from above, -90° about up, [0, 0, -sin 45°, cos 45°].
        let attitude = |field: [f32; 3]| {
            let r = input_report(
                4,
                &Readings {
                    magnet: field,
                    ..readings
                },
                EVENT_DATA_UPDATED,
            );
            (
                r[3..11]
                    .chunks(2)
                    .map(|c| i16::from_le_bytes([c[0], c[1]]))
                    .collect::<Vec<_>>(),
                r[11],
            )
        };
        assert_eq!(
            attitude(readings.magnet),
            (vec![0, 0, 0, 10_000], ACCURACY_HIGH)
        );
        assert_eq!(attitude([-20.0, 0.0, -44.0]).0, vec![0, 0, -7071, 7071]);
        // 320 lux in hundredths.
        let light = input_report(3, &readings, EVENT_DATA_UPDATED);
        assert_eq!(i32::from_le_bytes(light[3..7].try_into().unwrap()), 32_000);
    }

    #[test]
    fn host_turns_sensors_on_and_off() {
        let hub = SensorHub::new(identity());
        // Linux turning the accelerometer off: no events, D4, then back on at 50 ms.
        let mut off = feature_report(
            0,
            &Props {
                reporting: 1,
                power: 6,
                interval_ms: 100,
                sensitivity: 0,
                last: None,
            },
        );
        assert_eq!(
            hub.report(ReportRequest::Set {
                kind: ReportKind::Feature,
                id: 1,
                data: &off
            }),
            ControlReply::Ack
        );
        // Take what it reported while on (the reporting thread starts with every sensor due).
        while hub.shell.poll_in(1, 64).is_some() {}
        let changed = Readings {
            accel: [0.0, -G, 0.0],
            ..Readings::default()
        };
        hub.set(&changed);
        std::iter::from_fn(|| hub.shell.poll_in(1, 64))
            .for_each(|r| assert_ne!(r[0], 1, "an accelerometer turned off reports nothing"));
        off[2] = REPORTING_ALL;
        off[3] = POWER_D0;
        off[9..13].copy_from_slice(&50u32.to_le_bytes());
        hub.report(ReportRequest::Set {
            kind: ReportKind::Feature,
            id: 1,
            data: &off,
        });
        let ControlReply::Data(f) = hub.report(ReportRequest::Get {
            kind: ReportKind::Feature,
            id: 1,
        }) else {
            panic!()
        };
        assert_eq!(
            (f[2], f[3], u32::from_le_bytes(f[9..13].try_into().unwrap())),
            (REPORTING_ALL, POWER_D0, 50)
        );
        // A poll answers with the current value.
        let ControlReply::Data(r) = hub.report(ReportRequest::Get {
            kind: ReportKind::Input,
            id: 1,
        }) else {
            panic!()
        };
        assert_eq!(
            (r[2], i32::from_le_bytes(r[7..11].try_into().unwrap())),
            (EVENT_POLL_RESPONSE, -1000)
        );
        assert_eq!(hub.view()["sensors"]["accel"]["interval_ms"], 50);
    }
}
