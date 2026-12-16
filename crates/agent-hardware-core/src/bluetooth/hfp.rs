//! The Hands-Free Profile's hands-free unit (HFP 1.8): the earbuds' side of calls. The host is
//! the audio gateway (AG) and opens the RFCOMM channel; the earbuds then set up the Service
//! Level Connection with AT commands (§4.2), and afterwards follow the AG's indicators (a call,
//! an incoming call, a held call), answer and hang up with the hook, and report their battery.
//!
//! Commands go one at a time: each waits for the AG's OK or ERROR before the next is sent
//! (§4.34.1). Voice itself goes over SCO, which the AG sets up; see the controller.

use super::rfcomm::Rfcomm;
use crate::{Error, ErrorCode, HeadsetButton, Inbox, PeripheralBattery, Result};
use serde_json::{json, Value};
use std::collections::VecDeque;

/// The HF's supported features (AT+BRSF, §4.34.2): CLI presentation (bit 2), remote volume
/// control (bit 4) and HF indicators (bit 8). No codec negotiation, so voice is CVSD; no
/// three-way calling, echo cancelling or voice recognition.
const HF_FEATURES: u32 = 1 << 2 | 1 << 4 | 1 << 8;
/// The same features as the SDP record gives them (§6.3.2): CLI (bit 2), remote volume (bit 4).
pub const SDP_FEATURES: u16 = 1 << 2 | 1 << 4;
/// The AG's HF indicators feature bit (+BRSF, §4.34.2).
const AG_HF_INDICATORS: u32 = 1 << 10;
/// The Battery Level HF indicator (Assigned Numbers §6.4).
const BATTERY_INDICATOR: u8 = 2;

/// Gains run 0 to 15 (§4.29). Earbuds start at a middle volume.
const MAX_GAIN: u8 = 15;
const START_GAIN: u8 = 10;

/// Where the Service Level Connection stands (§4.2.1): each step is a command sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The RFCOMM channel is not open.
    Closed,
    Features,
    IndicatorNames,
    IndicatorValues,
    EventReporting,
    EnableIndicators,
    SupportedIndicators,
    EnabledIndicators,
    Connected,
}

/// How the battery reaches the AG: HFP's own indicator, or Apple's accessory command, which
/// hosts take from earbuds whose AG has no HF indicators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BatteryWay {
    None,
    Indicator,
    Apple,
}

#[derive(Debug)]
pub struct Hfp {
    rfcomm: Rfcomm,
    inbox: Inbox,
    step: Step,
    /// The command sent and not yet answered, and those waiting their turn.
    waiting: Option<String>,
    queue: VecDeque<String>,
    ag_features: u32,
    /// The AG's indicators, by name, in its order (+CIND).
    indicators: Vec<(String, u8)>,
    /// Whether the AG takes the battery indicator: it lists it, and has it enabled.
    battery_indicator: bool,
    battery_way: BatteryWay,
    battery: Option<PeripheralBattery>,
    speaker_gain: u8,
    mic_gain: u8,
    muted: bool,
    rings: u32,
    caller: Option<String>,
    /// The last command the AG refused.
    refused: Option<String>,
}

impl Hfp {
    /// A hands-free unit on RFCOMM `channel`, with this battery if the earbuds have one.
    pub fn new(channel: u8, battery: Option<PeripheralBattery>) -> Self {
        Hfp {
            rfcomm: Rfcomm::new(channel),
            inbox: Inbox::default(),
            step: Step::Closed,
            waiting: None,
            queue: VecDeque::new(),
            ag_features: 0,
            indicators: Vec::new(),
            battery_indicator: false,
            battery_way: BatteryWay::None,
            battery,
            speaker_gain: START_GAIN,
            mic_gain: START_GAIN,
            muted: false,
            rings: 0,
            caller: None,
            refused: None,
        }
    }

    pub fn channel(&self) -> u8 {
        self.rfcomm.channel()
    }

    /// Whether the Service Level Connection is up.
    pub fn connected(&self) -> bool {
        self.step == Step::Connected
    }

    /// Connected, for tests of what needs it, without an AG to say its part.
    #[cfg(test)]
    pub fn assume_connected(&mut self) {
        self.step = Step::Connected;
    }

    pub fn muted(&self) -> bool {
        self.muted
    }

    fn indicator(&self, name: &str) -> u8 {
        self.indicators
            .iter()
            .find(|(n, _)| n == name)
            .map_or(0, |(_, v)| *v)
    }

    /// One RFCOMM frame from the AG: the frames to answer with, AT commands among them.
    pub fn receive(&mut self, frame: &[u8]) -> Vec<Vec<u8>> {
        let was_open = self.rfcomm.connected();
        let mut out = self.rfcomm.receive(frame, &mut self.inbox);
        if !was_open && self.rfcomm.connected() {
            // The channel just opened: the HF starts the Service Level Connection (§4.2.1.1).
            self.step = Step::Features;
            self.queue.clear();
            self.waiting = None;
            self.queue.push_back(format!("AT+BRSF={HF_FEATURES}"));
        }
        if was_open && !self.rfcomm.connected() {
            // Only the channel closed: the host may open it again on the same multiplexer.
            self.hang_up();
        }
        while let Some(end) = self
            .inbox
            .unread()
            .iter()
            .position(|b| *b == b'\r' || *b == b'\n')
        {
            let line = String::from_utf8_lossy(&self.inbox.unread()[..end])
                .trim()
                .to_string();
            self.inbox.consume(end + 1);
            if !line.is_empty() {
                self.line(&line);
            }
        }
        out.extend(self.next());
        out
    }

    /// The RFCOMM channel or the link closed.
    pub fn closed(&mut self) {
        self.rfcomm.closed();
        self.hang_up();
    }

    /// The Service Level Connection ended, with what the AG had said over it.
    fn hang_up(&mut self) {
        self.step = Step::Closed;
        self.waiting = None;
        self.queue.clear();
        self.indicators.clear();
        self.battery_indicator = false;
        self.battery_way = BatteryWay::None;
    }

    /// One line from the AG: a result code, or an unsolicited one.
    fn line(&mut self, line: &str) {
        if line == "OK" || line == "ERROR" || line.starts_with("+CME ERROR") {
            let ok = line == "OK";
            if let Some(command) = self.waiting.take() {
                if !ok {
                    self.refused = Some(command.clone());
                }
                self.answered(&command, ok);
            }
            return;
        }
        let (name, value) = line
            .split_once(':')
            .or_else(|| line.split_once('='))
            .map_or((line, ""), |(n, v)| (n.trim(), v.trim()));
        match name {
            "+BRSF" => self.ag_features = value.parse().unwrap_or(0),
            // The test form lists names and ranges, the read form values (§4.34.2).
            "+CIND" if value.starts_with('(') => {
                self.indicators = value
                    .split("(\"")
                    .skip(1)
                    .filter_map(|s| s.split('"').next())
                    .map(|n| (n.to_string(), 0))
                    .collect();
            }
            "+CIND" => {
                for (i, v) in value.split(',').enumerate() {
                    if let (Some(ind), Ok(v)) = (self.indicators.get_mut(i), v.trim().parse()) {
                        ind.1 = v;
                    }
                }
            }
            "+CIEV" => {
                let mut parts = value.split(',').map(|p| p.trim().parse::<usize>().ok());
                if let (Some(Some(index)), Some(Some(v))) = (parts.next(), parts.next()) {
                    if let Some(ind) = index
                        .checked_sub(1)
                        .and_then(|i| self.indicators.get_mut(i))
                    {
                        ind.1 = v as u8;
                    }
                }
                if self.indicator("callsetup") != 1 {
                    self.caller = None;
                }
            }
            // +BIND's test form lists the indicators the AG takes; its read form says which
            // are enabled (§4.36.1).
            "+BIND" if value.starts_with('(') => {
                self.battery_indicator = value
                    .trim_matches(|c| c == '(' || c == ')')
                    .split(',')
                    .any(|v| v.trim() == "2");
            }
            "+BIND" => {
                let mut parts = value.split(',').map(str::trim);
                if parts.next() == Some("2") {
                    self.battery_indicator = parts.next() == Some("1");
                }
            }
            "RING" => self.rings += 1,
            "+CLIP" => self.caller = value.split('"').nth(1).map(str::to_string),
            "+VGS" => {
                self.speaker_gain = value
                    .parse::<u8>()
                    .unwrap_or(self.speaker_gain)
                    .min(MAX_GAIN)
            }
            "+VGM" => self.mic_gain = value.parse::<u8>().unwrap_or(self.mic_gain).min(MAX_GAIN),
            // Apple's answer to AT+XAPL: the AG takes accessory reports.
            "+XAPL" => self.battery_way = BatteryWay::Apple,
            // In-band ringing, codec selection and anything else: nothing to do.
            _ => {}
        }
    }

    /// The AG answered `command`: move the Service Level Connection on.
    fn answered(&mut self, command: &str, ok: bool) {
        let next = match self.step {
            Step::Features => Some((Step::IndicatorNames, "AT+CIND=?".to_string())),
            Step::IndicatorNames => Some((Step::IndicatorValues, "AT+CIND?".to_string())),
            Step::IndicatorValues => Some((Step::EventReporting, "AT+CMER=3,0,0,1".to_string())),
            // HF indicators, when both sides have them (§4.2.1.4).
            Step::EventReporting if self.ag_features & AG_HF_INDICATORS != 0 => Some((
                Step::EnableIndicators,
                format!("AT+BIND={BATTERY_INDICATOR}"),
            )),
            Step::EnableIndicators => Some((Step::SupportedIndicators, "AT+BIND=?".to_string())),
            Step::SupportedIndicators => Some((Step::EnabledIndicators, "AT+BIND?".to_string())),
            Step::EventReporting | Step::EnabledIndicators => {
                self.step = Step::Connected;
                self.established();
                None
            }
            Step::Connected => {
                if command.starts_with("AT+XAPL") && ok {
                    self.battery_way = BatteryWay::Apple;
                    self.report_battery();
                }
                None
            }
            Step::Closed => None,
        };
        if let Some((step, command)) = next {
            self.step = step;
            self.queue.push_back(command);
        }
    }

    /// The Service Level Connection is up: caller ID, the gains, and the battery.
    fn established(&mut self) {
        self.queue.push_back("AT+CLIP=1".to_string());
        self.queue
            .push_back(format!("AT+VGS={}", self.speaker_gain));
        self.queue.push_back(format!("AT+VGM={}", self.mic_gain));
        if self.battery.is_none() {
            return;
        }
        if self.battery_indicator {
            self.battery_way = BatteryWay::Indicator;
            self.report_battery();
        } else {
            // Vendor 0x1209, product 0x0016, version 0100; feature bit 1, battery reporting.
            self.queue.push_back("AT+XAPL=1209-0016-0100,2".to_string());
        }
    }

    fn report_battery(&mut self) {
        let Some(b) = self.battery else { return };
        match self.battery_way {
            BatteryWay::Indicator => self
                .queue
                .push_back(format!("AT+BIEV={BATTERY_INDICATOR},{}", b.level)),
            // Level 0 to 9 (Apple's Accessory Design Guidelines, §31.1.2).
            BatteryWay::Apple => self.queue.push_back(format!(
                "AT+IPHONEACCEV=1,1,{}",
                (u32::from(b.level) * 9 + 50) / 100
            )),
            BatteryWay::None => {}
        }
    }

    /// The next command, if none is waiting for its answer.
    fn next(&mut self) -> Vec<Vec<u8>> {
        if self.waiting.is_some() || !self.rfcomm.connected() {
            return Vec::new();
        }
        let Some(command) = self.queue.pop_front() else {
            return Vec::new();
        };
        let frames = self.rfcomm.send(format!("{command}\r").as_bytes());
        self.waiting = Some(command);
        frames
    }

    /// The battery changed: tell the AG.
    pub fn set_battery(&mut self, battery: PeripheralBattery) -> Vec<Vec<u8>> {
        self.battery = Some(battery);
        if self.connected() {
            self.report_battery();
        }
        self.next()
    }

    /// A call button pressed (`down`) or released: what it did, and the frames for the AG.
    pub fn button(&mut self, button: HeadsetButton, down: bool) -> Result<(Value, Vec<Vec<u8>>)> {
        if !self.connected() {
            return Err(Error::new(ErrorCode::NotConnected, "no host has connected the earbuds' hands-free profile (HFP): connect them from the host first"));
        }
        let (call, setup, held) = (
            self.indicator("call"),
            self.indicator("callsetup"),
            self.indicator("callheld"),
        );
        let command = match (button, down) {
            // Off hook: answer the incoming call, or call the last number back (§4.13, §4.20).
            (HeadsetButton::Hook, true) if setup == 1 => Some("ATA"),
            (HeadsetButton::Hook, true) if call == 0 && setup == 0 => Some("AT+BLDN"),
            // On hook: end the call, or the call being made (§4.15).
            (HeadsetButton::Hook, false) if call == 1 || setup >= 2 => Some("AT+CHUP"),
            // Flash swaps the active and the held call (§4.22).
            (HeadsetButton::Flash, true) if call == 1 || held > 0 => Some("AT+CHLD=2"),
            (HeadsetButton::Flash, true) => {
                return Err(Error::invalid("flash swaps calls, and there is no call"))
            }
            (HeadsetButton::Mute, true) => {
                // Earbuds mute their own microphone: the AG is not told (§4.28).
                self.muted = !self.muted;
                return Ok((json!({ "muted": self.muted }), Vec::new()));
            }
            _ => None,
        };
        let Some(command) = command else {
            return Ok((json!({ "sent": null }), Vec::new()));
        };
        self.queue.push_back(command.to_string());
        Ok((json!({ "sent": command }), self.next()))
    }

    /// A volume button during a call: the speaker gain steps, and the AG hears of it (§4.29.2).
    pub fn step_volume(&mut self, up: bool) -> Vec<Vec<u8>> {
        self.speaker_gain = if up {
            (self.speaker_gain + 1).min(MAX_GAIN)
        } else {
            self.speaker_gain.saturating_sub(1)
        };
        self.queue
            .push_back(format!("AT+VGS={}", self.speaker_gain));
        self.next()
    }

    /// The headset's lights, as a USB headset's host sets them: off hook during a call,
    /// ringing while one comes in, held while one is on hold.
    pub fn leds(&self) -> Value {
        json!({
            "off_hook": self.indicator("call") == 1,
            "ring": self.indicator("callsetup") == 1,
            "mute": self.muted,
            "hold": self.indicator("callheld") > 0,
        })
    }

    pub fn observed(&self) -> Value {
        let step = match self.step {
            Step::Closed => "closed",
            Step::Connected => "connected",
            _ => "connecting",
        };
        json!({
            "state": step,
            "indicators": self.indicators.iter().map(|(n, v)| (n.clone(), json!(v))).collect::<serde_json::Map<_, _>>(),
            "speaker_gain": self.speaker_gain,
            "mic_gain": self.mic_gain,
            "muted": self.muted,
            "rings": self.rings,
            "caller": self.caller,
            "battery_reports": match self.battery_way {
                BatteryWay::None => None,
                BatteryWay::Indicator => Some("hf-indicator"),
                BatteryWay::Apple => Some("apple"),
            },
            "refused": self.refused,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bluetooth::rfcomm_check;

    /// An AG that opens RFCOMM channel 1 (DLCI 2) without credit-based flow control.
    fn open(h: &mut Hfp) -> Vec<String> {
        let sabm = |dlci: u8| {
            let head = [dlci << 2 | 0b11, 0x3F, 0x01];
            [&head[..], &[rfcomm_check(&head)]].concat()
        };
        h.receive(&sabm(0));
        commands(h.receive(&sabm(2)))
    }

    /// What the AG says, as one UIH frame on DLCI 2.
    fn ag(h: &mut Hfp, text: &str) -> Vec<String> {
        let head = [2 << 2 | 0b11, 0xEF];
        let mut f = head.to_vec();
        f.push((text.len() as u8) << 1 | 1);
        f.extend_from_slice(text.as_bytes());
        f.push(rfcomm_check(&head));
        commands(h.receive(&f))
    }

    /// The AT commands among the frames the HF sent.
    fn commands(frames: Vec<Vec<u8>>) -> Vec<String> {
        frames
            .iter()
            .filter(|f| f[0] >> 2 == 2 && f[1] & !0x10 == 0xEF)
            .map(|f| {
                String::from_utf8_lossy(&f[3..f.len() - 1])
                    .trim()
                    .to_string()
            })
            .collect()
    }

    /// The Service Level Connection with an AG that has HF indicators.
    fn connect(h: &mut Hfp) {
        assert_eq!(open(h), ["AT+BRSF=276"]);
        assert_eq!(ag(h, "\r\n+BRSF: 1639\r\n\r\nOK\r\n"), ["AT+CIND=?"]);
        assert_eq!(ag(h, "\r\n+CIND: (\"service\",(0,1)),(\"call\",(0,1)),(\"callsetup\",(0-3)),(\"callheld\",(0-2))\r\n\r\nOK\r\n"), ["AT+CIND?"]);
        assert_eq!(
            ag(h, "\r\n+CIND: 1,0,0,0\r\n\r\nOK\r\n"),
            ["AT+CMER=3,0,0,1"]
        );
        assert_eq!(ag(h, "\r\nOK\r\n"), ["AT+BIND=2"]);
        assert_eq!(ag(h, "\r\nOK\r\n"), ["AT+BIND=?"]);
        assert_eq!(ag(h, "\r\n+BIND: (1,2)\r\n\r\nOK\r\n"), ["AT+BIND?"]);
        assert_eq!(
            ag(h, "\r\n+BIND: 1,1\r\n+BIND: 2,1\r\n\r\nOK\r\n"),
            ["AT+CLIP=1"]
        );
        assert!(h.connected());
    }

    #[test]
    fn the_service_level_connection_comes_up_and_reports_the_battery() {
        let mut h = Hfp::new(
            1,
            Some(PeripheralBattery {
                level: 80,
                plugged: false,
                charging: false,
            }),
        );
        connect(&mut h);
        assert_eq!(ag(&mut h, "\r\nOK\r\n"), ["AT+VGS=10"]);
        assert_eq!(ag(&mut h, "\r\nOK\r\n"), ["AT+VGM=10"]);
        assert_eq!(ag(&mut h, "\r\nOK\r\n"), ["AT+BIEV=2,80"]);
        assert_eq!(ag(&mut h, "\r\nOK\r\n"), Vec::<String>::new());
        assert_eq!(
            commands(h.set_battery(PeripheralBattery {
                level: 40,
                plugged: false,
                charging: false
            })),
            ["AT+BIEV=2,40"]
        );
        assert_eq!(h.observed()["battery_reports"], "hf-indicator");
    }

    #[test]
    fn without_hf_indicators_the_battery_goes_the_apple_way() {
        let mut h = Hfp::new(1, Some(PeripheralBattery::default()));
        open(&mut h);
        // An AG without HF indicators (bit 10).
        ag(&mut h, "\r\n+BRSF: 615\r\n\r\nOK\r\n");
        ag(
            &mut h,
            "\r\n+CIND: (\"call\",(0,1)),(\"callsetup\",(0-3))\r\n\r\nOK\r\n",
        );
        ag(&mut h, "\r\n+CIND: 0,0\r\n\r\nOK\r\n");
        assert_eq!(ag(&mut h, "\r\nOK\r\n"), ["AT+CLIP=1"]);
        ag(&mut h, "\r\nOK\r\n");
        ag(&mut h, "\r\nOK\r\n");
        assert_eq!(ag(&mut h, "\r\nOK\r\n"), ["AT+XAPL=1209-0016-0100,2"]);
        assert_eq!(
            ag(&mut h, "\r\n+XAPL=iPhone,2\r\n\r\nOK\r\n"),
            ["AT+IPHONEACCEV=1,1,9"]
        );
    }

    #[test]
    fn the_hook_answers_and_hangs_up() {
        let mut h = Hfp::new(1, None);
        connect(&mut h);
        for _ in 0..3 {
            ag(&mut h, "\r\nOK\r\n");
        }
        // An incoming call.
        ag(
            &mut h,
            "\r\n+CIEV: 3,1\r\n\r\nRING\r\n\r\n+CLIP: \"+15550100\",145\r\n",
        );
        assert_eq!(h.leds()["ring"], true);
        assert_eq!(h.observed()["caller"], "+15550100");
        let (done, frames) = h.button(HeadsetButton::Hook, true).unwrap();
        assert_eq!(
            (done["sent"].as_str(), commands(frames)),
            (Some("ATA"), vec!["ATA".to_string()])
        );
        ag(&mut h, "\r\nOK\r\n\r\n+CIEV: 2,1\r\n\r\n+CIEV: 3,0\r\n");
        assert_eq!(
            (h.leds()["off_hook"].as_bool(), h.leds()["ring"].as_bool()),
            (Some(true), Some(false))
        );
        let (_, frames) = h.button(HeadsetButton::Hook, false).unwrap();
        assert_eq!(commands(frames), ["AT+CHUP"]);
        // Mute is the earbuds' own.
        assert_eq!(
            h.button(HeadsetButton::Mute, true).unwrap().0["muted"],
            true
        );
        assert!(h.muted());
    }

    #[test]
    fn the_channel_opens_again_on_the_same_multiplexer() {
        let mut h = Hfp::new(1, None);
        connect(&mut h);
        let frame = |control: u8| {
            let head = [2 << 2 | 0b11, control, 0x01];
            [&head[..], &[rfcomm_check(&head)]].concat()
        };
        // DISC on the channel alone, then SABM on it: UA both times, and the AT commands again.
        assert_eq!(h.receive(&frame(0x53))[0][1], 0x73);
        assert!(!h.connected());
        let opened = h.receive(&frame(0x3F));
        assert_eq!(opened[0][1], 0x73, "UA, not DM");
        assert_eq!(commands(opened), ["AT+BRSF=276"]);
    }

    #[test]
    fn buttons_wait_for_the_service_level_connection() {
        let mut h = Hfp::new(1, None);
        assert_eq!(
            h.button(HeadsetButton::Hook, true).unwrap_err().code,
            ErrorCode::NotConnected
        );
    }
}
