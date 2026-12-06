//! A USB Audio Class 1.0 speaker: 48 kHz stereo 16-bit PCM from the host over one isochronous
//! OUT endpoint, with a feature unit for mute and volume.
//!
//! The mirror image of the [`crate::uac`] microphone. The host plays into it; it records what
//! it is played (see [`Tape`]) and reports how loud it is. Each 1 ms packet carries 48 frames;
//! the endpoint is adaptive (UAC 1.0 §3.7.2.2: the device follows the host's rate), which
//! needs no feedback endpoint, and [`crate::serve`] consumes packets at exactly one a
//! millisecond, so a player runs in real time as it would on hardware.
//!
//! The OS's playback volume and mute land in the feature unit; the speaker applies them to
//! what it records, as a real speaker's amplifier would, and reports them.

use crate::descriptors::{self, Identity};
use crate::server::{standard, ControlReply, Function, Setup};
use crate::uac::{FeatureUnit, AS_INTERFACE, CS_ENDPOINT, CS_INTERFACE, FEATURE_UNIT};
use agent_hardware_core::{dbfs, Recorder, Recording, Tape, SAMPLE_RATE, SPEAKER_CHANNELS};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

const STREAM_EP: u8 = 1;
const FRAMES_PER_PACKET: usize = SAMPLE_RATE as usize / 1000;
const FRAME_BYTES: usize = SPEAKER_CHANNELS as usize * 2;
const PACKET_BYTES: usize = FRAMES_PER_PACKET * FRAME_BYTES;
/// Packets the reported level looks back over: 100 ms.
const LEVEL_WINDOW: usize = 100;

/// The device and configuration descriptors (UAC 1.0 §4).
pub fn descriptors(identity: &Identity) -> (Vec<u8>, Vec<u8>) {
    let device = descriptors::device(identity, 64, 0, 0, 0);

    // USB streaming input terminal (§4.3.2.1): TT 0x0101, two channels, left and right front.
    let input_terminal = [12, CS_INTERFACE, 0x02, 1, 0x01, 0x01, 0, SPEAKER_CHANNELS as u8, 0x03, 0x00, 0, 0];
    // Feature unit (§4.3.2.5): fed by the terminal, one-byte controls, mute and volume on the
    // master channel, nothing on either channel.
    let feature_unit = [10, CS_INTERFACE, 0x06, FEATURE_UNIT, 1, 1, 0x03, 0x00, 0x00, 0];
    // Speaker output terminal (§4.3.2.2, Terminal Types §2.3): OTT 0x0301, fed by the unit.
    let output_terminal = [9, CS_INTERFACE, 0x03, 3, 0x01, 0x03, 0, FEATURE_UNIT, 0];
    let ac_total = (9 + input_terminal.len() + feature_unit.len() + output_terminal.len()) as u16;

    let mut body = Vec::new();
    // Interface 0: audio control, no endpoints.
    body.extend_from_slice(&[9, descriptors::DT_INTERFACE, 0, 0, 0, 0x01, 0x01, 0, 0]);
    // Class-specific AC header (§4.3.2): ADC 1.0, one streaming interface.
    body.extend_from_slice(&[9, CS_INTERFACE, 0x01, 0x00, 0x01]);
    body.extend_from_slice(&ac_total.to_le_bytes());
    body.extend_from_slice(&[1, AS_INTERFACE as u8]);
    body.extend_from_slice(&input_terminal);
    body.extend_from_slice(&feature_unit);
    body.extend_from_slice(&output_terminal);
    // Interface 1, alt 0: zero bandwidth, so the host can idle the stream (§4.5.1).
    body.extend_from_slice(&[9, descriptors::DT_INTERFACE, AS_INTERFACE as u8, 0, 0, 0x01, 0x02, 0, 0]);
    // Interface 1, alt 1: streaming, one endpoint.
    body.extend_from_slice(&[9, descriptors::DT_INTERFACE, AS_INTERFACE as u8, 1, 1, 0x01, 0x02, 0, 0]);
    // AS general (§4.5.2): linked to the input terminal, 1 frame of delay, PCM.
    body.extend_from_slice(&[7, CS_INTERFACE, 0x01, 1, 1, 0x01, 0x00]);
    // Type I format (Formats 1.0 §2.2.5): stereo, 2-byte subframes, 16 bits, one fixed rate.
    let rate = SAMPLE_RATE.to_le_bytes();
    body.extend_from_slice(&[11, CS_INTERFACE, 0x02, 1, SPEAKER_CHANNELS as u8, 2, 16, 1, rate[0], rate[1], rate[2]]);
    // Standard AS isochronous endpoint (§4.6.1.1, 9 bytes): OUT, adaptive, one packet a frame.
    body.extend_from_slice(&[9, descriptors::DT_ENDPOINT, STREAM_EP, 0x09]);
    body.extend_from_slice(&(PACKET_BYTES as u16).to_le_bytes());
    body.extend_from_slice(&[1, 0, 0]);
    // Class-specific endpoint (§4.6.1.2): no sampling frequency or pitch control.
    body.extend_from_slice(&[7, CS_ENDPOINT, 0x01, 0x00, 0, 0, 0]);

    let total = (9 + body.len()) as u16;
    let mut configuration = vec![9, descriptors::DT_CONFIGURATION];
    configuration.extend_from_slice(&total.to_le_bytes());
    configuration.extend_from_slice(&[2, 1, 0, 0x80, 50]);
    configuration.extend_from_slice(&body);
    (device, configuration)
}

struct Inner {
    configured: bool,
    /// The host selected the streaming alternate setting: something is playing.
    streaming: bool,
    feature: FeatureUnit,
    tape: Tape,
    /// Milliseconds of audio the host has played.
    ms_received: u64,
    /// The peak magnitude of each recent packet, newest last.
    peaks: VecDeque<u16>,
}

/// What the host has done with the speaker, for `get`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpeakerView {
    pub configured: bool,
    pub streaming: bool,
    pub muted: bool,
    pub volume_db: f32,
    pub ms_received: u64,
    /// Peak level of the last 100 ms played; `None` when nothing plays or it is silent.
    pub level_dbfs: Option<f32>,
    /// Milliseconds recorded so far, while a recording runs.
    pub recording_ms: Option<u64>,
    pub recording_truncated: bool,
}

pub struct UacSpeaker {
    identity: Identity,
    device_descriptor: Vec<u8>,
    configuration: Vec<u8>,
    inner: Mutex<Inner>,
    /// Never signalled: isochronous transfers complete on the server's clock.
    ready: Notify,
}

impl UacSpeaker {
    pub fn new(identity: Identity) -> Arc<Self> {
        let (device_descriptor, configuration) = descriptors(&identity);
        Arc::new(UacSpeaker {
            identity,
            device_descriptor,
            configuration,
            inner: Mutex::new(Inner {
                configured: false,
                streaming: false,
                feature: FeatureUnit::default(),
                tape: Tape::default(),
                ms_received: 0,
                peaks: VecDeque::with_capacity(LEVEL_WINDOW),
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

    pub fn view(&self) -> SpeakerView {
        let s = self.lock();
        let peak = s.peaks.iter().copied().max().unwrap_or(0);
        SpeakerView {
            configured: s.configured,
            streaming: s.streaming,
            muted: s.feature.muted,
            volume_db: s.feature.volume_db(),
            ms_received: s.ms_received,
            level_dbfs: if s.streaming { dbfs(peak as f64) } else { None },
            recording_ms: s.tape.recording().map(|r| r.frames() * 1000 / SAMPLE_RATE as u64),
            recording_truncated: s.tape.recording().is_some_and(|r| r.truncated),
        }
    }
}

impl Recorder for UacSpeaker {
    fn start(&self) {
        self.lock().tape.start(SPEAKER_CHANNELS);
    }

    fn stop(&self) -> Option<Recording> {
        self.lock().tape.stop()
    }
}

impl Function for UacSpeaker {
    fn control(&self, setup: Setup, data: &[u8]) -> ControlReply {
        const SET_CONFIGURATION: u8 = 0x09;
        const GET_INTERFACE: u8 = 0x0A;
        const SET_INTERFACE: u8 = 0x0B;
        match (setup.kind(), setup.recipient(), setup.request) {
            (0, 0, SET_CONFIGURATION) => {
                let mut s = self.lock();
                s.configured = setup.value == 1;
                s.streaming = false;
                ControlReply::Ack
            }
            (0, 1, SET_INTERFACE) if setup.index == AS_INTERFACE => {
                let mut s = self.lock();
                s.streaming = setup.value == 1;
                s.peaks.clear();
                ControlReply::Ack
            }
            (0, 1, GET_INTERFACE) if setup.index == AS_INTERFACE => ControlReply::Data(vec![self.lock().streaming as u8]),
            (1, 1, _) if setup.index == (FEATURE_UNIT as u16) << 8 => self.lock().feature.request(setup, data),
            _ => standard(setup, &self.identity, &self.device_descriptor, &self.configuration)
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

    fn has_iso_out(&self, ep: u32) -> bool {
        ep == STREAM_EP as u32
    }

    fn iso_out(&self, _ep: u32, packets: &[&[u8]]) {
        let mut s = self.lock();
        let gain = s.feature.gain();
        let mut samples = Vec::with_capacity(packets.len() * FRAMES_PER_PACKET * SPEAKER_CHANNELS as usize);
        for packet in packets {
            // Whole frames only: a stray partial frame would swap left and right from then on.
            let whole = packet.len() / FRAME_BYTES * FRAME_BYTES;
            let mut peak = 0u16;
            for b in packet[..whole].chunks_exact(2) {
                let v = FeatureUnit::apply(gain, i16::from_le_bytes([b[0], b[1]]));
                peak = peak.max((v as i32).unsigned_abs().min(u16::MAX as u32) as u16);
                samples.push(v);
            }
            if s.peaks.len() == LEVEL_WINDOW {
                s.peaks.pop_front();
            }
            s.peaks.push_back(peak);
        }
        s.tape.push(&samples);
        s.ms_received += packets.len() as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::serve;
    use crate::server::testing::*;
    use crate::usbip::{cmd_submit_iso_out, HEADER_LEN, ISO_DESCRIPTOR_LEN};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
    use tokio::time::{timeout, Duration, Instant};

    fn identity() -> Identity {
        Identity {
            vendor_id: 0x1209,
            product_id: 0x0006,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "Speaker".into(),
            serial: "AH-spk".into(),
        }
    }

    #[test]
    fn descriptor_layout() {
        let (device, config) = descriptors(&identity());
        assert_eq!((device.len(), device[4]), (18, 0));
        assert_eq!(u16::from_le_bytes([config[2], config[3]]) as usize, config.len());
        let mut kinds = Vec::new();
        let mut i = 0;
        while i < config.len() {
            let (len, kind) = (config[i] as usize, config[i + 1]);
            assert!(len >= 2 && i + len <= config.len(), "descriptor at {i} overruns");
            kinds.push((kind, if kind >= CS_INTERFACE { config[i + 2] } else { 0 }));
            i += len;
        }
        assert_eq!(
            kinds,
            vec![
                (2, 0), (4, 0), (CS_INTERFACE, 1), (CS_INTERFACE, 2), (CS_INTERFACE, 6), (CS_INTERFACE, 3),
                (4, 0), (4, 0), (CS_INTERFACE, 1), (CS_INTERFACE, 2), (5, 0), (CS_ENDPOINT, 1),
            ]
        );
        assert_eq!(u16::from_le_bytes([config[18 + 5], config[18 + 6]]), 9 + 12 + 10 + 9);
        // The endpoint: OUT 1, isochronous adaptive, 192 bytes.
        let ep = config.len() - 7 - 9;
        assert_eq!(&config[ep + 2..ep + 6], &[0x01, 0x09, 192, 0]);
    }

    /// One packet of a 1 kHz stereo tone at the given amplitude, starting at sample `at`.
    fn tone_packet(at: usize, amplitude: f64) -> Vec<u8> {
        let mut p = Vec::with_capacity(PACKET_BYTES);
        for i in 0..FRAMES_PER_PACKET {
            let phase = (at + i) as f64 / FRAMES_PER_PACKET as f64;
            let v = (amplitude * (phase * std::f64::consts::TAU).sin()).round() as i16;
            p.extend_from_slice(&v.to_le_bytes());
            p.extend_from_slice(&(-v).to_le_bytes());
        }
        p
    }

    /// Read one isochronous OUT RET_SUBMIT of `n` packets: (status, actual lengths).
    async fn iso_ack(host: &mut DuplexStream, n: usize) -> (i32, Vec<u32>) {
        let mut h = [0u8; HEADER_LEN];
        timeout(Duration::from_secs(2), host.read_exact(&mut h)).await.expect("reply in time").unwrap();
        let be = |b: &[u8], at: usize| u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        let mut desc = vec![0u8; n * ISO_DESCRIPTOR_LEN];
        host.read_exact(&mut desc).await.unwrap();
        (be(&h, 20) as i32, desc.chunks(ISO_DESCRIPTOR_LEN).map(|d| be(d, 8)).collect())
    }

    async fn start(speaker: &Arc<UacSpeaker>) -> DuplexStream {
        let (mut host, dev_end) = tokio::io::duplex(256 * 1024);
        tokio::spawn(serve(dev_end, speaker.clone()));
        assert_eq!(control_out(&mut host, 1, [0x01, 0x0B, 1, 0, 1, 0, 0, 0], &[]).await.status, 0);
        host
    }

    #[tokio::test]
    async fn records_what_plays_in_real_time() {
        let speaker = UacSpeaker::new(identity());
        let mut host = start(&speaker).await;
        assert!(speaker.view().streaming);
        // The server's clock runs from the first packet, so time from there.
        let began = Instant::now();
        // Played before the recording starts: heard, not recorded.
        let early = tone_packet(0, 8000.0);
        host.write_all(&cmd_submit_iso_out(2, 1, &[&early])).await.unwrap();
        iso_ack(&mut host, 1).await;
        speaker.start();

        for seq in 0..3u32 {
            let packets: Vec<Vec<u8>> = (0..10).map(|i| tone_packet((seq as usize * 10 + i) * 48, 8000.0)).collect();
            let refs: Vec<&[u8]> = packets.iter().map(|p| p.as_slice()).collect();
            host.write_all(&cmd_submit_iso_out(3 + seq, 1, &refs)).await.unwrap();
        }
        for _ in 0..3 {
            let (status, actual) = iso_ack(&mut host, 10).await;
            assert_eq!(status, 0);
            assert!(actual.iter().all(|&n| n as usize == PACKET_BYTES));
        }
        let elapsed = began.elapsed();
        assert!(elapsed >= Duration::from_millis(30), "31 ms of audio played in {elapsed:?}");

        let view = speaker.view();
        assert_eq!((view.ms_received, view.recording_ms), (31, Some(30)));
        assert!((view.level_dbfs.unwrap() - dbfs(8000.0).unwrap()).abs() < 0.01);
        let r = speaker.stop().unwrap();
        assert_eq!((r.channels, r.frames()), (2, 30 * 48));
        // Left and right kept apart: right is the inverse of left.
        assert!(r.samples.chunks(2).all(|f| f[0] == -f[1]));
        let left: Vec<i16> = r.samples.iter().step_by(2).copied().collect();
        assert_eq!(left.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count(), 29);
        assert!(speaker.stop().is_none());
    }

    #[tokio::test]
    async fn volume_and_mute_apply_to_the_recording() {
        let speaker = UacSpeaker::new(identity());
        let mut host = start(&speaker).await;
        // SET_CUR volume to -20 dB on the feature unit.
        let v = (-20i16 * 256).to_le_bytes();
        assert_eq!(control_out(&mut host, 2, [0x21, 0x01, 0, 2, 0, 2, 2, 0], &v).await.status, 0);
        speaker.start();
        host.write_all(&cmd_submit_iso_out(3, 1, &[&tone_packet(0, 8000.0)])).await.unwrap();
        iso_ack(&mut host, 1).await;
        let peak = speaker.stop().unwrap().samples.iter().copied().max().unwrap();
        assert!((795..=805).contains(&peak), "peak {peak}");

        assert_eq!(control_out(&mut host, 4, [0x21, 0x01, 0, 1, 0, 2, 1, 0], &[1]).await.status, 0);
        speaker.start();
        host.write_all(&cmd_submit_iso_out(5, 1, &[&tone_packet(0, 8000.0)])).await.unwrap();
        iso_ack(&mut host, 1).await;
        assert!(speaker.view().muted);
        assert!(speaker.stop().unwrap().summary().silent);
    }

    #[tokio::test]
    async fn a_ragged_packet_keeps_channels_aligned() {
        let speaker = UacSpeaker::new(identity());
        let mut host = start(&speaker).await;
        speaker.start();
        let mut ragged = tone_packet(0, 1000.0);
        ragged.truncate(PACKET_BYTES - 2);
        host.write_all(&cmd_submit_iso_out(2, 1, &[&ragged, &tone_packet(48, 1000.0)])).await.unwrap();
        let (_, actual) = iso_ack(&mut host, 2).await;
        assert_eq!(actual, vec![PACKET_BYTES as u32 - 2, PACKET_BYTES as u32]);
        let r = speaker.stop().unwrap();
        assert_eq!(r.frames(), 47 + 48);
        assert!(r.samples.chunks(2).all(|f| f[0] == -f[1]));
    }
}
