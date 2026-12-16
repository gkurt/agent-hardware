//! A battery: a USB HID Power Device (USB HID Usage Tables for Power Devices 1.0; pages 0x84
//! Power Device and 0x85 Battery System) shaped as a UPS with one power summary, which is
//! how a USB battery reaches an OS. Windows' HID UPS battery driver (hidbatt) makes it a
//! system battery: the battery icon, power plans and the battery APIs follow it. On Linux it
//! is a hiddev device that UPower and NUT read as a UPS.
//!
//! Report 1 holds what does not change (capacity mode, design capacity, strings); report 2
//! the charge, time left and status bits, sent as an input report whenever they change and
//! readable as a feature report, as Power Device hosts poll either. Reports 3 and 4 are the
//! two limits the host sets, one per report.
//!
//! What Windows' hidbatt needs, found by tracing it:
//!
//! - Report 2's feature fields are Volatile. hidbatt reads every feature once at start and
//!   polls again only the volatile ones; it does not act on the input report, so without the
//!   bit the battery stayed at its first charge forever.
//! - Each limit is its own report. hidbatt sets the remaining capacity limit to the level it
//!   wants to hear about (its status alarm), writing a report with only that field filled
//!   and the rest zero: sharing a report, the write would also zero the other limit.

use crate::descriptors::Identity;
use crate::hid_reports::{
    HidShell, Items, ReportKind, ReportRequest, APPLICATION, CONST_VAR, DATA_VAR, LOGICAL, PHYSICAL,
};
use crate::server::{ControlReply, Function, Setup};
use agent_hardware_core::BatteryState;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;

const PAGE_POWER: u16 = 0x84;
const PAGE_BATTERY: u16 = 0x85;

// Power Device page.
const UPS: u16 = 0x04;
const POWER_SUMMARY: u16 = 0x24;
const PRESENT_STATUS: u16 = 0x02;
const SHUTDOWN_IMMINENT: u16 = 0x69;
const I_MANUFACTURER: u16 = 0xFD;
const I_PRODUCT: u16 = 0xFE;
const I_SERIAL_NUMBER: u16 = 0xFF;

// Battery System page.
const REMAINING_CAPACITY_LIMIT: u16 = 0x29;
const CAPACITY_MODE: u16 = 0x2C;
const BELOW_REMAINING_CAPACITY_LIMIT: u16 = 0x42;
const REMAINING_TIME_LIMIT_EXPIRED: u16 = 0x43;
const CHARGING: u16 = 0x44;
const DISCHARGING: u16 = 0x45;
const NEED_REPLACEMENT: u16 = 0x4B;
const REMAINING_CAPACITY: u16 = 0x66;
const FULL_CHARGE_CAPACITY: u16 = 0x67;
const RUN_TIME_TO_EMPTY: u16 = 0x68;
const DESIGN_CAPACITY: u16 = 0x83;
const I_DEVICE_CHEMISTRY: u16 = 0x89;
const RECHARGEABLE: u16 = 0x8B;
const WARNING_CAPACITY_LIMIT: u16 = 0x8C;
const CAPACITY_GRANULARITY_1: u16 = 0x8D;
const CAPACITY_GRANULARITY_2: u16 = 0x8E;
const AC_PRESENT: u16 = 0xD0;
const BATTERY_PRESENT: u16 = 0xD1;

/// Seconds: SI linear system, time exponent 1 (HID 1.11 §6.2.2.7).
const UNIT_SECONDS: u32 = 0x1001;

/// Capacity mode 2: capacities are percent of full.
const MODE_PERCENT: u8 = 2;
/// String descriptor 4, the first after manufacturer, product and serial: the chemistry.
const STRING_CHEMISTRY: u8 = 4;
const CHEMISTRY: &str = "LION";

/// Main item bit 7 (HID 1.11 §6.2.2.5): the value can change without the host writing it.
const VOLATILE: u8 = 0x80;

const STATIC_REPORT: u8 = 1;
const STATUS_REPORT: u8 = 2;
const WARNING_REPORT: u8 = 3;
const LOW_REPORT: u8 = 4;

/// Report 1's fields, one byte each, in order: what each holds.
const STATIC_FIELDS: [(u16, u16); 10] = [
    (PAGE_POWER, I_MANUFACTURER),
    (PAGE_POWER, I_PRODUCT),
    (PAGE_POWER, I_SERIAL_NUMBER),
    (PAGE_BATTERY, I_DEVICE_CHEMISTRY),
    (PAGE_BATTERY, RECHARGEABLE),
    (PAGE_BATTERY, CAPACITY_MODE),
    (PAGE_BATTERY, DESIGN_CAPACITY),
    (PAGE_BATTERY, FULL_CHARGE_CAPACITY),
    (PAGE_BATTERY, CAPACITY_GRANULARITY_1),
    (PAGE_BATTERY, CAPACITY_GRANULARITY_2),
];

/// Report 2's status bits, from bit 0.
const STATUS_BITS: [(u16, u16); 8] = [
    (PAGE_BATTERY, CHARGING),
    (PAGE_BATTERY, DISCHARGING),
    (PAGE_BATTERY, AC_PRESENT),
    (PAGE_BATTERY, BATTERY_PRESENT),
    (PAGE_BATTERY, BELOW_REMAINING_CAPACITY_LIMIT),
    (PAGE_BATTERY, REMAINING_TIME_LIMIT_EXPIRED),
    (PAGE_BATTERY, NEED_REPLACEMENT),
    (PAGE_POWER, SHUTDOWN_IMMINENT),
];

pub fn report_descriptor() -> Vec<u8> {
    let mut d = Items::default();
    d.usage_page(PAGE_POWER).usage(UPS).collection(APPLICATION);
    d.usage(POWER_SUMMARY).collection(PHYSICAL);
    d.report_id(STATIC_REPORT)
        .unit_exponent(0)
        .logical(0, 255)
        .fields(8, 1);
    for (page, usage) in STATIC_FIELDS {
        d.usage_page(page).usage(usage).feature(CONST_VAR);
    }
    // The warning and low limits are the host's to set (Power Device 1.0 §4.2).
    d.report_id(WARNING_REPORT)
        .usage_page(PAGE_BATTERY)
        .usage(WARNING_CAPACITY_LIMIT)
        .logical(0, 100)
        .feature(DATA_VAR);
    d.report_id(LOW_REPORT)
        .usage(REMAINING_CAPACITY_LIMIT)
        .feature(DATA_VAR);
    d.report_id(STATUS_REPORT);
    d.usage_page(PAGE_BATTERY)
        .usage(REMAINING_CAPACITY)
        .logical(0, 100)
        .fields(8, 1)
        .input(DATA_VAR);
    d.usage(REMAINING_CAPACITY).feature(DATA_VAR | VOLATILE);
    d.usage(RUN_TIME_TO_EMPTY)
        .logical(0, i32::MAX)
        .fields(32, 1)
        .unit(UNIT_SECONDS)
        .input(DATA_VAR);
    d.usage(RUN_TIME_TO_EMPTY).feature(DATA_VAR | VOLATILE);
    d.unit(0);
    d.usage_page(PAGE_POWER)
        .usage(PRESENT_STATUS)
        .collection(LOGICAL);
    d.logical(0, 1).fields(1, 1);
    for (page, usage) in STATUS_BITS {
        d.usage_page(page).usage(usage).input(DATA_VAR);
    }
    for (page, usage) in STATUS_BITS {
        d.usage_page(page).usage(usage).feature(DATA_VAR | VOLATILE);
    }
    d.end();
    d.end();
    d.end();
    d.0
}

struct Pack {
    state: BatteryState,
    /// Percent levels the host set: warn, and low (Windows' "low" and "critical" from the
    /// battery's own view).
    warning: u8,
    low: u8,
    sets: u64,
}

pub struct BatteryDevice {
    shell: HidShell,
    pack: Mutex<Pack>,
}

impl BatteryDevice {
    pub fn new(identity: Identity) -> Arc<Self> {
        let battery = Arc::new(BatteryDevice {
            shell: HidShell::new(
                identity,
                report_descriptor(),
                10,
                vec![CHEMISTRY.to_string()],
            ),
            pack: Mutex::new(Pack {
                state: BatteryState::default(),
                warning: 10,
                low: 5,
                sets: 0,
            }),
        });
        battery.push();
        battery
    }

    pub fn identity(&self) -> &Identity {
        self.shell.identity()
    }

    pub fn configured(&self) -> bool {
        self.shell.configured()
    }

    fn lock(&self) -> MutexGuard<'_, Pack> {
        self.pack.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set(&self, state: &BatteryState) {
        let changed = {
            let mut p = self.lock();
            let changed = p.state != *state;
            p.state = *state;
            changed
        };
        if changed {
            self.push();
        }
    }

    fn push(&self) {
        let report = status_report(&self.lock());
        self.shell.push_latest(report);
    }

    pub fn view(&self) -> Value {
        let p = self.lock();
        json!({
            "configured": self.shell.configured(),
            "reports_delivered": self.shell.delivered(),
            "status": status_names(&p),
            "warning_level": p.warning,
            "low_level": p.low,
            "limits_set": p.sets,
        })
    }

    fn report(&self, request: ReportRequest) -> ControlReply {
        match request {
            ReportRequest::Get {
                kind: ReportKind::Feature,
                id: STATIC_REPORT,
            } => ControlReply::Data(vec![
                STATIC_REPORT,
                crate::descriptors::STRING_MANUFACTURER,
                crate::descriptors::STRING_PRODUCT,
                crate::descriptors::STRING_SERIAL,
                STRING_CHEMISTRY,
                1,
                MODE_PERCENT,
                100,
                100,
                1,
                1,
            ]),
            ReportRequest::Get {
                kind: ReportKind::Feature,
                id: WARNING_REPORT,
            } => ControlReply::Data(vec![WARNING_REPORT, self.lock().warning]),
            ReportRequest::Get {
                kind: ReportKind::Feature,
                id: LOW_REPORT,
            } => ControlReply::Data(vec![LOW_REPORT, self.lock().low]),
            ReportRequest::Get {
                kind: ReportKind::Feature | ReportKind::Input,
                id: STATUS_REPORT,
            } => ControlReply::Data(status_report(&self.lock())),
            // Each limit on its own: the host need not keep warning above low, and Windows moves
            // the low limit to whatever level it next wants to hear about.
            ReportRequest::Set {
                kind: ReportKind::Feature,
                id: id @ (WARNING_REPORT | LOW_REPORT),
                data,
            } => match data.get(1) {
                Some(&level) if level <= 100 => {
                    let mut p = self.lock();
                    if id == WARNING_REPORT {
                        p.warning = level;
                    } else {
                        p.low = level;
                    }
                    p.sets += 1;
                    drop(p);
                    self.push();
                    ControlReply::Ack
                }
                _ => ControlReply::Stall,
            },
            // Report 1 describes the battery: a host writing it changes nothing.
            ReportRequest::Set {
                kind: ReportKind::Feature,
                id: STATIC_REPORT,
                ..
            } => ControlReply::Ack,
            // The status describes the battery: a host writing it changes nothing.
            ReportRequest::Set {
                kind: ReportKind::Feature,
                id: STATUS_REPORT,
                ..
            } => ControlReply::Ack,
            ReportRequest::Get { .. } | ReportRequest::Set { .. } => ControlReply::Stall,
        }
    }
}

fn status_bits(p: &Pack) -> [bool; 8] {
    let s = &p.state;
    [
        s.charging,
        !s.plugged,
        s.plugged,
        true,
        // "Below": the spec's BelowRemainingCapacityLimit is strictly under the limit.
        s.level < p.low,
        !s.plugged && s.minutes == 0,
        false,
        // A UPS says this just before it cuts power: on battery and empty.
        !s.plugged && s.level == 0,
    ]
}

fn status_names(p: &Pack) -> Vec<&'static str> {
    let names = [
        "charging",
        "discharging",
        "ac-present",
        "battery-present",
        "below-limit",
        "time-expired",
        "need-replacement",
        "shutdown-imminent",
    ];
    status_bits(p)
        .iter()
        .zip(names)
        .filter(|(on, _)| **on)
        .map(|(_, n)| n)
        .collect()
}

fn status_report(p: &Pack) -> Vec<u8> {
    let mut r = vec![STATUS_REPORT, p.state.level];
    r.extend_from_slice(&(p.state.minutes.saturating_mul(60)).to_le_bytes());
    r.push(
        status_bits(p)
            .iter()
            .enumerate()
            .fold(0u8, |acc, (i, on)| acc | ((*on as u8) << i)),
    );
    r
}

impl Function for BatteryDevice {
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
mod tests {
    use super::*;
    use crate::sensors::tests::report_bits;

    fn identity() -> Identity {
        Identity {
            vendor_id: 0x1209,
            product_id: 0x000E,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "Battery".into(),
            serial: "AH-bat1".into(),
        }
    }

    #[test]
    fn reports_match_the_descriptor() {
        let bits = report_bits(&report_descriptor());
        let b = BatteryDevice::new(identity());
        let ControlReply::Data(fixed) = b.report(ReportRequest::Get {
            kind: ReportKind::Feature,
            id: 1,
        }) else {
            panic!()
        };
        assert_eq!(bits[&(3, 1)], (fixed.len() as u32 - 1) * 8);
        for id in [3, 4] {
            let ControlReply::Data(limit) = b.report(ReportRequest::Get {
                kind: ReportKind::Feature,
                id,
            }) else {
                panic!()
            };
            assert_eq!(bits[&(3, id)], (limit.len() as u32 - 1) * 8);
        }
        let ControlReply::Data(status) = b.report(ReportRequest::Get {
            kind: ReportKind::Input,
            id: 2,
        }) else {
            panic!()
        };
        assert_eq!(bits[&(1, 2)], (status.len() as u32 - 1) * 8);
        assert_eq!(
            bits[&(3, 2)],
            bits[&(1, 2)],
            "status reads the same as a feature"
        );
    }

    #[test]
    fn status_follows_the_state() {
        let b = BatteryDevice::new(identity());
        // Plugged in and full: AC present, battery present, not charging.
        assert_eq!(
            b.shell.poll_in(1, 64).unwrap(),
            vec![2, 100, 0xA0, 0x8C, 0, 0, 0b0000_1100]
        );
        let low = BatteryState::default()
            .with(Some(4.0), Some(false), None, None)
            .unwrap();
        b.set(&low);
        let r = b.shell.poll_in(1, 64).unwrap();
        assert_eq!(
            (r[1], u32::from_le_bytes(r[2..6].try_into().unwrap())),
            (4, 24 * 60)
        );
        assert_eq!(
            r[6], 0b0001_1010,
            "discharging, battery present, below the low limit"
        );
        assert_eq!(
            b.view()["status"],
            json!(["discharging", "battery-present", "below-limit"])
        );
        // The host moves the low limit down: no longer below it.
        assert_eq!(
            b.report(ReportRequest::Set {
                kind: ReportKind::Feature,
                id: 4,
                data: &[4, 3]
            }),
            ControlReply::Ack
        );
        assert_eq!(b.shell.poll_in(1, 64).unwrap()[6], 0b0000_1010);
        assert_eq!(
            b.view()["warning_level"],
            10,
            "a low limit leaves the warning alone"
        );
        // Windows' status alarm: the low limit at the current level, which is not below it.
        assert_eq!(
            b.report(ReportRequest::Set {
                kind: ReportKind::Feature,
                id: 4,
                data: &[4, 4]
            }),
            ControlReply::Ack
        );
        assert_eq!(b.shell.poll_in(1, 64).unwrap()[6], 0b0000_1010);
        assert_eq!(
            b.report(ReportRequest::Set {
                kind: ReportKind::Feature,
                id: 3,
                data: &[3, 101]
            }),
            ControlReply::Stall
        );
        b.set(
            &BatteryState::default()
                .with(Some(0.0), Some(false), None, None)
                .unwrap(),
        );
        assert_eq!(
            b.shell.poll_in(1, 64).unwrap()[6] & 0x80,
            0x80,
            "empty on battery: shutdown imminent"
        );
    }
}
