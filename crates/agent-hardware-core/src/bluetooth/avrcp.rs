//! AVRCP over AVCTP (AVRCP 1.6, AVCTP 1.4): the earbuds' remote control. As a controller they
//! send their buttons to the host as PASS THROUGH commands; as a category 2 target (an
//! amplifier) they keep the absolute volume the host sets, and tell the host when their own
//! volume buttons change it.

use serde_json::{json, Value};

/// The A/V Remote Control profile's PID, which every AVCTP packet carries (AVCTP §6.1.1).
const PID: [u8; 2] = [0x11, 0x0E];

/// AV/C command types and response codes (AV/C Panel Subunit, AVRCP §6.7.1).
const CONTROL: u8 = 0x00;
const STATUS: u8 = 0x01;
const NOTIFY: u8 = 0x03;
const NOT_IMPLEMENTED: u8 = 0x08;
const ACCEPTED: u8 = 0x09;
const REJECTED: u8 = 0x0A;
const STABLE: u8 = 0x0C;
const CHANGED: u8 = 0x0D;
const INTERIM: u8 = 0x0F;

/// The panel subunit, ID 0 (AVRCP §6.1); the unit itself (0xFF).
const PANEL: u8 = 0x09 << 3;
const UNIT: u8 = 0xFF;

/// AV/C opcodes.
const VENDOR_DEPENDENT: u8 = 0x00;
const UNIT_INFO: u8 = 0x30;
const SUBUNIT_INFO: u8 = 0x31;
const PASS_THROUGH: u8 = 0x7C;

/// The Bluetooth SIG's company ID, which AVRCP's vendor-dependent PDUs carry.
const BT_SIG: [u8; 3] = [0x00, 0x19, 0x58];

/// PDU IDs (AVRCP §6.4 to §6.13).
const GET_CAPABILITIES: u8 = 0x10;
const REGISTER_NOTIFICATION: u8 = 0x31;
const SET_ABSOLUTE_VOLUME: u8 = 0x50;

/// GetCapabilities' capability IDs, and the one event this target has.
const COMPANY_ID: u8 = 0x02;
const EVENTS_SUPPORTED: u8 = 0x03;
const EVENT_VOLUME_CHANGED: u8 = 0x0D;

/// AVRCP status codes (§6.15.3).
const INVALID_COMMAND: u8 = 0x00;
const INVALID_PARAMETER: u8 = 0x01;

/// PASS THROUGH operation IDs (AV/C Panel Subunit Table 9.21).
pub const VOLUME_UP: u8 = 0x41;
pub const VOLUME_DOWN: u8 = 0x42;
pub const PLAY: u8 = 0x44;
pub const PAUSE: u8 = 0x46;

/// Absolute volume runs 0 to 0x7F (§6.13.1). A button press moves it by a sixteenth.
const MAX_VOLUME: u8 = 0x7F;
const VOLUME_STEP: u8 = 8;

#[derive(Debug, Default)]
pub struct Avrcp {
    /// This side's next transaction label (AVCTP §6.1.1).
    label: u8,
    /// The absolute volume, once the host has set it.
    volume: Option<u8>,
    /// The label of the host's volume notification, while it waits for a change.
    volume_watch: Option<u8>,
    /// The host has asked for volume changes or set the volume since it connected, so the
    /// volume is kept here. It asks anew after each change, and is waiting for none until then.
    absolute: bool,
    /// Commands the host answered, and how many it accepted.
    sent: u32,
    accepted: u32,
    /// The last button the host refused, if it refused one.
    refused: Option<u8>,
}

impl Avrcp {
    /// One AVCTP packet from the host: what goes back.
    pub fn receive(&mut self, packet: &[u8]) -> Option<Vec<u8>> {
        let &[head, p0, p1, ref frame @ ..] = packet else {
            return None;
        };
        let label = head >> 4;
        if head >> 2 & 0b11 != 0 {
            // Fragmented messages carry only browsing-sized data, which this side never
            // asks for.
            return None;
        }
        let response = head & 0b10 != 0;
        if response {
            if let &[code, _, PASS_THROUGH, op, ..] = frame {
                self.sent += 1;
                if code == ACCEPTED {
                    self.accepted += 1;
                } else if op & 0x80 == 0 {
                    self.refused = Some(op & 0x7F);
                }
            }
            return None;
        }
        if [p0, p1] != PID {
            // Invalid profile identifier: the header alone, with IPID set (§6.1.1).
            return Some(vec![label << 4 | 0b10 | 1, p0, p1]);
        }
        let respond =
            |payload: Vec<u8>| Some([&[label << 4 | 0b10, PID[0], PID[1]][..], &payload].concat());
        let &[ctype, subunit, opcode, ref operands @ ..] = frame else {
            return None;
        };
        match opcode {
            UNIT_INFO => respond(vec![
                STABLE, UNIT, UNIT_INFO, 0x07, PANEL, BT_SIG[0], BT_SIG[1], BT_SIG[2],
            ]),
            SUBUNIT_INFO => respond(vec![
                STABLE,
                UNIT,
                SUBUNIT_INFO,
                0x07,
                PANEL,
                0xFF,
                0xFF,
                0xFF,
            ]),
            // The host's own buttons, sent to these earbuds: taken, and nothing to do with them.
            PASS_THROUGH => respond([&[ACCEPTED, subunit, PASS_THROUGH][..], operands].concat()),
            VENDOR_DEPENDENT => respond(self.vendor(ctype, subunit, operands, label)),
            _ => respond([&[NOT_IMPLEMENTED, subunit, opcode][..], operands].concat()),
        }
    }

    /// A vendor-dependent command: company ID, PDU ID, packet type, parameter length,
    /// parameters (§6.3.1). The AV/C frame to answer with.
    fn vendor(&mut self, ctype: u8, subunit: u8, operands: &[u8], label: u8) -> Vec<u8> {
        let frame = |code: u8, pdu: u8, params: &[u8]| {
            let mut f = vec![
                code,
                subunit,
                VENDOR_DEPENDENT,
                BT_SIG[0],
                BT_SIG[1],
                BT_SIG[2],
                pdu,
                0,
            ];
            f.extend((params.len() as u16).to_be_bytes());
            f.extend_from_slice(params);
            f
        };
        let &[c0, c1, c2, pdu, _, _, _, ref params @ ..] = operands else {
            return frame(REJECTED, 0, &[INVALID_COMMAND]);
        };
        if [c0, c1, c2] != BT_SIG {
            return [&[NOT_IMPLEMENTED, subunit, VENDOR_DEPENDENT][..], operands].concat();
        }
        match (pdu, ctype, params) {
            (GET_CAPABILITIES, STATUS, [COMPANY_ID, ..]) => frame(
                STABLE,
                pdu,
                &[COMPANY_ID, 1, BT_SIG[0], BT_SIG[1], BT_SIG[2]],
            ),
            (GET_CAPABILITIES, STATUS, [EVENTS_SUPPORTED, ..]) => {
                frame(STABLE, pdu, &[EVENTS_SUPPORTED, 1, EVENT_VOLUME_CHANGED])
            }
            (REGISTER_NOTIFICATION, NOTIFY, [EVENT_VOLUME_CHANGED, ..]) => {
                self.volume_watch = Some(label);
                self.absolute = true;
                frame(
                    INTERIM,
                    pdu,
                    &[EVENT_VOLUME_CHANGED, self.volume.unwrap_or(MAX_VOLUME)],
                )
            }
            (SET_ABSOLUTE_VOLUME, CONTROL, [volume, ..]) => {
                let volume = volume & MAX_VOLUME;
                self.volume = Some(volume);
                self.absolute = true;
                frame(ACCEPTED, pdu, &[volume])
            }
            (GET_CAPABILITIES | REGISTER_NOTIFICATION | SET_ABSOLUTE_VOLUME, _, _) => {
                frame(REJECTED, pdu, &[INVALID_PARAMETER])
            }
            _ => frame(REJECTED, pdu, &[INVALID_COMMAND]),
        }
    }

    /// A button pressed (`down`) or released: the PASS THROUGH command for it (§4.6.1).
    pub fn pass_through(&mut self, op: u8, down: bool) -> Vec<u8> {
        let label = self.label;
        self.label = (self.label + 1) % 16;
        let state = if down { 0 } else { 0x80 };
        vec![
            label << 4,
            PID[0],
            PID[1],
            CONTROL,
            PANEL,
            PASS_THROUGH,
            op | state,
            0,
        ]
    }

    /// Whether the host keeps the volume here, so the
    /// volume buttons change it here rather than asking the host.
    pub fn absolute_volume(&self) -> bool {
        self.absolute
    }

    /// A volume button pressed, with absolute volume: the new volume, and the CHANGED
    /// notification if the host waits for one. It then registers again for the next one
    /// (§6.7.1), and the answer to that has the volume, with any change made in between.
    pub fn step_volume(&mut self, up: bool) -> Option<Vec<u8>> {
        let now = self.volume.unwrap_or(MAX_VOLUME);
        let volume = if up {
            now.saturating_add(VOLUME_STEP).min(MAX_VOLUME)
        } else {
            now.saturating_sub(VOLUME_STEP)
        };
        self.volume = Some(volume);
        let label = self.volume_watch.take()?;
        let mut f = vec![
            label << 4 | 0b10,
            PID[0],
            PID[1],
            CHANGED,
            PANEL,
            VENDOR_DEPENDENT,
            BT_SIG[0],
            BT_SIG[1],
            BT_SIG[2],
            REGISTER_NOTIFICATION,
            0,
            0,
            2,
        ];
        f.extend([EVENT_VOLUME_CHANGED, volume]);
        Some(f)
    }

    pub fn closed(&mut self) {
        self.volume_watch = None;
        self.absolute = false;
    }

    pub fn observed(&self) -> Value {
        json!({
            "volume": self.volume.map(|v| (u32::from(v) * 100 + 63) / 127),
            "absolute_volume": self.absolute_volume(),
            "buttons_sent": self.sent,
            "buttons_accepted": self.accepted,
            "refused": self.refused.map(|op| format!("0x{op:02x}")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(a: &mut Avrcp, frame: &[u8]) -> Vec<u8> {
        a.receive(&[&[0x50, 0x11, 0x0E][..], frame].concat())
            .expect("an answer")
    }

    #[test]
    fn the_host_reads_the_unit_and_its_events() {
        let mut a = Avrcp::default();
        assert_eq!(
            command(
                &mut a,
                &[STATUS, UNIT, UNIT_INFO, 7, 0xFF, 0xFF, 0xFF, 0xFF]
            ),
            [0x52, 0x11, 0x0E, STABLE, UNIT, UNIT_INFO, 7, PANEL, 0x00, 0x19, 0x58]
        );
        let events = command(
            &mut a,
            &[
                STATUS,
                PANEL,
                VENDOR_DEPENDENT,
                0x00,
                0x19,
                0x58,
                GET_CAPABILITIES,
                0,
                0,
                1,
                EVENTS_SUPPORTED,
            ],
        );
        assert_eq!(
            &events[3..],
            [
                STABLE,
                PANEL,
                VENDOR_DEPENDENT,
                0x00,
                0x19,
                0x58,
                GET_CAPABILITIES,
                0,
                0,
                3,
                EVENTS_SUPPORTED,
                1,
                EVENT_VOLUME_CHANGED
            ]
        );
        // Another profile's PID.
        assert_eq!(
            a.receive(&[0x50, 0x11, 0x0F, STATUS]).unwrap(),
            [0x53, 0x11, 0x0F]
        );
    }

    #[test]
    fn absolute_volume_is_set_watched_and_stepped() {
        let mut a = Avrcp::default();
        let set = command(
            &mut a,
            &[
                CONTROL,
                PANEL,
                VENDOR_DEPENDENT,
                0x00,
                0x19,
                0x58,
                SET_ABSOLUTE_VOLUME,
                0,
                0,
                1,
                0x40,
            ],
        );
        assert_eq!(&set[3..4], [ACCEPTED]);
        assert_eq!(set.last(), Some(&0x40));
        let interim = command(
            &mut a,
            &[
                NOTIFY,
                PANEL,
                VENDOR_DEPENDENT,
                0x00,
                0x19,
                0x58,
                REGISTER_NOTIFICATION,
                0,
                0,
                5,
                EVENT_VOLUME_CHANGED,
                0,
                0,
                0,
                0,
            ],
        );
        assert_eq!(interim[3], INTERIM);
        assert_eq!(&interim[interim.len() - 2..], [EVENT_VOLUME_CHANGED, 0x40]);
        assert!(a.absolute_volume());
        let changed = a.step_volume(true).unwrap();
        assert_eq!(
            (changed[0], changed[3]),
            (0x52, CHANGED),
            "on the notification's label"
        );
        assert_eq!(&changed[changed.len() - 2..], [EVENT_VOLUME_CHANGED, 0x48]);
        // The next change waits until the host registers again, whose answer has it.
        assert!(a.step_volume(true).is_none());
        assert!(a.absolute_volume(), "the volume is still kept here");
        let interim = command(
            &mut a,
            &[
                NOTIFY,
                PANEL,
                VENDOR_DEPENDENT,
                0x00,
                0x19,
                0x58,
                REGISTER_NOTIFICATION,
                0,
                0,
                5,
                EVENT_VOLUME_CHANGED,
                0,
                0,
                0,
                0,
            ],
        );
        assert_eq!(interim.last(), Some(&0x50));
        a.closed();
        assert!(!a.absolute_volume());
    }

    #[test]
    fn a_button_is_a_press_and_a_release() {
        let mut a = Avrcp::default();
        assert_eq!(
            a.pass_through(PLAY, true),
            [0x00, 0x11, 0x0E, CONTROL, PANEL, PASS_THROUGH, PLAY, 0]
        );
        assert_eq!(
            a.pass_through(PLAY, false),
            [
                0x10,
                0x11,
                0x0E,
                CONTROL,
                PANEL,
                PASS_THROUGH,
                PLAY | 0x80,
                0
            ]
        );
        assert!(a
            .receive(&[0x02, 0x11, 0x0E, ACCEPTED, PANEL, PASS_THROUGH, PLAY, 0])
            .is_none());
        assert!(a
            .receive(&[0x12, 0x11, 0x0E, REJECTED, PANEL, PASS_THROUGH, PAUSE, 0])
            .is_none());
        assert_eq!(a.observed()["buttons_accepted"], 1);
        assert_eq!(a.observed()["refused"], "0x46");
    }
}
