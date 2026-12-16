//! A USB headset: one composite device with the audio class's earphones and microphone, and a
//! HID interface for the call controls, as a wired or dongle headset is.
//!
//! - Interface 0 is audio control (UAC 1.0). Two paths run through it. The earphones are a
//!   USB streaming input terminal, a feature unit and a Headset output terminal. The
//!   microphone is a Headset input terminal, a feature unit and a USB streaming output
//!   terminal. Headset (0x0402, USB Audio Terminal Types 1.0 §2.4) is the bi-directional
//!   terminal type, so each Headset terminal names the other as its associated terminal.
//!   Windows names the endpoints "Headset Earphone" and "Headset Microphone" from it, and
//!   Linux's snd-usb-audio names the mixer controls "Headset".
//! - Interfaces 1 and 2 stream 48 kHz 16-bit PCM: stereo out to the earphones on an adaptive
//!   OUT endpoint, as the [`crate::speaker`] does, and mono in from the microphone on an
//!   asynchronous IN endpoint, as the [`crate::uac`] microphone does. Each keeps its stream in
//!   the same [`Playback`] or [`Capture`] those devices use.
//! - Interface 3 is HID. Report 1 is the Telephony page's Headset collection (HID Usage
//!   Tables 1.5 §14): Hook Switch and Flash as levels, and Phone Mute as a relative control,
//!   which hosts take as one toggle per press. Its output carries the LEDs the host lights
//!   (LED page §11): Off-Hook, Ring, Mute and Hold, which Teams and Zoom drive. Report 2 is
//!   a Consumer Control collection (§15): Volume Increment, Volume Decrement and Play/Pause.
//!   A headset plugged `--battery` also has report [`hid::BATTERY_REPORT_ID`] in the
//!   Telephony collection, as [`hid::battery_items`] lays it out.
//!
//! A composite device with class 0 needs no interface association: snd-usb-audio and
//! Windows' usbaudio take the audio control interface and the streaming interfaces its header
//! names, and the HID driver takes interface 3, as with a real headset.

use crate::descriptors::{self, Identity};
use crate::hid;
use crate::hid_reports::{
    class_request, Items, ReportKind, ReportRequest, APPLICATION, CONST_VAR, DATA_VAR,
};
use crate::server::{standard, ControlReply, Function, Setup};
use crate::speaker::{Playback, SpeakerView};
use crate::uac::{self, Capture, FeatureUnit, MicrophoneView};
use agent_hardware_core::{
    AudioSink, HeadsetButton, PeripheralBattery, Recorder, Recording, Sound, SPEAKER_CHANNELS,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;

const CONTROL_INTERFACE: u16 = 0;
const SPEAKER_INTERFACE: u16 = 1;
const MIC_INTERFACE: u16 = 2;
const HID_INTERFACE: u16 = 3;

const SPEAKER_EP: u8 = 1;
const MIC_EP: u8 = 2;
const HID_EP: u8 = 3;

// Terminal and unit ids: the earphone path, then the microphone path.
const SPEAKER_IN: u8 = 1;
const SPEAKER_UNIT: u8 = 2;
const EARPHONES: u8 = 3;
const MICROPHONE: u8 = 4;
const MIC_UNIT: u8 = 5;
const MIC_OUT: u8 = 6;

/// The Telephony collection's report: hook switch, flash and phone mute in, the LEDs out.
pub const TELEPHONY_REPORT_ID: u8 = 1;
/// The Consumer Control collection's report: volume up and down, play/pause.
pub const CONSUMER_REPORT_ID: u8 = 2;

// Bits of the Telephony input report.
const HOOK: u8 = 1 << 0;
const FLASH: u8 = 1 << 1;
const MUTE: u8 = 1 << 2;
// Bits of the Consumer input report.
const VOLUME_UP: u8 = 1 << 0;
const VOLUME_DOWN: u8 = 1 << 1;
const PLAY_PAUSE: u8 = 1 << 2;

/// Input and Output main item flags for a relative variable (HID 1.11 §6.2.2.5, bit 2).
const DATA_VAR_REL: u8 = 0x06;

/// The report descriptor: the Telephony collection (with the battery's report where the
/// headset has one) and the Consumer Control collection.
pub fn report_descriptor(battery: bool) -> Vec<u8> {
    let mut d = Items::default();
    d.usage_page(0x0B).usage(0x05).collection(APPLICATION); // Telephony, Headset
    d.report_id(TELEPHONY_REPORT_ID).logical(0, 1);
    // Hook Switch (0x20) and Flash (0x21): levels the host reads.
    d.usage(0x20).usage(0x21).fields(1, 2).input(DATA_VAR);
    // Phone Mute (0x2F): relative, one toggle per press. The host counts every report that
    // has the bit set as another press (HID 1.11 §5.6: a relative value is a change), and
    // Linux turns each one into a KEY_MICMUTE press and release (hid-input,
    // HID_MAIN_ITEM_RELATIVE). So only the report for mute going down sets it: `reports`.
    d.usage(0x2F).fields(1, 1).input(DATA_VAR_REL);
    d.fields(1, 5).input(CONST_VAR);
    // LEDs (page 0x08): Off-Hook (0x17), Ring (0x18), Mute (0x09), Hold (0x20).
    d.usage_page(0x08)
        .usage(0x17)
        .usage(0x18)
        .usage(0x09)
        .usage(0x20)
        .fields(1, 4)
        .output(DATA_VAR);
    d.fields(1, 4).output(CONST_VAR);
    if battery {
        hid::battery_items(&mut d);
    }
    d.end();
    d.usage_page(0x0C).usage(0x01).collection(APPLICATION); // Consumer, Consumer Control
    d.report_id(CONSUMER_REPORT_ID).logical(0, 1);
    // Volume Increment (0xE9), Volume Decrement (0xEA), Play/Pause (0xCD).
    d.usage(0xE9)
        .usage(0xEA)
        .usage(0xCD)
        .fields(1, 3)
        .input(DATA_VAR);
    d.fields(1, 5).input(CONST_VAR);
    d.end();
    d.0
}

/// The two input reports that describe the buttons held: Telephony, then Consumer. Phone
/// Mute is relative, so it is never a level: holding it sets no bit. `push_button` adds the
/// bit to the one report that presses it.
pub fn reports(held: &BTreeSet<HeadsetButton>) -> [Vec<u8>; 2] {
    let (mut telephony, mut consumer) = (0u8, 0u8);
    for &b in held {
        match b {
            HeadsetButton::Hook => telephony |= HOOK,
            HeadsetButton::Flash => telephony |= FLASH,
            HeadsetButton::Mute => {}
            HeadsetButton::VolumeUp => consumer |= VOLUME_UP,
            HeadsetButton::VolumeDown => consumer |= VOLUME_DOWN,
            HeadsetButton::PlayPause => consumer |= PLAY_PAUSE,
        }
    }
    [
        vec![TELEPHONY_REPORT_ID, telephony],
        vec![CONSUMER_REPORT_ID, consumer],
    ]
}

/// Which report carries `button`.
fn report_of(button: HeadsetButton) -> u8 {
    match button {
        HeadsetButton::Hook | HeadsetButton::Flash | HeadsetButton::Mute => TELEPHONY_REPORT_ID,
        HeadsetButton::VolumeUp | HeadsetButton::VolumeDown | HeadsetButton::PlayPause => {
            CONSUMER_REPORT_ID
        }
    }
}

/// The device and configuration descriptors, for a headset with `report_descriptor_len`
/// bytes of HID report descriptor.
pub fn descriptors(identity: &Identity, report_descriptor_len: u16) -> (Vec<u8>, Vec<u8>) {
    let device = descriptors::device(identity, 64, 0, 0, 0);
    let channels = SPEAKER_CHANNELS as u8;
    let units = [
        uac::input_terminal(SPEAKER_IN, uac::USB_STREAMING, 0, channels, 0x0003),
        uac::feature_unit(SPEAKER_UNIT, SPEAKER_IN, channels),
        uac::output_terminal(EARPHONES, uac::HEADSET, MICROPHONE, SPEAKER_UNIT),
        uac::input_terminal(MICROPHONE, uac::HEADSET, EARPHONES, 1, 0),
        uac::feature_unit(MIC_UNIT, MICROPHONE, 1),
        uac::output_terminal(MIC_OUT, uac::USB_STREAMING, 0, MIC_UNIT),
    ]
    .concat();
    let mut body = uac::control_interface(&[SPEAKER_INTERFACE as u8, MIC_INTERFACE as u8], &units);
    // Adaptive OUT and asynchronous IN, as the speaker and the microphone stream.
    body.extend(uac::streaming_interface(
        SPEAKER_INTERFACE as u8,
        SPEAKER_IN,
        channels,
        SPEAKER_EP,
        0x09,
    ));
    body.extend(uac::streaming_interface(
        MIC_INTERFACE as u8,
        MIC_OUT,
        1,
        0x80 | MIC_EP,
        0x05,
    ));
    // Interface 3: HID, no boot protocol, one interrupt IN endpoint polled every 4 ms; the
    // host sends the LEDs with SET_REPORT on endpoint 0.
    body.extend_from_slice(&[
        9,
        descriptors::DT_INTERFACE,
        HID_INTERFACE as u8,
        0,
        1,
        0x03,
        0,
        0,
        0,
    ]);
    body.extend_from_slice(&descriptors::hid_descriptor(report_descriptor_len));
    body.extend_from_slice(&[7, descriptors::DT_ENDPOINT, 0x80 | HID_EP, 0x03, 16, 0, 4]);
    (device, uac::configuration(4, &body))
}

/// The LEDs the host lit, from its last Telephony output report.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Leds {
    pub off_hook: bool,
    pub ring: bool,
    pub mute: bool,
    pub hold: bool,
}

impl Leds {
    fn from_report(bits: u8) -> Self {
        Leds {
            off_hook: bits & 1 != 0,
            ring: bits & 2 != 0,
            mute: bits & 4 != 0,
            hold: bits & 8 != 0,
        }
    }
}

/// What the host has done with the headset, for `get`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeadsetView {
    pub configured: bool,
    pub speaker: SpeakerView,
    pub microphone: MicrophoneView,
    /// `None` until the host sends an output report.
    pub leds: Option<Leds>,
    /// HID input reports the host has taken.
    pub reports_delivered: u64,
}

struct Inner {
    configured: bool,
    playback: Playback,
    capture: Capture,
    /// The newest input report of each report ID, which GET_REPORT answers with.
    current: BTreeMap<u8, Vec<u8>>,
    queue: VecDeque<Vec<u8>>,
    leds: Option<Leds>,
    delivered: u64,
}

/// HID reports beyond this many waiting are a host that stopped polling; drop the oldest.
const MAX_QUEUED: usize = 256;

impl Inner {
    /// Queue `report` as it goes on the wire, led by its report ID. GET_REPORT answers with
    /// it from now on.
    fn queue(&mut self, report: Vec<u8>) {
        self.current.insert(report[0], report.clone());
        self.send(report);
    }

    /// Queue `report` for the interrupt endpoint only, leaving GET_REPORT's answer alone.
    fn send(&mut self, report: Vec<u8>) {
        if self.queue.len() >= MAX_QUEUED {
            self.queue.pop_front();
        }
        self.queue.push_back(report);
    }
}

pub struct UacHeadset {
    identity: Identity,
    device_descriptor: Vec<u8>,
    configuration: Vec<u8>,
    report_descriptor: Vec<u8>,
    battery: bool,
    inner: Mutex<Inner>,
    ready: Notify,
}

impl UacHeadset {
    /// A headset, with a battery of its own when `battery` is given.
    pub fn new(identity: Identity, battery: Option<PeripheralBattery>) -> Arc<Self> {
        let report_descriptor = report_descriptor(battery.is_some());
        let (device_descriptor, configuration) =
            descriptors(&identity, report_descriptor.len() as u16);
        let mut inner = Inner {
            configured: false,
            playback: Playback::default(),
            capture: Capture::default(),
            current: BTreeMap::new(),
            queue: VecDeque::new(),
            leds: None,
            delivered: 0,
        };
        for report in reports(&BTreeSet::new()) {
            inner.current.insert(report[0], report);
        }
        if let Some(battery) = battery {
            // The charge it has when plugged in; until the host takes it, GET_REPORT answers
            // with it, which is how Linux reads it first.
            inner.queue(hid::battery_report(&battery));
        }
        Arc::new(UacHeadset {
            identity,
            device_descriptor,
            configuration,
            report_descriptor,
            battery: battery.is_some(),
            inner: Mutex::new(inner),
            ready: Notify::new(),
        })
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    pub fn report_descriptor(&self) -> &[u8] {
        &self.report_descriptor
    }

    pub fn has_battery(&self) -> bool {
        self.battery
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn view(&self) -> HeadsetView {
        let s = self.lock();
        HeadsetView {
            configured: s.configured,
            speaker: s.playback.view(s.configured),
            microphone: s.capture.view(s.configured),
            leds: s.leds,
            reports_delivered: s.delivered,
        }
    }

    /// Queue the report that carries `button` going `down` or up, for the buttons `held` now.
    ///
    /// Phone Mute going down is the one report with the mute bit set. It is not kept for
    /// GET_REPORT, which would otherwise read as a second press. Mute going up sends nothing,
    /// because a relative field has no release.
    pub fn push_button(&self, button: HeadsetButton, down: bool, held: &BTreeSet<HeadsetButton>) {
        let id = report_of(button);
        let report = reports(held)
            .into_iter()
            .find(|r| r[0] == id)
            .expect("one report per id");
        let mut s = self.lock();
        match (button, down) {
            (HeadsetButton::Mute, true) => {
                let mut press = report.clone();
                press[1] |= MUTE;
                s.current.insert(id, report);
                s.send(press);
            }
            (HeadsetButton::Mute, false) => return,
            (
                HeadsetButton::Hook
                | HeadsetButton::Flash
                | HeadsetButton::VolumeUp
                | HeadsetButton::VolumeDown
                | HeadsetButton::PlayPause,
                _,
            ) => s.queue(report),
        }
        drop(s);
        self.ready.notify_one();
    }

    /// Queue the battery's report. Refused (false) for a headset plugged without a battery.
    pub fn push_battery(&self, battery: &PeripheralBattery) -> bool {
        if !self.battery {
            return false;
        }
        self.lock().queue(hid::battery_report(battery));
        self.ready.notify_one();
        true
    }

    /// GET_REPORT and SET_REPORT on the HID interface.
    fn report(&self, request: ReportRequest) -> ControlReply {
        let mut s = self.lock();
        match request {
            ReportRequest::Get {
                kind: ReportKind::Input,
                id,
            } => s
                .current
                .get(&id)
                .cloned()
                .map_or(ControlReply::Stall, ControlReply::Data),
            // The LEDs, after the report ID.
            ReportRequest::Set {
                kind: ReportKind::Output,
                id: TELEPHONY_REPORT_ID,
                data,
            } => {
                if let Some(&bits) = data.get(1) {
                    s.leds = Some(Leds::from_report(bits));
                }
                ControlReply::Ack
            }
            ReportRequest::Get {
                kind: ReportKind::Output | ReportKind::Feature,
                ..
            } => ControlReply::Stall,
            ReportRequest::Set {
                kind: ReportKind::Input | ReportKind::Output | ReportKind::Feature,
                ..
            } => ControlReply::Stall,
        }
    }

    /// A class request to the audio control interface: one of the two feature units.
    fn feature(&self, setup: Setup, data: &[u8]) -> ControlReply {
        let mut s = self.lock();
        let unit: &mut FeatureUnit = match setup.index.to_le_bytes()[1] {
            SPEAKER_UNIT => &mut s.playback.feature,
            MIC_UNIT => &mut s.capture.feature,
            _ => return ControlReply::Stall,
        };
        unit.request(setup, data)
    }
}

impl AudioSink for UacHeadset {
    fn play(&self, sound: Sound) {
        self.lock().capture.player.play(sound);
    }
}

impl Recorder for UacHeadset {
    fn start(&self) {
        self.lock().playback.tape.start(SPEAKER_CHANNELS);
    }

    fn stop(&self) -> Option<Recording> {
        self.lock().playback.tape.stop()
    }
}

impl Function for UacHeadset {
    fn control(&self, setup: Setup, data: &[u8]) -> ControlReply {
        const SET_CONFIGURATION: u8 = 0x09;
        const GET_INTERFACE: u8 = 0x0A;
        const SET_INTERFACE: u8 = 0x0B;
        let interface = setup.index & 0xFF;
        if setup.recipient() == 1 && interface == HID_INTERFACE {
            if let Some(reply) =
                class_request(setup, data, &self.report_descriptor, |r| self.report(r))
            {
                return reply;
            }
        }
        match (setup.kind(), setup.recipient(), setup.request) {
            (0, 0, SET_CONFIGURATION) => {
                let mut s = self.lock();
                s.configured = setup.value == 1;
                s.playback.set_streaming(false);
                s.capture.streaming = false;
                // A new host, or the same one starting over: the LEDs it set are gone, and
                // button reports it never took are stale. The battery's report stays, since
                // it is the charge now.
                s.leds = None;
                s.queue.retain(|r| r[0] == hid::BATTERY_REPORT_ID);
                ControlReply::Ack
            }
            (0, 1, SET_INTERFACE) if interface == SPEAKER_INTERFACE => {
                self.lock().playback.set_streaming(setup.value == 1);
                ControlReply::Ack
            }
            (0, 1, SET_INTERFACE) if interface == MIC_INTERFACE => {
                self.lock().capture.streaming = setup.value == 1;
                ControlReply::Ack
            }
            (0, 1, GET_INTERFACE) if interface == SPEAKER_INTERFACE => {
                ControlReply::Data(vec![self.lock().playback.streaming() as u8])
            }
            (0, 1, GET_INTERFACE) if interface == MIC_INTERFACE => {
                ControlReply::Data(vec![self.lock().capture.streaming as u8])
            }
            (1, 1, _) if interface == CONTROL_INTERFACE => self.feature(setup, data),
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
        if ep != HID_EP as u32 {
            return None;
        }
        let mut s = self.lock();
        let mut report = s.queue.pop_front()?;
        s.delivered += 1;
        report.truncate(max_len);
        Some(report)
    }

    fn unpoll_in(&self, ep: u32, report: Vec<u8>) {
        if ep != HID_EP as u32 {
            return;
        }
        let mut s = self.lock();
        s.queue.push_front(report);
        s.delivered -= 1;
    }

    fn has_in(&self, ep: u32) -> bool {
        ep == HID_EP as u32
    }

    fn ready(&self) -> &Notify {
        &self.ready
    }

    fn has_iso_in(&self, ep: u32) -> bool {
        ep == MIC_EP as u32
    }

    fn iso_in(&self, _ep: u32, lengths: &[u32]) -> Vec<Vec<u8>> {
        self.lock().capture.packets(lengths)
    }

    fn has_iso_out(&self, ep: u32) -> bool {
        ep == SPEAKER_EP as u32
    }

    fn iso_out(&self, _ep: u32, packets: &[&[u8]]) {
        self.lock().playback.take(packets);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::serve;
    use crate::server::testing::*;
    use crate::uac::{CS_ENDPOINT, CS_INTERFACE};
    use crate::usbip::{
        cmd_submit, cmd_submit_iso_in, cmd_submit_iso_out, HEADER_LEN, ISO_DESCRIPTOR_LEN,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
    use tokio::time::{timeout, Duration};

    fn identity() -> Identity {
        Identity {
            vendor_id: 0x1209,
            product_id: 0x0012,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "agent-hardware Headset".into(),
            serial: "AH-hs".into(),
        }
    }

    /// Every descriptor in `config`, as (type, subtype) with subtype 0 for standard ones.
    fn layout(config: &[u8]) -> Vec<(u8, u8)> {
        let mut kinds = Vec::new();
        let mut i = 0;
        while i < config.len() {
            let (len, kind) = (config[i] as usize, config[i + 1]);
            assert!(
                len >= 2 && i + len <= config.len(),
                "descriptor at {i} overruns"
            );
            kinds.push((
                kind,
                if kind >= CS_INTERFACE {
                    config[i + 2]
                } else {
                    0
                },
            ));
            i += len;
        }
        kinds
    }

    #[test]
    fn descriptor_layout() {
        let headset = UacHeadset::new(identity(), None);
        let config = &headset.configuration;
        assert_eq!(
            u16::from_le_bytes([config[2], config[3]]) as usize,
            config.len()
        );
        assert_eq!(config[4], 4, "four interfaces");
        let streaming = [
            (4, 0),
            (4, 0),
            (CS_INTERFACE, 1),
            (CS_INTERFACE, 2),
            (5, 0),
            (CS_ENDPOINT, 1),
        ];
        let mut want = vec![(2, 0), (4, 0), (CS_INTERFACE, 1)];
        want.extend([(CS_INTERFACE, 2), (CS_INTERFACE, 6), (CS_INTERFACE, 3)].repeat(2));
        want.extend(streaming.repeat(2));
        want.extend([(4, 0), (0x21, 0), (5, 0)]);
        assert_eq!(layout(config), want);
        // The AC header names both streaming interfaces, and its total covers the six units.
        let header = &config[18..28];
        assert_eq!((header[0], &header[7..10]), (10, &[2, 1, 2][..]));
        assert_eq!(
            u16::from_le_bytes([header[5], header[6]]),
            10 + 12 + 10 + 9 + 12 + 9 + 9
        );
        // Each Headset terminal names the other.
        let earphones = config
            .windows(9)
            .find(|d| d[1] == CS_INTERFACE && d[2] == 3 && d[3] == EARPHONES)
            .unwrap();
        assert_eq!(
            (
                u16::from_le_bytes([earphones[4], earphones[5]]),
                earphones[6]
            ),
            (uac::HEADSET, MICROPHONE)
        );
        let mic = config
            .windows(12)
            .find(|d| d[1] == CS_INTERFACE && d[2] == 2 && d[3] == MICROPHONE)
            .unwrap();
        assert_eq!(
            (u16::from_le_bytes([mic[4], mic[5]]), mic[6]),
            (uac::HEADSET, EARPHONES)
        );
        // The endpoints: speaker OUT 1 adaptive 192 bytes, microphone IN 2 asynchronous 96.
        let eps: Vec<&[u8]> = config
            .windows(4)
            .filter(|w| w[0] == 9 && w[1] == 5)
            .collect();
        assert_eq!(eps.len(), 2);
        assert_eq!(&eps[0][2..4], &[0x01, 0x09]);
        assert_eq!(&eps[1][2..4], &[0x82, 0x05]);
        let hid = &config[config.len() - 7..];
        assert_eq!(hid, &[7, 5, 0x83, 0x03, 16, 0, 4]);
    }

    #[test]
    fn report_descriptor_matches_the_reports() {
        for battery in [false, true] {
            let d = report_descriptor(battery);
            // Telephony Headset application, numbered from the start.
            assert_eq!(
                &d[..8],
                &[
                    0x05,
                    0x0B,
                    0x09,
                    0x05,
                    0xA1,
                    0x01,
                    0x85,
                    TELEPHONY_REPORT_ID
                ]
            );
            assert_eq!(
                d.windows(2).any(|w| w == [0x85, hid::BATTERY_REPORT_ID]),
                battery
            );
        }
        let mut held = BTreeSet::new();
        held.extend([
            HeadsetButton::Hook,
            HeadsetButton::Mute,
            HeadsetButton::VolumeDown,
        ]);
        // Mute is relative, so holding it is no level.
        assert_eq!(
            reports(&held),
            [
                vec![TELEPHONY_REPORT_ID, HOOK],
                vec![CONSUMER_REPORT_ID, VOLUME_DOWN]
            ]
        );
    }

    async fn start(headset: &Arc<UacHeadset>) -> DuplexStream {
        let (host, dev_end) = tokio::io::duplex(256 * 1024);
        tokio::spawn(serve(dev_end, headset.clone()));
        host
    }

    #[tokio::test]
    async fn buttons_go_out_and_leds_come_back() {
        let headset = UacHeadset::new(identity(), Some(PeripheralBattery::default()));
        let mut host = start(&headset).await;
        assert_eq!(
            control_out(&mut host, 1, [0, 9, 1, 0, 0, 0, 0, 0], &[])
                .await
                .status,
            0
        );
        // The report descriptor, from interface 3.
        let d = control_in(&mut host, 2, [0x81, 0x06, 0, 0x22, 3, 0, 255, 0])
            .await
            .data;
        assert_eq!(d, headset.report_descriptor());
        // The charge at plug, by GET_REPORT(input, 11).
        let battery = control_in(
            &mut host,
            3,
            [0xA1, 0x01, hid::BATTERY_REPORT_ID, 1, 3, 0, 8, 0],
        )
        .await
        .data;
        assert_eq!(battery, vec![hid::BATTERY_REPORT_ID, 100, 0]);

        // Off hook: the battery's report first, then the hook switch.
        let mut held = BTreeSet::from([HeadsetButton::Hook]);
        headset.push_button(HeadsetButton::Hook, true, &held);
        held.insert(HeadsetButton::VolumeUp);
        headset.push_button(HeadsetButton::VolumeUp, true, &held);
        let mut got = Vec::new();
        for seq in 4..7 {
            host.write_all(&cmd_submit(seq, true, HID_EP as u32, 16, [0; 8], &[]))
                .await
                .unwrap();
            got.push(reply_dir(&mut host, true).await.data);
        }
        assert_eq!(
            got,
            vec![
                vec![hid::BATTERY_REPORT_ID, 100, 0],
                vec![TELEPHONY_REPORT_ID, HOOK],
                vec![CONSUMER_REPORT_ID, VOLUME_UP]
            ]
        );

        // Teams lights Off-Hook and Mute: SET_REPORT(output, 1) to interface 3.
        assert_eq!(headset.view().leds, None);
        assert_eq!(
            control_out(
                &mut host,
                7,
                [0x21, 0x09, TELEPHONY_REPORT_ID, 2, 3, 0, 2, 0],
                &[TELEPHONY_REPORT_ID, 0b0101]
            )
            .await
            .status,
            0
        );
        assert_eq!(
            headset.view().leds,
            Some(Leds {
                off_hook: true,
                ring: false,
                mute: true,
                hold: false
            })
        );
        assert_eq!(headset.view().reports_delivered, 3);
    }

    #[tokio::test]
    async fn mute_presses_once_and_a_new_configuration_forgets_the_leds() {
        let headset = UacHeadset::new(identity(), None);
        let mut host = start(&headset).await;
        assert_eq!(
            control_out(&mut host, 1, [0, 9, 1, 0, 0, 0, 0, 0], &[])
                .await
                .status,
            0
        );

        // press mute+hook, then hold mute and press flash: mute down, hook down and up, mute
        // up, mute down, flash down and up. Only the two mute presses carry the mute bit.
        let mut held = BTreeSet::new();
        for (button, down) in [
            (HeadsetButton::Mute, true),
            (HeadsetButton::Hook, true),
            (HeadsetButton::Hook, false),
            (HeadsetButton::Mute, false),
            (HeadsetButton::Mute, true),
            (HeadsetButton::Flash, true),
            (HeadsetButton::Flash, false),
        ] {
            if down {
                held.insert(button);
            } else {
                held.remove(&button);
            }
            headset.push_button(button, down, &held);
        }
        let mut got = Vec::new();
        for seq in 2..8 {
            host.write_all(&cmd_submit(seq, true, HID_EP as u32, 16, [0; 8], &[]))
                .await
                .unwrap();
            got.push(reply_dir(&mut host, true).await.data[1]);
        }
        assert_eq!(got, vec![MUTE, HOOK, 0, MUTE, FLASH, 0]);
        // GET_REPORT(input, 1) reads the levels, without a press of mute in them.
        let current = control_in(
            &mut host,
            8,
            [0xA1, 0x01, TELEPHONY_REPORT_ID, 1, 3, 0, 8, 0],
        )
        .await
        .data;
        assert_eq!(current, vec![TELEPHONY_REPORT_ID, 0]);

        // The host sets the LEDs, and a button report waits; then it configures again.
        assert_eq!(
            control_out(
                &mut host,
                9,
                [0x21, 0x09, TELEPHONY_REPORT_ID, 2, 3, 0, 2, 0],
                &[TELEPHONY_REPORT_ID, 0b0101]
            )
            .await
            .status,
            0
        );
        headset.push_button(
            HeadsetButton::Hook,
            true,
            &BTreeSet::from([HeadsetButton::Hook]),
        );
        assert_eq!(
            control_out(&mut host, 10, [0, 9, 1, 0, 0, 0, 0, 0], &[])
                .await
                .status,
            0
        );
        assert_eq!(headset.view().leds, None);
        assert!(headset.lock().queue.is_empty());
    }

    #[tokio::test]
    async fn both_streams_run_with_their_own_controls() {
        let headset = UacHeadset::new(identity(), None);
        headset.play(Sound::Tone { hz: 1000.0 });
        let mut host = start(&headset).await;
        // Stream both ways: SET_INTERFACE(1, alt 1) and SET_INTERFACE(2, alt 1).
        assert_eq!(
            control_out(&mut host, 1, [0x01, 0x0B, 1, 0, 1, 0, 0, 0], &[])
                .await
                .status,
            0
        );
        assert_eq!(
            control_out(&mut host, 2, [0x01, 0x0B, 1, 0, 2, 0, 0, 0], &[])
                .await
                .status,
            0
        );
        // Mute the earphones' unit (2) and turn the microphone's (5) down 20 dB.
        assert_eq!(
            control_out(
                &mut host,
                3,
                [0x21, 0x01, 0, 1, 0, SPEAKER_UNIT, 1, 0],
                &[1]
            )
            .await
            .status,
            0
        );
        let v = (-20i16 * 256).to_le_bytes();
        assert_eq!(
            control_out(&mut host, 4, [0x21, 0x01, 0, 2, 0, MIC_UNIT, 2, 0], &v)
                .await
                .status,
            0
        );
        let view = headset.view();
        assert!(view.speaker.streaming && view.microphone.streaming);
        assert!(view.speaker.muted && !view.microphone.muted);
        assert_eq!(
            (view.speaker.volume_db, view.microphone.volume_db),
            (0.0, -20.0)
        );

        // The microphone hears the tone at a tenth of full scale.
        host.write_all(&cmd_submit_iso_in(
            5,
            MIC_EP as u32,
            &[uac::PACKET_BYTES as u32],
        ))
        .await
        .unwrap();
        let mut h = [0u8; HEADER_LEN];
        timeout(Duration::from_secs(2), host.read_exact(&mut h))
            .await
            .unwrap()
            .unwrap();
        let mut data = vec![0u8; u32::from_be_bytes([h[24], h[25], h[26], h[27]]) as usize];
        host.read_exact(&mut data).await.unwrap();
        let mut desc = [0u8; ISO_DESCRIPTOR_LEN];
        host.read_exact(&mut desc).await.unwrap();
        let peak = data
            .chunks(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .max()
            .unwrap();
        assert!((815..=825).contains(&peak), "peak {peak}");

        // The earphones record what plays, muted.
        headset.start();
        let packet = vec![0x40u8; crate::speaker::PACKET_BYTES];
        host.write_all(&cmd_submit_iso_out(6, SPEAKER_EP as u32, &[&packet]))
            .await
            .unwrap();
        timeout(Duration::from_secs(2), host.read_exact(&mut h))
            .await
            .unwrap()
            .unwrap();
        host.read_exact(&mut desc).await.unwrap();
        let r = headset.stop().unwrap();
        assert_eq!(r.frames(), 48);
        assert!(r.summary().silent);
        assert_eq!(headset.view().speaker.ms_received, 1);
    }
}
