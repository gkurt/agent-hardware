//! A USB Audio Class 1.0 microphone: 48 kHz mono 16-bit PCM over one isochronous endpoint,
//! with a feature unit for mute and volume.
//!
//! UAC 1.0 rather than 2.0: every OS's in-box driver takes it (Windows has had UAC 2.0 only
//! since Windows 10 1703), and a full-speed device needs nothing 2.0 adds. Audio streaming
//! must be isochronous (UAC 1.0 §3.7.2.1); [`crate::serve`] paces the transfers. Each 1 ms
//! packet carries exactly 48 samples, so the endpoint can be asynchronous with no feedback:
//! the host takes what each packet holds.
//!
//! The feature unit gives the OS a capture volume and mute switch (ALSA's "Mic Capture
//! Volume"). The microphone applies both to what it sends, as hardware gain would, and
//! reports them, so an agent can see what an app or the user set.

use crate::descriptors::{self, Identity};
use crate::server::{standard, ControlReply, Function, Setup};
use agent_hardware_core::{AudioSink, ClipProgress, Player, Sound, SAMPLE_RATE};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

const STREAM_EP: u8 = 1;
pub(crate) const AS_INTERFACE: u16 = 1;
pub(crate) const FEATURE_UNIT: u8 = 2;
/// Samples in one 1 ms packet.
const SAMPLES_PER_PACKET: usize = SAMPLE_RATE as usize / 1000;
pub(crate) const PACKET_BYTES: usize = SAMPLES_PER_PACKET * 2;

pub(crate) const CS_INTERFACE: u8 = 0x24;
pub(crate) const CS_ENDPOINT: u8 = 0x25;

/// Volume range in the 1/256 dB units of UAC 1.0 §5.2.2.4.3.2: -60 dB to 0 dB in 1 dB steps.
pub(crate) const VOLUME_MIN: i16 = -60 * 256;
pub(crate) const VOLUME_MAX: i16 = 0;
const VOLUME_RES: i16 = 256;

/// A feature unit with mute and volume on its master channel (§4.3.2.5), as the OS sets it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FeatureUnit {
    pub muted: bool,
    /// 1/256 dB.
    pub volume: i16,
}

impl Default for FeatureUnit {
    fn default() -> Self {
        FeatureUnit {
            muted: false,
            volume: VOLUME_MAX,
        }
    }
}

impl FeatureUnit {
    pub fn volume_db(&self) -> f32 {
        self.volume as f32 / 256.0
    }

    /// The linear gain the settings call for.
    pub fn gain(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            10f32.powf(self.volume_db() / 20.0)
        }
    }

    /// Scale one sample by `gain`.
    pub fn apply(gain: f32, v: i16) -> i16 {
        if gain == 1.0 {
            v
        } else {
            (v as f32 * gain).round() as i16
        }
    }

    /// A class request to the unit (§5.2.2.4): wValue is control selector and channel, wIndex
    /// unit and interface. Only the master channel (0) has controls.
    pub fn request(&mut self, setup: Setup, data: &[u8]) -> ControlReply {
        const SET_CUR: u8 = 0x01;
        const GET_CUR: u8 = 0x81;
        const GET_MIN: u8 = 0x82;
        const GET_MAX: u8 = 0x83;
        const GET_RES: u8 = 0x84;
        const MUTE: u8 = 0x01;
        const VOLUME: u8 = 0x02;
        let [channel, selector] = setup.value.to_le_bytes();
        if channel != 0 {
            return ControlReply::Stall;
        }
        let word = |v: i16| ControlReply::Data(v.to_le_bytes().to_vec());
        match (selector, setup.request) {
            (MUTE, GET_CUR) => ControlReply::Data(vec![self.muted as u8]),
            (MUTE, SET_CUR) if !data.is_empty() => {
                self.muted = data[0] != 0;
                ControlReply::Ack
            }
            (VOLUME, GET_CUR) => word(self.volume),
            (VOLUME, GET_MIN) => word(VOLUME_MIN),
            (VOLUME, GET_MAX) => word(VOLUME_MAX),
            (VOLUME, GET_RES) => word(VOLUME_RES),
            (VOLUME, SET_CUR) if data.len() >= 2 => {
                self.volume = i16::from_le_bytes([data[0], data[1]]).clamp(VOLUME_MIN, VOLUME_MAX);
                ControlReply::Ack
            }
            _ => ControlReply::Stall,
        }
    }
}

/// Terminal types (USB Audio Terminal Types 1.0 §2): what a terminal is, which is how an OS
/// names and classifies the endpoint behind it.
pub(crate) const USB_STREAMING: u16 = 0x0101;
pub(crate) const MICROPHONE: u16 = 0x0201;
pub(crate) const SPEAKER: u16 = 0x0301;
/// Bi-directional (§2.4): a headset's earphones and microphone, one terminal type for both
/// ends, each naming the other as its associated terminal.
pub(crate) const HEADSET: u16 = 0x0402;

/// An input terminal (§4.3.2.1): `channels` channels with spatial positions `config`.
pub(crate) fn input_terminal(
    id: u8,
    terminal_type: u16,
    assoc: u8,
    channels: u8,
    config: u16,
) -> Vec<u8> {
    let [t0, t1] = terminal_type.to_le_bytes();
    let [c0, c1] = config.to_le_bytes();
    vec![
        12,
        CS_INTERFACE,
        0x02,
        id,
        t0,
        t1,
        assoc,
        channels,
        c0,
        c1,
        0,
        0,
    ]
}

/// A feature unit (§4.3.2.5) fed by `source`: one-byte controls, mute and volume on the master
/// channel, nothing on each of its `channels`.
pub(crate) fn feature_unit(id: u8, source: u8, channels: u8) -> Vec<u8> {
    let mut d = vec![7 + channels + 1, CS_INTERFACE, 0x06, id, source, 1, 0x03];
    d.extend(std::iter::repeat_n(0, channels as usize));
    d.push(0);
    d
}

/// An output terminal (§4.3.2.2) fed by `source`.
pub(crate) fn output_terminal(id: u8, terminal_type: u16, assoc: u8, source: u8) -> Vec<u8> {
    let [t0, t1] = terminal_type.to_le_bytes();
    vec![9, CS_INTERFACE, 0x03, id, t0, t1, assoc, source, 0]
}

/// Interface 0, audio control, with no endpoints: the class-specific header (§4.3.2: ADC 1.0,
/// naming the `streaming` interfaces) and the terminals and units, concatenated.
pub(crate) fn control_interface(streaming: &[u8], units: &[u8]) -> Vec<u8> {
    let header_len = 8 + streaming.len();
    let total = (header_len + units.len()) as u16;
    let mut d = vec![9, descriptors::DT_INTERFACE, 0, 0, 0, 0x01, 0x01, 0, 0];
    d.extend_from_slice(&[header_len as u8, CS_INTERFACE, 0x01, 0x00, 0x01]);
    d.extend_from_slice(&total.to_le_bytes());
    d.push(streaming.len() as u8);
    d.extend_from_slice(streaming);
    d.extend_from_slice(units);
    d
}

/// A streaming interface of 48 kHz 16-bit PCM in `channels` channels, linked to terminal
/// `terminal`, on isochronous `endpoint` (its address: bit 7 set for IN). `sync` is the
/// endpoint's bmAttributes: 0x05 asynchronous, 0x09 adaptive (§3.7.2.2).
pub(crate) fn streaming_interface(
    interface: u8,
    terminal: u8,
    channels: u8,
    endpoint: u8,
    sync: u8,
) -> Vec<u8> {
    let packet = (SAMPLE_RATE as usize / 1000 * channels as usize * 2) as u16;
    let mut d = Vec::new();
    // Alt 0: zero bandwidth, so the host can idle the stream (§4.5.1).
    d.extend_from_slice(&[
        9,
        descriptors::DT_INTERFACE,
        interface,
        0,
        0,
        0x01,
        0x02,
        0,
        0,
    ]);
    // Alt 1: streaming, one endpoint.
    d.extend_from_slice(&[
        9,
        descriptors::DT_INTERFACE,
        interface,
        1,
        1,
        0x01,
        0x02,
        0,
        0,
    ]);
    // AS general (§4.5.2): 1 frame of delay, PCM.
    d.extend_from_slice(&[7, CS_INTERFACE, 0x01, terminal, 1, 0x01, 0x00]);
    // Type I format (Formats 1.0 §2.2.5): 2-byte subframes, 16 bits, one fixed rate.
    let rate = SAMPLE_RATE.to_le_bytes();
    d.extend_from_slice(&[
        11,
        CS_INTERFACE,
        0x02,
        1,
        channels,
        2,
        16,
        1,
        rate[0],
        rate[1],
        rate[2],
    ]);
    // Standard AS isochronous endpoint (§4.6.1.1, 9 bytes): one packet a frame.
    d.extend_from_slice(&[9, descriptors::DT_ENDPOINT, endpoint, sync]);
    d.extend_from_slice(&packet.to_le_bytes());
    d.extend_from_slice(&[1, 0, 0]);
    // Class-specific endpoint (§4.6.1.2): no sampling frequency or pitch control.
    d.extend_from_slice(&[7, CS_ENDPOINT, 0x01, 0x00, 0, 0, 0]);
    d
}

/// Configuration 1 of `interfaces` interfaces, bus powered, 100 mA.
pub(crate) fn configuration(interfaces: u8, body: &[u8]) -> Vec<u8> {
    let total = (9 + body.len()) as u16;
    let mut d = vec![9, descriptors::DT_CONFIGURATION];
    d.extend_from_slice(&total.to_le_bytes());
    d.extend_from_slice(&[interfaces, 1, 0, 0x80, 50]);
    d.extend_from_slice(body);
    d
}

/// The device and configuration descriptors (UAC 1.0 §4): a microphone input terminal, its
/// feature unit and a USB streaming output terminal, and one IN streaming interface.
pub fn descriptors(identity: &Identity) -> (Vec<u8>, Vec<u8>) {
    let device = descriptors::device(identity, 64, 0, 0, 0);
    let units = [
        input_terminal(1, MICROPHONE, 0, 1, 0),
        feature_unit(FEATURE_UNIT, 1, 1),
        output_terminal(3, USB_STREAMING, 0, FEATURE_UNIT),
    ]
    .concat();
    let mut body = control_interface(&[AS_INTERFACE as u8], &units);
    body.extend(streaming_interface(
        AS_INTERFACE as u8,
        3,
        1,
        0x80 | STREAM_EP,
        0x05,
    ));
    (device, configuration(2, &body))
}

/// A microphone's stream: what the host set on its feature unit, the sound it plays, and how
/// much the host has taken. The microphone and the headset each hold one.
#[derive(Default)]
pub(crate) struct Capture {
    /// The host selected the streaming alternate setting: something is recording.
    pub streaming: bool,
    pub feature: FeatureUnit,
    pub player: Player,
    /// Milliseconds of audio delivered to the host.
    ms_sent: u64,
}

impl Capture {
    /// The packets of one isochronous IN transfer: 1 ms of sound each, scaled by the feature
    /// unit's settings. Nothing while the host has the stream idle.
    pub fn packets(&mut self, lengths: &[u32]) -> Vec<Vec<u8>> {
        if !self.streaming {
            return Vec::new();
        }
        let gain = self.feature.gain();
        let mut samples = [0i16; SAMPLES_PER_PACKET];
        let packets = lengths
            .iter()
            .map(|&len| {
                self.player.fill(&mut samples);
                let mut packet = Vec::with_capacity(PACKET_BYTES);
                for &v in &samples {
                    packet.extend_from_slice(&FeatureUnit::apply(gain, v).to_le_bytes());
                }
                // A host asking for less than a packet gets whole samples only.
                packet.truncate(len as usize & !1);
                packet
            })
            .collect();
        self.ms_sent += lengths.len() as u64;
        packets
    }

    pub fn view(&self, configured: bool) -> MicrophoneView {
        MicrophoneView {
            configured,
            streaming: self.streaming,
            muted: self.feature.muted,
            volume_db: self.feature.volume_db(),
            ms_sent: self.ms_sent,
            clip: self.player.progress(),
        }
    }
}

struct Inner {
    configured: bool,
    capture: Capture,
}

/// What the host has done with the microphone, for `get`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MicrophoneView {
    pub configured: bool,
    pub streaming: bool,
    pub muted: bool,
    pub volume_db: f32,
    pub ms_sent: u64,
    pub clip: Option<ClipProgress>,
}

pub struct UacDevice {
    identity: Identity,
    device_descriptor: Vec<u8>,
    configuration: Vec<u8>,
    inner: Mutex<Inner>,
    /// Never signalled: isochronous transfers complete on the server's clock.
    ready: Notify,
}

impl UacDevice {
    pub fn new(identity: Identity) -> Arc<Self> {
        let (device_descriptor, configuration) = descriptors(&identity);
        Arc::new(UacDevice {
            identity,
            device_descriptor,
            configuration,
            inner: Mutex::new(Inner {
                configured: false,
                capture: Capture::default(),
            }),
            ready: Notify::new(),
        })
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn view(&self) -> MicrophoneView {
        let s = self.lock();
        s.capture.view(s.configured)
    }
}

impl AudioSink for UacDevice {
    fn play(&self, sound: Sound) {
        self.lock().capture.player.play(sound);
    }
}

impl Function for UacDevice {
    fn control(&self, setup: Setup, data: &[u8]) -> ControlReply {
        const SET_CONFIGURATION: u8 = 0x09;
        const GET_INTERFACE: u8 = 0x0A;
        const SET_INTERFACE: u8 = 0x0B;
        match (setup.kind(), setup.recipient(), setup.request) {
            (0, 0, SET_CONFIGURATION) => {
                let mut s = self.lock();
                s.configured = setup.value == 1;
                s.capture.streaming = false;
                ControlReply::Ack
            }
            (0, 1, SET_INTERFACE) if setup.index == AS_INTERFACE => {
                self.lock().capture.streaming = setup.value == 1;
                ControlReply::Ack
            }
            (0, 1, GET_INTERFACE) if setup.index == AS_INTERFACE => {
                ControlReply::Data(vec![self.lock().capture.streaming as u8])
            }
            (1, 1, _) if setup.index == (FEATURE_UNIT as u16) << 8 => {
                self.lock().capture.feature.request(setup, data)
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

    fn poll_in(&self, _ep: u32, _max_len: usize) -> Option<Vec<u8>> {
        None
    }

    fn has_in(&self, _ep: u32) -> bool {
        false
    }

    fn ready(&self) -> &Notify {
        &self.ready
    }

    fn has_iso_in(&self, ep: u32) -> bool {
        ep == STREAM_EP as u32
    }

    fn iso_in(&self, _ep: u32, lengths: &[u32]) -> Vec<Vec<u8>> {
        self.lock().capture.packets(lengths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::serve;
    use crate::server::testing::*;
    use crate::usbip::{cmd_submit_iso_in, HEADER_LEN, ISO_DESCRIPTOR_LEN};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
    use tokio::time::{timeout, Duration, Instant};

    fn identity() -> Identity {
        Identity {
            vendor_id: 0x1209,
            product_id: 0x0005,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "Microphone".into(),
            serial: "AH-mic".into(),
        }
    }

    #[test]
    fn descriptor_layout() {
        let (device, config) = descriptors(&identity());
        assert_eq!((device.len(), device[4]), (18, 0));
        assert_eq!(
            u16::from_le_bytes([config[2], config[3]]) as usize,
            config.len()
        );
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
        assert_eq!(
            kinds,
            vec![
                (2, 0),
                (4, 0),
                (CS_INTERFACE, 1),
                (CS_INTERFACE, 2),
                (CS_INTERFACE, 6),
                (CS_INTERFACE, 3),
                (4, 0),
                (4, 0),
                (CS_INTERFACE, 1),
                (CS_INTERFACE, 2),
                (5, 0),
                (CS_ENDPOINT, 1),
            ]
        );
        // The AC header's wTotalLength covers itself, both terminals and the feature unit.
        assert_eq!(
            u16::from_le_bytes([config[18 + 5], config[18 + 6]]),
            9 + 12 + 9 + 9
        );
    }

    /// Read one isochronous RET_SUBMIT of `n` packets: (status, packed data, actual lengths).
    async fn iso_reply(host: &mut DuplexStream, n: usize) -> (i32, Vec<u8>, Vec<u32>) {
        let mut h = [0u8; HEADER_LEN];
        timeout(Duration::from_secs(2), host.read_exact(&mut h))
            .await
            .expect("reply in time")
            .unwrap();
        let be = |b: &[u8], at: usize| u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        let mut data = vec![0u8; be(&h, 24) as usize];
        host.read_exact(&mut data).await.unwrap();
        let mut desc = vec![0u8; n * ISO_DESCRIPTOR_LEN];
        host.read_exact(&mut desc).await.unwrap();
        let actual = desc.chunks(ISO_DESCRIPTOR_LEN).map(|d| be(d, 8)).collect();
        (be(&h, 20) as i32, data, actual)
    }

    async fn start(mic: &Arc<UacDevice>) -> DuplexStream {
        let (mut host, dev_end) = tokio::io::duplex(256 * 1024);
        tokio::spawn(serve(dev_end, mic.clone()));
        // SET_INTERFACE(1, alt 1): start streaming.
        assert_eq!(
            control_out(&mut host, 1, [0x01, 0x0B, 1, 0, 1, 0, 0, 0], &[])
                .await
                .status,
            0
        );
        host
    }

    #[tokio::test]
    async fn streams_paced_samples() {
        let mic = UacDevice::new(identity());
        mic.play(Sound::Tone { hz: 1000.0 });
        let mut host = start(&mic).await;
        assert!(mic.view().streaming);

        // Queue three 10-packet transfers at once, as a driver does; they complete 10 ms apart.
        let began = Instant::now();
        for seq in 2..5 {
            host.write_all(&cmd_submit_iso_in(seq, 1, &[PACKET_BYTES as u32; 10]))
                .await
                .unwrap();
        }
        let mut samples = Vec::new();
        for _ in 0..3 {
            let (status, data, actual) = iso_reply(&mut host, 10).await;
            assert_eq!(status, 0);
            assert!(actual.iter().all(|&n| n as usize == PACKET_BYTES));
            samples.extend(data.chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
        }
        let elapsed = began.elapsed();
        assert!(
            elapsed >= Duration::from_millis(29),
            "30 ms of audio took only {elapsed:?}"
        );
        assert_eq!(samples.len(), 30 * SAMPLES_PER_PACKET);
        // 1 kHz is 48 samples a cycle: 30 rising zero crossings in 30 ms.
        let rising = samples.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
        assert_eq!(rising, 29, "the 30th crossing is at the very end");
        assert_eq!(mic.view().ms_sent, 30);
    }

    #[tokio::test]
    async fn volume_and_mute_controls() {
        let mic = UacDevice::new(identity());
        mic.play(Sound::Tone { hz: 1000.0 });
        let mut host = start(&mic).await;
        // GET_MIN of the volume: -60 dB.
        let min = control_in(&mut host, 2, [0xA1, 0x82, 0, 2, 0, 2, 2, 0]).await;
        assert_eq!(i16::from_le_bytes([min.data[0], min.data[1]]), VOLUME_MIN);
        // SET_CUR volume to -20 dB: the peak falls to a tenth.
        let v = (-20i16 * 256).to_le_bytes();
        assert_eq!(
            control_out(&mut host, 3, [0x21, 0x01, 0, 2, 0, 2, 2, 0], &v)
                .await
                .status,
            0
        );
        assert_eq!(mic.view().volume_db, -20.0);
        host.write_all(&cmd_submit_iso_in(4, 1, &[PACKET_BYTES as u32]))
            .await
            .unwrap();
        let (_, data, _) = iso_reply(&mut host, 1).await;
        let peak = data
            .chunks(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .max()
            .unwrap();
        assert!((815..=825).contains(&peak), "peak {peak}");
        // Mute: silence.
        assert_eq!(
            control_out(&mut host, 5, [0x21, 0x01, 0, 1, 0, 2, 1, 0], &[1])
                .await
                .status,
            0
        );
        host.write_all(&cmd_submit_iso_in(6, 1, &[PACKET_BYTES as u32]))
            .await
            .unwrap();
        let (_, data, _) = iso_reply(&mut host, 1).await;
        assert!(data.iter().all(|&b| b == 0));
        assert!(mic.view().muted);
    }

    #[tokio::test]
    async fn unlinked_transfers_never_complete() {
        let mic = UacDevice::new(identity());
        let mut host = start(&mic).await;
        host.write_all(&cmd_submit_iso_in(2, 1, &[PACKET_BYTES as u32; 50]))
            .await
            .unwrap();
        host.write_all(&crate::usbip::cmd_unlink(3, 2))
            .await
            .unwrap();
        let r = reply_dir(&mut host, false).await;
        assert_eq!(
            (r.command, r.status),
            (crate::usbip::RET_UNLINK, crate::usbip::STATUS_UNLINKED)
        );
        // The next transfer runs on a fresh clock: 1 ms, not 51.
        let began = Instant::now();
        host.write_all(&cmd_submit_iso_in(4, 1, &[PACKET_BYTES as u32]))
            .await
            .unwrap();
        iso_reply(&mut host, 1).await;
        assert!(began.elapsed() < Duration::from_millis(40));
    }
}
