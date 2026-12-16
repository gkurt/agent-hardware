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
use crate::uac::{self, FeatureUnit, AS_INTERFACE, FEATURE_UNIT};
use agent_hardware_core::{dbfs, Recorder, Recording, Tape, SAMPLE_RATE, SPEAKER_CHANNELS};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

const STREAM_EP: u8 = 1;
const FRAMES_PER_PACKET: usize = SAMPLE_RATE as usize / 1000;
const FRAME_BYTES: usize = SPEAKER_CHANNELS as usize * 2;
/// One packet of the stream: what the descriptor's endpoint carries, which tests play.
#[cfg(test)]
pub(crate) const PACKET_BYTES: usize = FRAMES_PER_PACKET * FRAME_BYTES;
/// Packets the reported level looks back over: 100 ms.
const LEVEL_WINDOW: usize = 100;

/// The device and configuration descriptors (UAC 1.0 §4): a USB streaming input terminal in
/// left and right front channels, its feature unit and a speaker output terminal, and one OUT
/// streaming interface on an adaptive endpoint.
pub fn descriptors(identity: &Identity) -> (Vec<u8>, Vec<u8>) {
    let device = descriptors::device(identity, 64, 0, 0, 0);
    let units = [
        uac::input_terminal(1, uac::USB_STREAMING, 0, SPEAKER_CHANNELS as u8, 0x0003),
        uac::feature_unit(FEATURE_UNIT, 1, SPEAKER_CHANNELS as u8),
        uac::output_terminal(3, uac::SPEAKER, 0, FEATURE_UNIT),
    ]
    .concat();
    let mut body = uac::control_interface(&[AS_INTERFACE as u8], &units);
    body.extend(uac::streaming_interface(
        AS_INTERFACE as u8,
        1,
        SPEAKER_CHANNELS as u8,
        STREAM_EP,
        0x09,
    ));
    (device, uac::configuration(2, &body))
}

/// A speaker's stream: what the host set on its feature unit, the recording, and how loud and
/// how long the host has played. The speaker and the headset each hold one.
pub(crate) struct Playback {
    /// The host selected the streaming alternate setting: something is playing.
    streaming: bool,
    pub feature: FeatureUnit,
    pub tape: Tape,
    /// Milliseconds of audio the host has played.
    ms_received: u64,
    /// The peak magnitude of each recent packet, newest last.
    peaks: VecDeque<u16>,
}

impl Default for Playback {
    fn default() -> Self {
        Playback {
            streaming: false,
            feature: FeatureUnit::default(),
            tape: Tape::default(),
            ms_received: 0,
            peaks: VecDeque::with_capacity(LEVEL_WINDOW),
        }
    }
}

impl Playback {
    pub fn streaming(&self) -> bool {
        self.streaming
    }

    /// The host started or idled the stream: the level starts afresh either way.
    pub fn set_streaming(&mut self, on: bool) {
        self.streaming = on;
        self.peaks.clear();
    }

    /// Take the packets of one isochronous OUT transfer, scaled by the feature unit's
    /// settings, as the speaker's amplifier would.
    pub fn take(&mut self, packets: &[&[u8]]) {
        let gain = self.feature.gain();
        let mut samples =
            Vec::with_capacity(packets.len() * FRAMES_PER_PACKET * SPEAKER_CHANNELS as usize);
        for packet in packets {
            // Whole frames only: a stray partial frame would swap left and right from then on.
            let whole = packet.len() / FRAME_BYTES * FRAME_BYTES;
            let mut peak = 0u16;
            for b in packet[..whole].chunks_exact(2) {
                let v = FeatureUnit::apply(gain, i16::from_le_bytes([b[0], b[1]]));
                peak = peak.max((v as i32).unsigned_abs().min(u16::MAX as u32) as u16);
                samples.push(v);
            }
            if self.peaks.len() == LEVEL_WINDOW {
                self.peaks.pop_front();
            }
            self.peaks.push_back(peak);
        }
        self.tape.push(&samples);
        self.ms_received += packets.len() as u64;
    }

    pub fn view(&self, configured: bool) -> SpeakerView {
        let peak = self.peaks.iter().copied().max().unwrap_or(0);
        SpeakerView {
            configured,
            streaming: self.streaming,
            muted: self.feature.muted,
            volume_db: self.feature.volume_db(),
            ms_received: self.ms_received,
            level_dbfs: if self.streaming {
                dbfs(peak as f64)
            } else {
                None
            },
            recording_ms: self
                .tape
                .recording()
                .map(|r| r.frames() * 1000 / SAMPLE_RATE as u64),
            recording_truncated: self.tape.recording().is_some_and(|r| r.truncated),
        }
    }
}

struct Inner {
    configured: bool,
    playback: Playback,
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
                playback: Playback::default(),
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
        s.playback.view(s.configured)
    }
}

impl Recorder for UacSpeaker {
    fn start(&self) {
        self.lock().playback.tape.start(SPEAKER_CHANNELS);
    }

    fn stop(&self) -> Option<Recording> {
        self.lock().playback.tape.stop()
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
                s.playback.set_streaming(false);
                ControlReply::Ack
            }
            (0, 1, SET_INTERFACE) if setup.index == AS_INTERFACE => {
                self.lock().playback.set_streaming(setup.value == 1);
                ControlReply::Ack
            }
            (0, 1, GET_INTERFACE) if setup.index == AS_INTERFACE => {
                ControlReply::Data(vec![self.lock().playback.streaming() as u8])
            }
            (1, 1, _) if setup.index == (FEATURE_UNIT as u16) << 8 => {
                self.lock().playback.feature.request(setup, data)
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

    fn has_iso_out(&self, ep: u32) -> bool {
        ep == STREAM_EP as u32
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
        assert_eq!(
            u16::from_le_bytes([config[18 + 5], config[18 + 6]]),
            9 + 12 + 10 + 9
        );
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
        timeout(Duration::from_secs(2), host.read_exact(&mut h))
            .await
            .expect("reply in time")
            .unwrap();
        let be = |b: &[u8], at: usize| u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        let mut desc = vec![0u8; n * ISO_DESCRIPTOR_LEN];
        host.read_exact(&mut desc).await.unwrap();
        (
            be(&h, 20) as i32,
            desc.chunks(ISO_DESCRIPTOR_LEN).map(|d| be(d, 8)).collect(),
        )
    }

    async fn start(speaker: &Arc<UacSpeaker>) -> DuplexStream {
        let (mut host, dev_end) = tokio::io::duplex(256 * 1024);
        tokio::spawn(serve(dev_end, speaker.clone()));
        assert_eq!(
            control_out(&mut host, 1, [0x01, 0x0B, 1, 0, 1, 0, 0, 0], &[])
                .await
                .status,
            0
        );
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
        host.write_all(&cmd_submit_iso_out(2, 1, &[&early]))
            .await
            .unwrap();
        iso_ack(&mut host, 1).await;
        speaker.start();

        for seq in 0..3u32 {
            let packets: Vec<Vec<u8>> = (0..10)
                .map(|i| tone_packet((seq as usize * 10 + i) * 48, 8000.0))
                .collect();
            let refs: Vec<&[u8]> = packets.iter().map(|p| p.as_slice()).collect();
            host.write_all(&cmd_submit_iso_out(3 + seq, 1, &refs))
                .await
                .unwrap();
        }
        for _ in 0..3 {
            let (status, actual) = iso_ack(&mut host, 10).await;
            assert_eq!(status, 0);
            assert!(actual.iter().all(|&n| n as usize == PACKET_BYTES));
        }
        let elapsed = began.elapsed();
        assert!(
            elapsed >= Duration::from_millis(30),
            "31 ms of audio played in {elapsed:?}"
        );

        let view = speaker.view();
        assert_eq!((view.ms_received, view.recording_ms), (31, Some(30)));
        assert!((view.level_dbfs.unwrap() - dbfs(8000.0).unwrap()).abs() < 0.01);
        let r = speaker.stop().unwrap();
        assert_eq!((r.channels, r.frames()), (2, 30 * 48));
        // Left and right kept apart: right is the inverse of left.
        assert!(r.samples.chunks(2).all(|f| f[0] == -f[1]));
        let left: Vec<i16> = r.samples.iter().step_by(2).copied().collect();
        assert_eq!(
            left.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count(),
            29
        );
        assert!(speaker.stop().is_none());
    }

    #[tokio::test]
    async fn volume_and_mute_apply_to_the_recording() {
        let speaker = UacSpeaker::new(identity());
        let mut host = start(&speaker).await;
        // SET_CUR volume to -20 dB on the feature unit.
        let v = (-20i16 * 256).to_le_bytes();
        assert_eq!(
            control_out(&mut host, 2, [0x21, 0x01, 0, 2, 0, 2, 2, 0], &v)
                .await
                .status,
            0
        );
        speaker.start();
        host.write_all(&cmd_submit_iso_out(3, 1, &[&tone_packet(0, 8000.0)]))
            .await
            .unwrap();
        iso_ack(&mut host, 1).await;
        let peak = speaker
            .stop()
            .unwrap()
            .samples
            .iter()
            .copied()
            .max()
            .unwrap();
        assert!((795..=805).contains(&peak), "peak {peak}");

        assert_eq!(
            control_out(&mut host, 4, [0x21, 0x01, 0, 1, 0, 2, 1, 0], &[1])
                .await
                .status,
            0
        );
        speaker.start();
        host.write_all(&cmd_submit_iso_out(5, 1, &[&tone_packet(0, 8000.0)]))
            .await
            .unwrap();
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
        host.write_all(&cmd_submit_iso_out(
            2,
            1,
            &[&ragged, &tone_packet(48, 1000.0)],
        ))
        .await
        .unwrap();
        let (_, actual) = iso_ack(&mut host, 2).await;
        assert_eq!(actual, vec![PACKET_BYTES as u32 - 2, PACKET_BYTES as u32]);
        let r = speaker.stop().unwrap();
        assert_eq!(r.frames(), 47 + 48);
        assert!(r.samples.chunks(2).all(|f| f[0] == -f[1]));
    }
}
