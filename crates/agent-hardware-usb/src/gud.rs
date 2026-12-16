//! A monitor: the Generic USB Display protocol (GUD; include/drm/gud.h and the host driver in
//! drivers/gpu/drm/gud, in Linux since 5.13). The host's `gud` driver makes the device a DRM
//! connector like any monitor's, so compositors extend the desktop onto it and draw. Every
//! update arrives here as pixels: what the OS shows on this screen is exactly what the device
//! holds, with no screen capture involved.
//!
//! The protocol is vendor control requests on endpoint 0 to describe the display and set its
//! state, and pixel data on one bulk OUT endpoint, each transfer announced by a SET_BUFFER
//! request with the rectangle it covers. The device offers one pixel format (XRGB8888), no
//! compression, and one connector, always connected while plugged; its modes and an EDID
//! (VESA E-EDID 1.4) describe a monitor of the agent's chosen native size.

use crate::descriptors::{self, Identity};
use crate::server::{standard, ControlReply, Function, Setup};
use agent_hardware_core::{DisplayMode, Monitor, Picture};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;
use web_time::Instant;

const BULK_EP: u8 = 1;

/// The largest strip of pixels the host sends in one bulk transfer (the descriptor's
/// max_buffer_size); gud splits bigger updates into strips of whole rows. Without it the host
/// sends a whole frame at once (8 MB at 1920x1080), and under QEMU 8.2's xHCI such transfers,
/// spread over a thousand scattered pages, never reached the device: gud's flushes timed out
/// on four boots out of four, and with 256 KiB they went through on every boot. One row of the
/// widest mode (3840 pixels, 15 KiB) still fits many times over.
const MAX_BUFFER: u32 = 256 * 1024;

/// GUD_DISPLAY_MAGIC: the descriptor's first word.
const MAGIC: u32 = 0x1d50_614d;

// Requests (gud.h), vendor requests to the interface; wValue is a connector index where one
// applies, and 0 otherwise.
const GET_STATUS: u8 = 0x00;
const GET_DESCRIPTOR: u8 = 0x01;
const GET_FORMATS: u8 = 0x40;
const GET_PROPERTIES: u8 = 0x41;
const GET_CONNECTORS: u8 = 0x50;
const GET_CONNECTOR_PROPERTIES: u8 = 0x51;
const GET_CONNECTOR_TV_MODE_VALUES: u8 = 0x52;
const SET_CONNECTOR_FORCE_DETECT: u8 = 0x53;
const GET_CONNECTOR_STATUS: u8 = 0x54;
const GET_CONNECTOR_MODES: u8 = 0x55;
const GET_CONNECTOR_EDID: u8 = 0x56;
const SET_BUFFER: u8 = 0x60;
const SET_STATE_CHECK: u8 = 0x61;
const SET_STATE_COMMIT: u8 = 0x62;
const SET_CONTROLLER_ENABLE: u8 = 0x63;
const SET_DISPLAY_ENABLE: u8 = 0x64;

// GET_STATUS answers: how the last request went. The host asks after a stalled request.
const STATUS_OK: u8 = 0x00;
const STATUS_REQUEST_NOT_SUPPORTED: u8 = 0x02;
const STATUS_PROTOCOL_ERROR: u8 = 0x03;
const STATUS_INVALID_PARAMETER: u8 = 0x04;

/// GUD_PIXEL_FORMAT_XRGB8888: 32 bits a pixel, little-endian, so bytes blue, green, red, unused.
/// The format compositors draw in; offering RGB565 too would make the host prefer 16 bits.
const FORMAT_XRGB8888: u8 = 0x80;
const BYTES_PER_PIXEL: usize = 4;

/// GUD_CONNECTOR_TYPE_HDMI: an external monitor, as compositors treat it (a "panel" would be
/// taken for a laptop's built-in screen).
const CONNECTOR_HDMI: u8 = 7;
const CONNECTOR_CONNECTED: u8 = 0x01;

// Mode flags (gud_display_mode_req.flags).
const MODE_PHSYNC: u32 = 1 << 0;
const MODE_NVSYNC: u32 = 1 << 3;
const MODE_PREFERRED: u32 = 1 << 10;

/// Sizes below the native one the monitor also offers, as monitors do, so the OS's display
/// settings have a choice; each where it fits.
const OTHER_SIZES: [(u32, u32); 9] = [
    (2560, 1440),
    (1920, 1200),
    (1920, 1080),
    (1680, 1050),
    (1600, 900),
    (1280, 1024),
    (1280, 800),
    (1280, 720),
    (1024, 768),
];

/// The smallest mode the host may set: VGA.
const MIN_SIZE: (u32, u32) = (640, 480);

/// One video timing (gud_display_mode_req): pixel clock in kHz and the horizontal and
/// vertical active, sync and total counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    pub clock_khz: u32,
    pub hdisplay: u16,
    pub hsync_start: u16,
    pub hsync_end: u16,
    pub htotal: u16,
    pub vdisplay: u16,
    pub vsync_start: u16,
    pub vsync_end: u16,
    pub vtotal: u16,
    pub flags: u32,
}

impl Timing {
    /// VESA CVT 1.2 reduced blanking (v1), the timing flat panels use: 160 pixels of
    /// horizontal blanking (48 front porch, 32 sync), at least 460 µs of vertical blanking
    /// with a 3-line front porch, and a sync length that tells the aspect ratio.
    pub fn cvt_rb(width: u32, height: u32, refresh: u32) -> Timing {
        let vsync = match (
            width * 3 == height * 4,
            width * 9 == height * 16,
            width * 10 == height * 16,
            width * 4 == height * 5 || width * 9 == height * 15,
        ) {
            (true, _, _, _) => 4,
            (_, true, _, _) => 5,
            (_, _, true, _) => 6,
            (_, _, _, true) => 7,
            _ => 10,
        };
        let htotal = width + 160;
        let line_us = (1_000_000.0 / refresh as f64 - 460.0) / height as f64;
        let vblank = ((460.0 / line_us).floor() as u32 + 1).max(3 + vsync + 6);
        let vtotal = height + vblank;
        // The pixel clock is a multiple of 0.25 MHz, rounded down.
        let clock_khz =
            (refresh as f64 * htotal as f64 * vtotal as f64 / 1000.0 / 250.0).floor() as u32 * 250;
        Timing {
            clock_khz,
            hdisplay: width as u16,
            hsync_start: (width + 48) as u16,
            hsync_end: (width + 80) as u16,
            htotal: htotal as u16,
            vdisplay: height as u16,
            vsync_start: (height + 3) as u16,
            vsync_end: (height + 3 + vsync) as u16,
            vtotal: vtotal as u16,
            flags: MODE_PHSYNC | MODE_NVSYNC,
        }
    }

    /// The refresh rate this timing gives, in Hz.
    pub fn refresh(&self) -> f64 {
        self.clock_khz as f64 * 1000.0 / (self.htotal as f64 * self.vtotal as f64)
    }

    fn encode(&self) -> [u8; 24] {
        let mut b = [0u8; 24];
        b[0..4].copy_from_slice(&self.clock_khz.to_le_bytes());
        for (i, v) in [
            self.hdisplay,
            self.hsync_start,
            self.hsync_end,
            self.htotal,
            self.vdisplay,
            self.vsync_start,
            self.vsync_end,
            self.vtotal,
        ]
        .iter()
        .enumerate()
        {
            b[4 + 2 * i..6 + 2 * i].copy_from_slice(&v.to_le_bytes());
        }
        b[20..24].copy_from_slice(&self.flags.to_le_bytes());
        b
    }

    fn decode(b: &[u8]) -> Option<Timing> {
        let word = |at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
        (b.len() >= 24).then(|| Timing {
            clock_khz: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            hdisplay: word(4),
            hsync_start: word(6),
            hsync_end: word(8),
            htotal: word(10),
            vdisplay: word(12),
            vsync_start: word(14),
            vsync_end: word(16),
            vtotal: word(18),
            flags: u32::from_le_bytes([b[20], b[21], b[22], b[23]]),
        })
    }
}

/// The modes the monitor offers: the native one first, marked preferred, then smaller
/// standard sizes at up to 60 Hz.
pub fn modes(native: DisplayMode) -> Vec<Timing> {
    let mut list = vec![Timing {
        flags: Timing::cvt_rb(native.width, native.height, native.refresh).flags | MODE_PREFERRED,
        ..Timing::cvt_rb(native.width, native.height, native.refresh)
    }];
    for (w, h) in OTHER_SIZES {
        if w <= native.width && h <= native.height && (w, h) != (native.width, native.height) {
            list.push(Timing::cvt_rb(w, h, native.refresh.min(60)));
        }
    }
    list
}

/// The physical size of a screen of this many pixels at 96 pixels an inch, in millimetres:
/// the density desktops are designed for, so the OS chooses no scaling for it (1920x1080 is a
/// 23" monitor).
fn size_mm(pixels: u32) -> u32 {
    (pixels as f64 * 25.4 / 96.0).round() as u32
}

/// The monitor's EDID (VESA E-EDID 1.4, one 128-byte block): manufacturer "AHW", a digital
/// 8-bit HDMI input, sRGB, the native mode as the preferred detailed timing, then the
/// monitor's name and serial number.
///
/// Desktops tell identical monitors apart by the serial (GNOME's monitors.xml, KDE's
/// kscreen and Windows key their saved layouts on it), so each display's must differ.
/// The text field holds 13 characters (E-EDID 1.4 section 3.10.3.1), and the serial ends
/// in the device id while its start is shared by every device of the daemon: the field
/// keeps the end. The numeric serial (bytes 12-15) is a hash of the whole serial.
pub fn edid(native: DisplayMode, serial: &str) -> Vec<u8> {
    let serial: Vec<u8> = serial
        .bytes()
        .filter(|b| b.is_ascii_graphic() || *b == b' ')
        .collect();
    // FNV-1a, 32-bit: stable across runs and platforms, unlike std's hasher.
    let number = serial.iter().fold(0x811c_9dc5u32, |h, b| {
        (h ^ *b as u32).wrapping_mul(0x0100_0193)
    });
    let serial = &serial[serial.len().saturating_sub(13)..];
    let t = Timing::cvt_rb(native.width, native.height, native.refresh);
    let (w_mm, h_mm) = (size_mm(native.width), size_mm(native.height));
    let mut e = vec![0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
    // A PNP id: three letters of five bits each, 'A' = 1, big-endian.
    let id = b"AHW"
        .iter()
        .fold(0u16, |acc, c| (acc << 5) | (c - b'@') as u16);
    e.extend_from_slice(&id.to_be_bytes());
    e.extend_from_slice(&1u16.to_le_bytes()); // product code
    e.extend_from_slice(&number.to_le_bytes()); // serial number, also as text below
    e.extend_from_slice(&[1, (2026 - 1990) as u8]); // week, year of manufacture (from 1990)
    e.extend_from_slice(&[1, 4]); // EDID 1.4
    e.push(0x80 | 0x20 | 0x02); // digital, 8 bits a color, HDMI-a
    e.push(w_mm.div_ceil(10).min(255) as u8); // screen size in cm
    e.push(h_mm.div_ceil(10).min(255) as u8);
    e.push(120); // gamma 2.2
    e.push(0x06); // RGB 4:4:4, sRGB the default color space, preferred timing is native
                  // Chromaticity: sRGB's primaries and D65 white, as 10-bit fractions.
    e.extend_from_slice(&[0xEE, 0x91, 0xA3, 0x54, 0x4C, 0x99, 0x26, 0x0F, 0x50, 0x54]);
    e.extend_from_slice(&[0, 0, 0]); // no established timings
    for _ in 0..8 {
        e.extend_from_slice(&[0x01, 0x01]); // no standard timings
    }
    // Descriptor 1: the preferred detailed timing.
    let (hblank, vblank) = (t.htotal - t.hdisplay, t.vtotal - t.vdisplay);
    let (hfront, hsync) = (t.hsync_start - t.hdisplay, t.hsync_end - t.hsync_start);
    let (vfront, vsync) = (t.vsync_start - t.vdisplay, t.vsync_end - t.vsync_start);
    let hi = |a: u16, b: u16| (((a >> 8) as u8) << 4) | (b >> 8) as u8;
    e.extend_from_slice(&((t.clock_khz / 10) as u16).to_le_bytes());
    e.extend_from_slice(&[t.hdisplay as u8, hblank as u8, hi(t.hdisplay, hblank)]);
    e.extend_from_slice(&[t.vdisplay as u8, vblank as u8, hi(t.vdisplay, vblank)]);
    e.extend_from_slice(&[
        hfront as u8,
        hsync as u8,
        ((vfront as u8 & 0x0F) << 4) | (vsync as u8 & 0x0F),
    ]);
    e.push(
        (((hfront >> 8) as u8 & 3) << 6)
            | (((hsync >> 8) as u8 & 3) << 4)
            | (((vfront >> 4) as u8 & 3) << 2)
            | ((vsync >> 4) as u8 & 3),
    );
    e.extend_from_slice(&[w_mm as u8, h_mm as u8, hi(w_mm as u16, h_mm as u16), 0, 0]);
    e.push(0x18 | 0x02); // digital separate sync, vertical negative, horizontal positive
                         // Descriptors 2 and 3: text, 13 bytes ended by a newline and padded with spaces.
    for (tag, text) in [(0xFC, &b"agent-hw"[..]), (0xFF, serial)] {
        e.extend_from_slice(&[0, 0, 0, tag, 0]);
        let mut field = text.to_vec();
        if field.len() < 13 {
            field.push(b'\n');
        }
        field.resize(13, b' ');
        e.extend_from_slice(&field);
    }
    // Descriptor 4: unused (dummy).
    e.extend_from_slice(&[0, 0, 0, 0x10, 0]);
    e.extend_from_slice(&[0; 13]);
    e.push(0); // no extension blocks
    let sum = e.iter().fold(0u8, |a, b| a.wrapping_add(*b));
    e.push(0u8.wrapping_sub(sum));
    e
}

/// A strip of pixels announced by SET_BUFFER, arriving on the bulk endpoint.
struct Strip {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    data: Vec<u8>,
}

struct Screen {
    configured: bool,
    /// GET_STATUS's answer: how the last request went.
    status: u8,
    /// A state the host checked and will commit.
    checked: Option<Timing>,
    /// The mode the host drives, once committed.
    mode: Option<Timing>,
    controller: bool,
    display: bool,
    /// The picture, `width * height` XRGB8888 pixels of the mode.
    pixels: Vec<u8>,
    strip: Option<Strip>,
    updates: u64,
    bytes: u64,
    last_update: Option<Instant>,
    /// The rectangle the last update covered: x, y, width, height.
    last_rect: Option<[u32; 4]>,
    modesets: u64,
    rejected: u64,
}

impl Screen {
    fn size(&self) -> Option<(usize, usize)> {
        self.mode
            .map(|m| (m.hdisplay as usize, m.vdisplay as usize))
    }
}

pub struct GudDisplay {
    identity: Identity,
    device_descriptor: Vec<u8>,
    configuration: Vec<u8>,
    native: DisplayMode,
    modes: Vec<Timing>,
    edid: Vec<u8>,
    max: (u32, u32),
    screen: Mutex<Screen>,
    ready: Notify,
}

/// Configuration 1: one vendor-specific interface (class 0xFF, as the gud driver matches it)
/// with one bulk OUT endpoint for pixels, 512-byte packets at high speed.
fn configuration() -> Vec<u8> {
    let mut body = vec![9, descriptors::DT_INTERFACE, 0, 0, 1, 0xFF, 0, 0, 0];
    body.extend_from_slice(&[7, descriptors::DT_ENDPOINT, BULK_EP, 0x02, 0x00, 0x02, 0]);
    let total = (9 + body.len()) as u16;
    let mut c = vec![9, descriptors::DT_CONFIGURATION];
    c.extend_from_slice(&total.to_le_bytes());
    c.extend_from_slice(&[1, 1, 0, 0x80, 250]);
    c.extend(body);
    c
}

impl GudDisplay {
    pub fn new(identity: Identity, native: DisplayMode) -> Arc<Self> {
        let modes = modes(native);
        let max = modes.iter().fold((0, 0), |(w, h), m| {
            (w.max(m.hdisplay as u32), h.max(m.vdisplay as u32))
        });
        Arc::new(GudDisplay {
            device_descriptor: descriptors::device(&identity, 64, 0, 0, 0),
            configuration: configuration(),
            edid: edid(native, &identity.serial),
            identity,
            native,
            modes,
            max,
            screen: Mutex::new(Screen {
                configured: false,
                status: STATUS_OK,
                checked: None,
                mode: None,
                controller: false,
                display: false,
                pixels: Vec::new(),
                strip: None,
                updates: 0,
                bytes: 0,
                last_update: None,
                last_rect: None,
                modesets: 0,
                rejected: 0,
            }),
            ready: Notify::new(),
        })
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    pub fn native(&self) -> DisplayMode {
        self.native
    }

    fn lock(&self) -> MutexGuard<'_, Screen> {
        self.screen.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn configured(&self) -> bool {
        self.lock().configured
    }

    pub fn view(&self) -> Value {
        let s = self.lock();
        json!({
            "configured": s.configured,
            "native": self.native.name(),
            "mode": s.mode.map(|m| format!("{}x{}@{}", m.hdisplay, m.vdisplay, m.refresh().round())),
            // The OS drives the display (its CRTC is on) and has it lit (not blanked or asleep).
            "active": s.controller,
            "on": s.controller && s.display && s.mode.is_some(),
            "updates": s.updates,
            "bytes": s.bytes,
            "ms_since_update": s.last_update.map(|t| t.elapsed().as_millis() as u64),
            "last_update_rect": s.last_rect,
            "modesets": s.modesets,
            "rejected": s.rejected,
        })
    }

    /// The 30-byte gud_display_descriptor_req: version 1, no flags, no compression, the
    /// largest transfer, and the size limits.
    fn descriptor(&self) -> Vec<u8> {
        let mut d = MAGIC.to_le_bytes().to_vec();
        d.push(1);
        d.extend_from_slice(&0u32.to_le_bytes());
        d.push(0);
        d.extend_from_slice(&MAX_BUFFER.to_le_bytes());
        for v in [MIN_SIZE.0, self.max.0, MIN_SIZE.1, self.max.1] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        d
    }

    fn get(&self, request: u8, connector: u16) -> std::result::Result<Vec<u8>, u8> {
        let connector_request = matches!(
            request,
            GET_CONNECTOR_PROPERTIES
                | GET_CONNECTOR_TV_MODE_VALUES
                | GET_CONNECTOR_STATUS
                | GET_CONNECTOR_MODES
                | GET_CONNECTOR_EDID
        );
        if connector_request && connector != 0 {
            return Err(STATUS_INVALID_PARAMETER);
        }
        Ok(match request {
            GET_DESCRIPTOR => self.descriptor(),
            GET_FORMATS => vec![FORMAT_XRGB8888],
            // No plane properties (rotation), no connector properties (TV margins, backlight).
            GET_PROPERTIES | GET_CONNECTOR_PROPERTIES => Vec::new(),
            GET_CONNECTORS => {
                let mut c = vec![CONNECTOR_HDMI];
                c.extend_from_slice(&0u32.to_le_bytes()); // no flags: status needs no polling
                c
            }
            GET_CONNECTOR_STATUS => vec![CONNECTOR_CONNECTED],
            GET_CONNECTOR_MODES => self.modes.iter().flat_map(Timing::encode).collect(),
            GET_CONNECTOR_EDID => self.edid.clone(),
            _ => return Err(STATUS_REQUEST_NOT_SUPPORTED),
        })
    }

    fn set(&self, s: &mut Screen, request: u8, data: &[u8]) -> std::result::Result<(), u8> {
        let byte = || data.first().copied().ok_or(STATUS_PROTOCOL_ERROR);
        match request {
            SET_CONNECTOR_FORCE_DETECT => Ok(()),
            // gud_state_req: the mode, the format, the connector, then properties (none we
            // offered, so any are ignored).
            SET_STATE_CHECK => {
                let mode = Timing::decode(data).ok_or(STATUS_PROTOCOL_ERROR)?;
                let (format, connector) = (data.get(24).copied(), data.get(25).copied());
                let (w, h) = (mode.hdisplay as u32, mode.vdisplay as u32);
                if format != Some(FORMAT_XRGB8888)
                    || connector != Some(0)
                    || w < MIN_SIZE.0
                    || h < MIN_SIZE.1
                    || w > self.max.0
                    || h > self.max.1
                {
                    return Err(STATUS_INVALID_PARAMETER);
                }
                s.checked = Some(mode);
                Ok(())
            }
            SET_STATE_COMMIT => {
                let mode = s.checked.take().ok_or(STATUS_PROTOCOL_ERROR)?;
                if s.size() != Some((mode.hdisplay as usize, mode.vdisplay as usize)) {
                    // A new size starts black, as a monitor shows nothing until drawn on.
                    s.pixels =
                        vec![0; mode.hdisplay as usize * mode.vdisplay as usize * BYTES_PER_PIXEL];
                    s.updates = 0;
                    s.last_update = None;
                    s.last_rect = None;
                }
                s.mode = Some(mode);
                s.strip = None;
                s.modesets += 1;
                Ok(())
            }
            SET_CONTROLLER_ENABLE => {
                s.controller = byte()? != 0;
                Ok(())
            }
            SET_DISPLAY_ENABLE => {
                s.display = byte()? != 0;
                Ok(())
            }
            // gud_set_buffer_req: x, y, width, height, length, compression, compressed length.
            SET_BUFFER => {
                if data.len() < 25 {
                    return Err(STATUS_PROTOCOL_ERROR);
                }
                let word = |at: usize| {
                    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
                        as usize
                };
                let (x, y, width, height, length, compression) =
                    (word(0), word(4), word(8), word(12), word(16), data[20]);
                let (w, h) = s.size().ok_or(STATUS_PROTOCOL_ERROR)?;
                if compression != 0
                    || width == 0
                    || height == 0
                    || x + width > w
                    || y + height > h
                    || length != width * height * BYTES_PER_PIXEL
                {
                    return Err(STATUS_INVALID_PARAMETER);
                }
                s.strip = Some(Strip {
                    x,
                    y,
                    width,
                    height,
                    data: Vec::with_capacity(length),
                });
                Ok(())
            }
            _ => Err(STATUS_REQUEST_NOT_SUPPORTED),
        }
    }
}

impl Function for GudDisplay {
    fn control(&self, setup: Setup, data: &[u8]) -> ControlReply {
        const SET_CONFIGURATION: u8 = 0x09;
        let input = setup.request_type & 0x80 != 0;
        match (setup.kind(), setup.recipient()) {
            (0, 0) if setup.request == SET_CONFIGURATION => {
                self.lock().configured = setup.value == 1;
                ControlReply::Ack
            }
            (2, 1) if setup.index == 0 => {
                let mut s = self.lock();
                if input && setup.request == GET_STATUS {
                    return ControlReply::Data(vec![s.status]);
                }
                let result = if input {
                    self.get(setup.request, setup.value).map(|mut d| {
                        d.truncate(setup.length as usize);
                        ControlReply::Data(d)
                    })
                } else {
                    self.set(&mut s, setup.request, data)
                        .map(|()| ControlReply::Ack)
                };
                match result {
                    Ok(reply) => {
                        s.status = STATUS_OK;
                        reply
                    }
                    // A stall makes the host ask GET_STATUS what went wrong.
                    Err(status) => {
                        s.status = status;
                        s.rejected += 1;
                        ControlReply::Stall
                    }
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

    fn poll_in(&self, _ep: u32, _max_len: usize) -> Option<Vec<u8>> {
        None
    }

    fn has_in(&self, _ep: u32) -> bool {
        false
    }

    fn ready(&self) -> &Notify {
        &self.ready
    }

    fn has_out(&self, ep: u32) -> bool {
        ep == BULK_EP as u32
    }

    /// Pixels for the strip SET_BUFFER announced, tightly packed rows, perhaps over several
    /// transfers. Once all have come they go into the picture.
    fn bulk_out(&self, ep: u32, data: &[u8]) -> bool {
        if ep != BULK_EP as u32 {
            return false;
        }
        let mut s = self.lock();
        let Some(strip) = s.strip.as_mut() else {
            return false;
        };
        let want = strip.width * strip.height * BYTES_PER_PIXEL;
        if strip.data.len() + data.len() > want {
            s.strip = None;
            s.rejected += 1;
            return false;
        }
        strip.data.extend_from_slice(data);
        if strip.data.len() < want {
            return true;
        }
        let strip = s.strip.take().expect("a strip");
        let width = s.size().map_or(0, |(w, _)| w);
        let row = strip.width * BYTES_PER_PIXEL;
        for (i, src) in strip.data.chunks_exact(row).enumerate() {
            let at = ((strip.y + i) * width + strip.x) * BYTES_PER_PIXEL;
            s.pixels[at..at + row].copy_from_slice(src);
        }
        s.updates += 1;
        s.bytes += want as u64;
        s.last_update = Some(Instant::now());
        s.last_rect = Some([strip.x, strip.y, strip.width, strip.height].map(|v| v as u32));
        true
    }
}

impl Monitor for GudDisplay {
    fn picture(&self) -> Option<Picture> {
        let s = self.lock();
        let (w, h) = s.size()?;
        let rgb = s
            .pixels
            .chunks_exact(BYTES_PER_PIXEL)
            .flat_map(|p| [p[2], p[1], p[0]])
            .collect();
        Some(Picture {
            width: w as u32,
            height: h as u32,
            rgb,
            updates: s.updates,
            since_update: s.last_update.map(|t| t.elapsed()),
            last_rect: s.last_rect,
            on: s.controller && s.display,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(native: DisplayMode) -> Arc<GudDisplay> {
        let identity = Identity {
            vendor_id: 0x1d50,
            product_id: 0x614d,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "Display".into(),
            serial: "AH1-display1".into(),
        };
        GudDisplay::new(identity, native)
    }

    fn vendor(input: bool, request: u8, value: u16, length: u16) -> Setup {
        Setup {
            request_type: if input { 0xC1 } else { 0x41 },
            request,
            value,
            index: 0,
            length,
        }
    }

    fn get(d: &GudDisplay, request: u8, value: u16) -> Vec<u8> {
        match d.control(vendor(true, request, value, 4096), &[]) {
            ControlReply::Data(v) => v,
            other => panic!("{request:#x}: {other:?}"),
        }
    }

    fn set(d: &GudDisplay, request: u8, data: &[u8]) -> ControlReply {
        d.control(vendor(false, request, 0, data.len() as u16), data)
    }

    #[test]
    fn cvt_reduced_blanking_matches_vesa() {
        // VESA's CVT-RB 1920x1080 at 60 Hz: 138.5 MHz, 2080 x 1111 total (DMT 0x52).
        let t = Timing::cvt_rb(1920, 1080, 60);
        assert_eq!((t.clock_khz, t.htotal, t.vtotal), (138_500, 2080, 1111));
        assert_eq!(
            (t.hsync_start, t.hsync_end, t.vsync_start, t.vsync_end),
            (1968, 2000, 1083, 1088)
        );
        // 1280x800 (16:10) at 60 Hz: 71 MHz, 1440 x 823 (DMT 0x1B).
        let t = Timing::cvt_rb(1280, 800, 60);
        assert_eq!(
            (t.clock_khz, t.htotal, t.vtotal, t.vsync_end - t.vsync_start),
            (71_000, 1440, 823, 6)
        );
        assert!((t.refresh() - 59.91).abs() < 0.01, "{}", t.refresh());
    }

    #[test]
    fn edid_is_a_valid_block_describing_the_monitor() {
        let e = edid(
            DisplayMode {
                width: 1920,
                height: 1080,
                refresh: 60,
            },
            "AH1-display1",
        );
        assert_eq!(e.len(), 128);
        assert_eq!(&e[..8], &[0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0]);
        assert_eq!(e.iter().fold(0u8, |a, b| a.wrapping_add(*b)), 0, "checksum");
        assert_eq!(&e[8..10], &[0x05, 0x17], "AHW");
        // The detailed timing: 138.5 MHz, 1920 active + 160 blank, 1080 + 31.
        assert_eq!(u16::from_le_bytes([e[54], e[55]]), 13850);
        assert_eq!(
            (
                e[56] as u16 | ((e[58] as u16 >> 4) << 8),
                e[57] as u16 | ((e[58] as u16 & 0xF) << 8)
            ),
            (1920, 160)
        );
        assert_eq!(
            (
                e[59] as u16 | ((e[61] as u16 >> 4) << 8),
                e[60] as u16 | ((e[61] as u16 & 0xF) << 8)
            ),
            (1080, 31)
        );
        // 96 dpi: 508 x 286 mm.
        assert_eq!(
            (
                e[66] as u16 | ((e[68] as u16 >> 4) << 8),
                e[67] as u16 | ((e[68] as u16 & 0xF) << 8)
            ),
            (508, 286)
        );
        // Descriptors at 72 and 90: the name and the serial number.
        assert_eq!(&e[72..77], &[0, 0, 0, 0xFC, 0]);
        assert_eq!(&e[77..86], b"agent-hw\n");
        assert_eq!(&e[90..95], &[0, 0, 0, 0xFF, 0]);
        assert_eq!(&e[95..108], b"AH1-display1\n");
        // Two displays of one daemon: the same start, too long for the field, and still
        // told apart, in the text and in the number.
        let one = edid(DisplayMode::default(), "AH2412768-display1");
        let two = edid(DisplayMode::default(), "AH2412768-display2");
        assert_eq!(
            (&one[95..108], &two[95..108]),
            (&b"2768-display1"[..], &b"2768-display2"[..])
        );
        assert_ne!(one[12..16], two[12..16]);
    }

    #[test]
    fn the_host_probes_and_sets_a_mode() {
        let d = display(DisplayMode {
            width: 1280,
            height: 800,
            refresh: 60,
        });
        let desc = get(&d, GET_DESCRIPTOR, 0);
        assert_eq!(desc.len(), 30);
        assert_eq!(u32::from_le_bytes(desc[0..4].try_into().unwrap()), MAGIC);
        assert_eq!(desc[4], 1, "version");
        assert_eq!(
            u32::from_le_bytes(desc[18..22].try_into().unwrap()),
            1280,
            "max width"
        );
        assert_eq!(get(&d, GET_FORMATS, 0), [FORMAT_XRGB8888]);
        assert_eq!(get(&d, GET_PROPERTIES, 0), Vec::<u8>::new());
        assert_eq!(get(&d, GET_CONNECTORS, 0), [CONNECTOR_HDMI, 0, 0, 0, 0]);
        assert_eq!(get(&d, GET_CONNECTOR_STATUS, 0), [CONNECTOR_CONNECTED]);
        let modes = get(&d, GET_CONNECTOR_MODES, 0);
        assert_eq!(modes.len() % 24, 0);
        let first = Timing::decode(&modes).unwrap();
        assert_eq!(
            (first.hdisplay, first.vdisplay, first.flags & MODE_PREFERRED),
            (1280, 800, MODE_PREFERRED)
        );
        let sizes: Vec<_> = modes
            .chunks(24)
            .map(|m| Timing::decode(m).unwrap())
            .map(|t| (t.hdisplay, t.vdisplay))
            .collect();
        assert_eq!(sizes, [(1280, 800), (1280, 720), (1024, 768)]);
        assert_eq!(get(&d, GET_CONNECTOR_EDID, 0).len(), 128);
        // Another connector, or an unknown request: a stall, and GET_STATUS says why.
        assert_eq!(
            d.control(vendor(true, GET_CONNECTOR_MODES, 1, 64), &[]),
            ControlReply::Stall
        );
        assert_eq!(get(&d, GET_STATUS, 0), [STATUS_INVALID_PARAMETER]);
        assert_eq!(
            d.control(vendor(true, 0x7F, 0, 64), &[]),
            ControlReply::Stall
        );
        assert_eq!(get(&d, GET_STATUS, 0), [STATUS_REQUEST_NOT_SUPPORTED]);
        assert!(d.picture().is_none(), "no picture before a mode is set");

        // The host sets 1280x720, as gud_pipe_check and gud_pipe_update do.
        let mut state = Timing::cvt_rb(1280, 720, 60).encode().to_vec();
        state.extend_from_slice(&[FORMAT_XRGB8888, 0]);
        assert_eq!(set(&d, SET_STATE_CHECK, &state), ControlReply::Ack);
        assert_eq!(set(&d, SET_CONTROLLER_ENABLE, &[1]), ControlReply::Ack);
        assert_eq!(set(&d, SET_STATE_COMMIT, &[]), ControlReply::Ack);
        assert_eq!(set(&d, SET_DISPLAY_ENABLE, &[1]), ControlReply::Ack);
        let p = d.picture().unwrap();
        assert_eq!((p.width, p.height, p.on, p.updates), (1280, 720, true, 0));
        assert!(p.rgb.iter().all(|&b| b == 0), "black until drawn");

        // A red 4x2 rectangle at (10, 20), in two transfers.
        let mut buffer = Vec::new();
        for v in [10u32, 20, 4, 2, 32] {
            buffer.extend_from_slice(&v.to_le_bytes());
        }
        buffer.push(0);
        buffer.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(set(&d, SET_BUFFER, &buffer), ControlReply::Ack);
        let red: Vec<u8> = (0..8).flat_map(|_| [0x00, 0x00, 0xFF, 0x00]).collect();
        assert!(d.bulk_out(1, &red[..20]));
        assert_eq!(
            d.picture().unwrap().updates,
            0,
            "not until the strip is whole"
        );
        assert!(d.bulk_out(1, &red[20..]));
        let p = d.picture().unwrap();
        assert_eq!(p.updates, 1);
        let px = |x: usize, y: usize| &p.rgb[(y * 1280 + x) * 3..(y * 1280 + x) * 3 + 3];
        assert_eq!(
            (px(10, 20), px(13, 21), px(14, 21), px(9, 20)),
            (
                &[255, 0, 0][..],
                &[255, 0, 0][..],
                &[0, 0, 0][..],
                &[0, 0, 0][..]
            )
        );
        // Data with no SET_BUFFER before it stalls; so does a rectangle off the screen.
        assert!(!d.bulk_out(1, &red));
        buffer[0..4].copy_from_slice(&1278u32.to_le_bytes());
        assert_eq!(set(&d, SET_BUFFER, &buffer), ControlReply::Stall);
        // Bigger than the monitor: refused at the check.
        let mut big = Timing::cvt_rb(1920, 1080, 60).encode().to_vec();
        big.extend_from_slice(&[FORMAT_XRGB8888, 0]);
        assert_eq!(set(&d, SET_STATE_CHECK, &big), ControlReply::Stall);
        assert_eq!(d.view()["mode"], "1280x720@60");
    }
}
