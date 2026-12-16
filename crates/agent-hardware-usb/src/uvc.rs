//! A USB Video Class camera (UVC 1.1): one uncompressed YUY2 format at one frame size and rate,
//! streamed over a bulk endpoint.
//!
//! Bulk rather than isochronous: UVC allows either, every host driver supports both, and bulk
//! carries no per-packet descriptors. Each bulk transfer is one payload of
//! [`MAX_PAYLOAD`] bytes: a 2-byte header (UVC 1.1 §2.4.3.3) then frame data. A frame is
//! the run of payloads sharing one FID bit; its last payload sets EOF and is short, which is
//! how the host's driver (Linux `uvc_video_decode_bulk`) finds the end.

use crate::descriptors::{self, Identity};
use crate::server::{standard, ControlReply, Function, Setup};
use agent_hardware_core::{Frame, Pattern, VideoFormat, VideoSink};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

/// Bytes per payload, which is also the bulk transfer size the host asks for: Linux allocates
/// transfers of `ceil(dwMaxPayloadTransferSize / wMaxPacketSize)` packets, at most 32, so
/// 32 × 512 makes each transfer exactly one payload.
pub const MAX_PAYLOAD: usize = 16 * 1024;
const HEADER_LEN: usize = 2;
const STREAM_EP: u8 = 1;
const VS_INTERFACE: u16 = 1;

const CS_INTERFACE: u8 = 0x24;
/// Probe/commit control layout for UVC 1.1 (§4.3.1.1): 34 bytes.
const PROBE_LEN: usize = 34;

/// YUY2's format GUID, `32595559-0000-0010-8000-00AA00389B71`, as stored on the wire.
const GUID_YUY2: [u8; 16] = [
    0x59, 0x55, 0x59, 0x32, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

/// The device and configuration descriptors of a camera streaming `f`.
pub fn descriptors(identity: &Identity, f: VideoFormat) -> (Vec<u8>, Vec<u8>) {
    // Miscellaneous class with an Interface Association Descriptor, as UVC requires (§3.6).
    let device = descriptors::device(identity, 64, 0xEF, 0x02, 0x01);

    let mut vc = Vec::new();
    // Camera input terminal (§3.7.2.3): ITT_CAMERA, no controls.
    let input_terminal = [
        18,
        CS_INTERFACE,
        0x02,
        1,
        0x01,
        0x02,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        3,
        0,
        0,
        0,
    ];
    // Output terminal (§3.7.2.2): TT_STREAMING, fed by the camera terminal.
    let output_terminal = [9, CS_INTERFACE, 0x03, 2, 0x01, 0x01, 0, 1, 0];
    let vc_total = (13 + input_terminal.len() + output_terminal.len()) as u16;
    // Class-specific VC header (§3.7.2): UVC 1.1, 48 MHz clock, one streaming interface.
    vc.extend_from_slice(&[13, CS_INTERFACE, 0x01, 0x10, 0x01]);
    vc.extend_from_slice(&vc_total.to_le_bytes());
    vc.extend_from_slice(&48_000_000u32.to_le_bytes());
    vc.extend_from_slice(&[1, VS_INTERFACE as u8]);
    vc.extend_from_slice(&input_terminal);
    vc.extend_from_slice(&output_terminal);

    let frame_len = f.frame_len() as u32;
    let interval = f.interval_100ns();
    let bitrate = frame_len * 8 * f.fps as u32;
    let mut vs = Vec::new();
    // Uncompressed format (UVC payload spec §3.1.1): YUY2, 16 bits a pixel, one frame size.
    let mut format = vec![27, CS_INTERFACE, 0x04, 1, 1];
    format.extend_from_slice(&GUID_YUY2);
    format.extend_from_slice(&[16, 1, 0, 0, 0, 0]);
    // Uncompressed frame (§3.1.2) with one discrete interval.
    let mut frame = vec![30, CS_INTERFACE, 0x05, 1, 0];
    frame.extend_from_slice(&f.width.to_le_bytes());
    frame.extend_from_slice(&f.height.to_le_bytes());
    frame.extend_from_slice(&bitrate.to_le_bytes());
    frame.extend_from_slice(&bitrate.to_le_bytes());
    frame.extend_from_slice(&frame_len.to_le_bytes());
    frame.extend_from_slice(&interval.to_le_bytes());
    frame.push(1);
    frame.extend_from_slice(&interval.to_le_bytes());
    // Color matching (§3.9.2.6): BT.709 primaries, BT.709 transfer, SMPTE 170M (BT.601) matrix.
    let color = [6, CS_INTERFACE, 0x0D, 1, 1, 4];
    let vs_total = (14 + format.len() + frame.len() + color.len()) as u16;
    // VS input header (§3.9.2.1): one format, streaming endpoint 0x81, linked to terminal 2.
    vs.extend_from_slice(&[14, CS_INTERFACE, 0x01, 1]);
    vs.extend_from_slice(&vs_total.to_le_bytes());
    vs.extend_from_slice(&[0x80 | STREAM_EP, 0, 2, 0, 0, 0, 1, 0]);
    vs.extend_from_slice(&format);
    vs.extend_from_slice(&frame);
    vs.extend_from_slice(&color);

    let mut body = Vec::new();
    // Interface association: interfaces 0-1, video, interface collection.
    body.extend_from_slice(&[8, 0x0B, 0, 2, 0x0E, 0x03, 0, 0]);
    // Interface 0: video control, no status endpoint (optional, §3.8.2.2).
    body.extend_from_slice(&[9, descriptors::DT_INTERFACE, 0, 0, 0, 0x0E, 0x01, 0, 0]);
    body.extend_from_slice(&vc);
    // Interface 1: video streaming, one bulk endpoint.
    body.extend_from_slice(&[
        9,
        descriptors::DT_INTERFACE,
        VS_INTERFACE as u8,
        0,
        1,
        0x0E,
        0x02,
        0,
        0,
    ]);
    body.extend_from_slice(&vs);
    body.extend_from_slice(&[7, descriptors::DT_ENDPOINT, 0x80 | STREAM_EP, 0x02]);
    body.extend_from_slice(&512u16.to_le_bytes());
    body.push(0);

    let total = (9 + body.len()) as u16;
    let mut configuration = vec![9, descriptors::DT_CONFIGURATION];
    configuration.extend_from_slice(&total.to_le_bytes());
    configuration.extend_from_slice(&[2, 1, 0, 0x80, 250]);
    configuration.extend_from_slice(&body);
    (device, configuration)
}

/// What the camera shows next.
enum Source {
    Pattern(Pattern),
    Frame(Frame),
}

struct Stream {
    source: Source,
    /// A frame is due: the clock ticked since the last frame started.
    due: bool,
    /// The frame being sent and how much of it is out.
    sending: Option<(Frame, usize)>,
    fid: u8,
    frames_started: u64,
    frames_sent: u64,
    committed: bool,
}

/// What the host has done with the camera, for `get`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CameraView {
    pub configured: bool,
    /// The host committed a streaming format: an application has the camera open.
    pub streaming: bool,
    pub frames_sent: u64,
}

pub struct UvcDevice {
    identity: Identity,
    format: VideoFormat,
    device_descriptor: Vec<u8>,
    configuration: Vec<u8>,
    configured: Mutex<bool>,
    stream: Mutex<Stream>,
    ready: Notify,
}

impl UvcDevice {
    pub fn new(identity: Identity, format: VideoFormat) -> Arc<Self> {
        let (device_descriptor, configuration) = descriptors(&identity, format);
        Arc::new(UvcDevice {
            identity,
            format,
            device_descriptor,
            configuration,
            configured: Mutex::new(false),
            stream: Mutex::new(Stream {
                source: Source::Pattern(Pattern::Bars),
                due: false,
                sending: None,
                fid: 0,
                frames_started: 0,
                frames_sent: 0,
                committed: false,
            }),
            ready: Notify::new(),
        })
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    pub fn view(&self) -> CameraView {
        let s = self.lock();
        CameraView {
            configured: *self.configured.lock().unwrap_or_else(|e| e.into_inner()),
            streaming: s.committed,
            frames_sent: s.frames_sent,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Stream> {
        self.stream.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The probe/commit block this camera answers with: always its one format, frame and
    /// interval, whatever the host proposed (§4.3.1.1).
    fn probe(&self) -> Vec<u8> {
        let mut p = vec![0u8; PROBE_LEN];
        p[0..2].copy_from_slice(&1u16.to_le_bytes()); // bmHint: dwFrameInterval fixed
        p[2] = 1; // bFormatIndex
        p[3] = 1; // bFrameIndex
        p[4..8].copy_from_slice(&self.format.interval_100ns().to_le_bytes());
        p[18..22].copy_from_slice(&(self.format.frame_len() as u32).to_le_bytes());
        p[22..26].copy_from_slice(&(MAX_PAYLOAD as u32).to_le_bytes());
        p[26..30].copy_from_slice(&48_000_000u32.to_le_bytes());
        p[30] = 0b11; // bmFramingInfo: FID and EOF are used
        p[31] = 1; // bPreferedVersion..bMaxVersion: payload format 1
        p[32] = 1;
        p[33] = 1;
        p
    }

    /// The host stopped (or restarted) the stream: drop any half-sent frame.
    fn stop(&self) {
        let mut s = self.lock();
        s.sending = None;
        s.committed = false;
    }
}

impl VideoSink for UvcDevice {
    fn format(&self) -> VideoFormat {
        self.format
    }

    fn show_pattern(&self, pattern: Pattern) {
        self.lock().source = Source::Pattern(pattern);
    }

    fn show_frame(&self, frame: Frame) {
        debug_assert_eq!(frame.len(), self.format.frame_len());
        self.lock().source = Source::Frame(frame);
    }
}

impl Function for UvcDevice {
    fn control(&self, setup: Setup, _data: &[u8]) -> ControlReply {
        const SET_CONFIGURATION: u8 = 0x09;
        const SET_INTERFACE: u8 = 0x0B;
        const CLEAR_FEATURE: u8 = 0x01;
        const SET_CUR: u8 = 0x01;
        const GET_CUR: u8 = 0x81;
        const GET_MIN: u8 = 0x82;
        const GET_MAX: u8 = 0x83;
        const GET_RES: u8 = 0x84;
        const GET_LEN: u8 = 0x85;
        const GET_INFO: u8 = 0x86;
        const GET_DEF: u8 = 0x87;
        const VS_PROBE: u8 = 0x01;
        const VS_COMMIT: u8 = 0x02;

        match (setup.kind(), setup.recipient(), setup.request) {
            (0, 0, SET_CONFIGURATION) => {
                *self.configured.lock().unwrap_or_else(|e| e.into_inner()) = setup.value == 1;
                ControlReply::Ack
            }
            // A bulk streaming interface has only alternate setting 0, so selecting it says
            // nothing about streaming: Linux selects it before probing, Windows' usbvideo right
            // after VS_COMMIT, to start. It restarts the frame; the commit stands.
            (0, 1, SET_INTERFACE) if setup.index == VS_INTERFACE => {
                self.lock().sending = None;
                ControlReply::Ack
            }
            // A cleared halt on the streaming endpoint is how a host stops a bulk stream (UVC
            // 1.1 §2.4.3.2.3; Linux and Windows both send it).
            (0, 2, CLEAR_FEATURE) => {
                if setup.index as u8 & 0x0F == STREAM_EP {
                    self.stop();
                }
                ControlReply::Ack
            }
            // Video streaming interface requests: probe and commit.
            (1, 1, request) if setup.index & 0xFF == VS_INTERFACE => {
                let selector = setup.value.to_le_bytes()[1];
                if selector != VS_PROBE && selector != VS_COMMIT {
                    return ControlReply::Stall;
                }
                match request {
                    SET_CUR => {
                        if selector == VS_COMMIT {
                            let mut s = self.lock();
                            s.committed = true;
                            s.sending = None;
                            s.due = true;
                            drop(s);
                            self.ready.notify_one();
                        }
                        ControlReply::Ack
                    }
                    GET_CUR | GET_MIN | GET_MAX | GET_DEF => ControlReply::Data(self.probe()),
                    GET_RES => ControlReply::Data(vec![0; PROBE_LEN]),
                    GET_LEN => ControlReply::Data((PROBE_LEN as u16).to_le_bytes().to_vec()),
                    GET_INFO => ControlReply::Data(vec![0b11]),
                    _ => ControlReply::Stall,
                }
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

    fn poll_in(&self, ep: u32, max_len: usize) -> Option<Vec<u8>> {
        if ep != STREAM_EP as u32 || max_len <= HEADER_LEN {
            return None;
        }
        let mut s = self.lock();
        if s.sending.is_none() {
            if !s.due {
                return None;
            }
            s.due = false;
            let frame = match &s.source {
                Source::Pattern(p) => Arc::new(p.render(self.format, s.frames_started)),
                Source::Frame(f) => f.clone(),
            };
            s.frames_started += 1;
            s.fid ^= 1;
            s.sending = Some((frame, 0));
        }
        let fid = s.fid;
        let (frame, offset) = s.sending.as_mut().expect("set above");
        let room = max_len.min(MAX_PAYLOAD) - HEADER_LEN;
        let end = (*offset + room).min(frame.len());
        let last = end == frame.len();
        let mut payload = Vec::with_capacity(HEADER_LEN + end - *offset);
        // bHeaderLength, then bmHeaderInfo: EOH, EOF on the frame's last payload, FID.
        payload.push(HEADER_LEN as u8);
        payload.push(0x80 | if last { 0x02 } else { 0 } | fid);
        payload.extend_from_slice(&frame[*offset..end]);
        *offset = end;
        if last {
            s.sending = None;
            s.frames_sent += 1;
        }
        Some(payload)
    }

    fn has_in(&self, ep: u32) -> bool {
        ep == STREAM_EP as u32
    }

    fn ready(&self) -> &Notify {
        &self.ready
    }

    fn tick_interval(&self) -> Option<Duration> {
        Some(Duration::from_secs(1) / self.format.fps as u32)
    }

    fn tick(&self) {
        let mut s = self.lock();
        if s.committed {
            s.due = true;
            drop(s);
            self.ready.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::serve;
    use crate::server::testing::*;
    use crate::usbip::cmd_submit;
    use tokio::io::AsyncWriteExt;

    fn identity() -> Identity {
        Identity {
            vendor_id: 0x1209,
            product_id: 0x0004,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "Camera".into(),
            serial: "AH-cam".into(),
        }
    }

    /// Walk a configuration descriptor, checking every descriptor's length adds up.
    fn walk(config: &[u8]) -> Vec<(u8, u8)> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < config.len() {
            let (len, kind) = (config[i] as usize, config[i + 1]);
            assert!(
                len >= 2 && i + len <= config.len(),
                "descriptor at {i} overruns"
            );
            out.push((
                kind,
                if kind == CS_INTERFACE {
                    config[i + 2]
                } else {
                    0
                },
            ));
            i += len;
        }
        out
    }

    #[test]
    fn descriptor_layout() {
        let f = VideoFormat::default();
        let (device, config) = descriptors(&identity(), f);
        assert_eq!(
            (device.len(), device[4], device[5], device[6]),
            (18, 0xEF, 0x02, 0x01)
        );
        assert_eq!(
            u16::from_le_bytes([config[2], config[3]]) as usize,
            config.len()
        );
        let kinds = walk(&config);
        assert_eq!(
            kinds,
            vec![
                (2, 0),
                (0x0B, 0),
                (4, 0),
                (CS_INTERFACE, 1),
                (CS_INTERFACE, 2),
                (CS_INTERFACE, 3),
                (4, 0),
                (CS_INTERFACE, 1),
                (CS_INTERFACE, 4),
                (CS_INTERFACE, 5),
                (CS_INTERFACE, 0x0D),
                (5, 0),
            ]
        );
        // The VC header's wTotalLength covers header and both terminals; the VS input
        // header's covers itself, format, frame and color matching.
        let vc = 9 + 8 + 9;
        assert_eq!(
            u16::from_le_bytes([config[vc + 5], config[vc + 6]]),
            13 + 18 + 9
        );
        let vs = vc + 40 + 9;
        assert_eq!(
            u16::from_le_bytes([config[vs + 4], config[vs + 5]]),
            14 + 27 + 30 + 6
        );
    }

    #[tokio::test]
    async fn streams_frames_with_fid_and_eof() {
        let f = VideoFormat {
            width: 64,
            height: 48,
            fps: 60,
        };
        let cam = UvcDevice::new(identity(), f);
        cam.show_pattern(Pattern::Color([255, 0, 0]));
        let (mut host, dev_end) = tokio::io::duplex(256 * 1024);
        let _task = tokio::spawn(serve(dev_end, cam.clone()));

        // Probe: GET_CUR returns our format; commit starts the stream.
        let probe = control_in(&mut host, 1, [0xA1, 0x81, 0, 1, 1, 0, PROBE_LEN as u8, 0]).await;
        assert_eq!(probe.data.len(), PROBE_LEN);
        assert_eq!(
            u32::from_le_bytes(probe.data[18..22].try_into().unwrap()) as usize,
            f.frame_len()
        );
        assert_eq!(
            control_out(
                &mut host,
                2,
                [0x21, 0x01, 0, 2, 1, 0, PROBE_LEN as u8, 0],
                &probe.data
            )
            .await
            .status,
            0
        );
        assert!(cam.view().streaming);

        // A 6144-byte frame fits in one 16 KiB payload: two frames, alternating FID, EOF set.
        let mut fids = Vec::new();
        for seq in 3..5 {
            host.write_all(&cmd_submit(seq, true, 1, MAX_PAYLOAD as u32, [0; 8], &[]))
                .await
                .unwrap();
            let r = reply_dir(&mut host, true).await;
            assert_eq!(r.data.len(), HEADER_LEN + f.frame_len());
            assert_eq!(r.data[1] & 0x82, 0x82, "EOH and EOF");
            let [y, u, v] = agent_hardware_core::yuv([255, 0, 0]);
            assert_eq!(&r.data[2..6], &[y, u, y, v], "red, in YUYV");
            fids.push(r.data[1] & 1);
        }
        assert_ne!(fids[0], fids[1]);
        assert_eq!(cam.view().frames_sent, 2);
    }

    #[tokio::test]
    async fn large_frames_span_payloads() {
        let f = VideoFormat {
            width: 320,
            height: 240,
            fps: 60,
        };
        let cam = UvcDevice::new(identity(), f);
        let (mut host, dev_end) = tokio::io::duplex(1024 * 1024);
        let _task = tokio::spawn(serve(dev_end, cam.clone()));
        let probe = control_in(&mut host, 1, [0xA1, 0x81, 0, 1, 1, 0, PROBE_LEN as u8, 0]).await;
        control_out(
            &mut host,
            2,
            [0x21, 0x01, 0, 2, 1, 0, PROBE_LEN as u8, 0],
            &probe.data,
        )
        .await;

        let mut received = 0;
        let mut seq = 3;
        loop {
            host.write_all(&cmd_submit(seq, true, 1, MAX_PAYLOAD as u32, [0; 8], &[]))
                .await
                .unwrap();
            seq += 1;
            let r = reply_dir(&mut host, true).await;
            received += r.data.len() - HEADER_LEN;
            if r.data[1] & 0x02 != 0 {
                assert!(r.data.len() < MAX_PAYLOAD, "the last payload is short");
                break;
            }
            assert_eq!(r.data.len(), MAX_PAYLOAD);
        }
        assert_eq!(received, f.frame_len());
    }
}
