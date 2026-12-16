//! A USB mass storage device: the Bulk-Only Transport (USB Mass Storage Class Bulk-Only
//! Transport 1.0, "BOT") carrying SCSI commands (SPC-2, SBC-2), the protocol of every USB stick.
//!
//! The host sends a 31-byte Command Block Wrapper on the bulk OUT endpoint, moves data on
//! bulk IN or OUT, and reads a 13-byte Command Status Wrapper back on bulk IN (BOT §5). Every
//! OS's in-box driver takes it (`usb-storage`, `USBSTOR.SYS`, macOS's mass storage driver),
//! which UAS (USB Attached SCSI, which needs streams and super speed) would not.
//!
//! The medium is a [`BlockStore`] of 512-byte blocks. The device reports itself removable, so
//! the host's "eject" (START STOP UNIT with LoEj) leaves it present with no medium, as a card
//! reader with the card taken out; [`MscView::ejected`] shows the host did that.

use crate::descriptors::{self, Identity};
use crate::server::{standard, ControlReply, Function, Setup};
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

pub const BLOCK_SIZE: usize = 512;
const IN_EP: u8 = 1;
const OUT_EP: u8 = 2;
/// Bulk endpoints at high speed always have 512-byte packets (USB 2.0 §5.8.3).
const MAX_PACKET: u16 = 512;
const CBW_LEN: usize = 31;
const CBW_SIGNATURE: u32 = 0x4342_5355; // "USBC"
const CSW_SIGNATURE: u32 = 0x5342_5355; // "USBS"
/// The largest data phase served, to bound memory on a corrupt CBW: 32 MiB, above any OS's
/// largest transfer (Linux defaults to 240 blocks, at most 32767).
const MAX_DATA: usize = 32 * 1024 * 1024;

/// Storage of 512-byte blocks behind a mass storage device.
pub trait BlockStore: Send + Sync {
    fn block_count(&self) -> u64;
    /// Fill `buf` (a whole number of blocks) from block `lba` on.
    fn read(&self, lba: u64, buf: &mut [u8]) -> std::io::Result<()>;
    fn write(&self, lba: u64, data: &[u8]) -> std::io::Result<()>;
}

/// Blocks in a file: a disk image. Writes go straight to the file, so another reader of the
/// file sees them at once.
pub struct FileStore {
    file: Mutex<std::fs::File>,
    blocks: u64,
}

impl FileStore {
    pub fn open(path: &std::path::Path, read_only: bool) -> std::io::Result<Self> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(!read_only)
            .open(path)?;
        let blocks = file.metadata()?.len() / BLOCK_SIZE as u64;
        Ok(FileStore {
            file: Mutex::new(file),
            blocks,
        })
    }
}

impl BlockStore for FileStore {
    fn block_count(&self) -> u64 {
        self.blocks
    }

    fn read(&self, lba: u64, buf: &mut [u8]) -> std::io::Result<()> {
        let mut f = self.file.lock().unwrap_or_else(|e| e.into_inner());
        f.seek(SeekFrom::Start(lba * BLOCK_SIZE as u64))?;
        f.read_exact(buf)
    }

    fn write(&self, lba: u64, data: &[u8]) -> std::io::Result<()> {
        let mut f = self.file.lock().unwrap_or_else(|e| e.into_inner());
        f.seek(SeekFrom::Start(lba * BLOCK_SIZE as u64))?;
        f.write_all(data)
    }
}

/// Blocks in memory.
pub struct MemStore(Mutex<Vec<u8>>);

impl MemStore {
    pub fn new(blocks: usize) -> Self {
        MemStore(Mutex::new(vec![0; blocks * BLOCK_SIZE]))
    }
}

impl BlockStore for MemStore {
    fn block_count(&self) -> u64 {
        (self.0.lock().unwrap_or_else(|e| e.into_inner()).len() / BLOCK_SIZE) as u64
    }

    fn read(&self, lba: u64, buf: &mut [u8]) -> std::io::Result<()> {
        let m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let at = lba as usize * BLOCK_SIZE;
        buf.copy_from_slice(
            m.get(at..at + buf.len())
                .ok_or(std::io::ErrorKind::UnexpectedEof)?,
        );
        Ok(())
    }

    fn write(&self, lba: u64, data: &[u8]) -> std::io::Result<()> {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let at = lba as usize * BLOCK_SIZE;
        m.get_mut(at..at + data.len())
            .ok_or(std::io::ErrorKind::UnexpectedEof)?
            .copy_from_slice(data);
        Ok(())
    }
}

/// The device and configuration descriptors: one interface, class 0x08 (mass storage),
/// subclass 0x06 (SCSI transparent command set), protocol 0x50 (Bulk-Only), two bulk
/// endpoints (BOT §4.3).
pub fn descriptors(identity: &Identity) -> (Vec<u8>, Vec<u8>) {
    let device = descriptors::device(identity, 64, 0, 0, 0);
    let mut body = Vec::new();
    body.extend_from_slice(&[9, descriptors::DT_INTERFACE, 0, 0, 2, 0x08, 0x06, 0x50, 0]);
    for address in [0x80 | IN_EP, OUT_EP] {
        body.extend_from_slice(&[7, descriptors::DT_ENDPOINT, address, 0x02]);
        body.extend_from_slice(&MAX_PACKET.to_le_bytes());
        body.push(0);
    }
    let total = (9 + body.len()) as u16;
    let mut configuration = vec![9, descriptors::DT_CONFIGURATION];
    configuration.extend_from_slice(&total.to_le_bytes());
    configuration.extend_from_slice(&[1, 1, 0, 0x80, 50]);
    configuration.extend_from_slice(&body);
    (device, configuration)
}

/// SCSI sense data: key, additional sense code and qualifier (SPC-2 §4.5, annex D).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sense(u8, u8, u8);

impl Sense {
    const NONE: Sense = Sense(0x00, 0x00, 0x00);
    const MEDIUM_NOT_PRESENT: Sense = Sense(0x02, 0x3A, 0x00);
    const READ_ERROR: Sense = Sense(0x03, 0x11, 0x00);
    const WRITE_ERROR: Sense = Sense(0x03, 0x0C, 0x00);
    const INVALID_OPCODE: Sense = Sense(0x05, 0x20, 0x00);
    const LBA_OUT_OF_RANGE: Sense = Sense(0x05, 0x21, 0x00);
    const INVALID_FIELD: Sense = Sense(0x05, 0x24, 0x00);
    const LUN_NOT_SUPPORTED: Sense = Sense(0x05, 0x25, 0x00);
    const WRITE_PROTECTED: Sense = Sense(0x07, 0x27, 0x00);
}

#[derive(Debug, Clone, Copy)]
struct Cbw {
    tag: u32,
    length: u32,
    dir_in: bool,
    lun: u8,
    cdb: [u8; 16],
}

impl Cbw {
    /// BOT §5.1: a CBW is valid if it is 31 bytes and starts with the signature.
    fn parse(b: &[u8]) -> Option<Cbw> {
        if b.len() != CBW_LEN || u32::from_le_bytes([b[0], b[1], b[2], b[3]]) != CBW_SIGNATURE {
            return None;
        }
        let mut cdb = [0u8; 16];
        let n = (b[14] & 0x1F).min(16) as usize;
        cdb[..n].copy_from_slice(&b[15..15 + n]);
        Some(Cbw {
            tag: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            length: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
            dir_in: b[12] & 0x80 != 0,
            lun: b[13] & 0x0F,
            cdb,
        })
    }

    /// The Command Status Wrapper (BOT §5.2): status 0 passed, 1 failed.
    fn csw(&self, transferred: usize, passed: bool) -> Vec<u8> {
        let mut c = Vec::with_capacity(13);
        c.extend_from_slice(&CSW_SIGNATURE.to_le_bytes());
        c.extend_from_slice(&self.tag.to_le_bytes());
        c.extend_from_slice(&(self.length.saturating_sub(transferred as u32)).to_le_bytes());
        c.push(!passed as u8);
        c
    }
}

enum Phase {
    /// Waiting for a CBW.
    Idle,
    /// Sending `data` to the host, then `csw`. `started` once the first piece (maybe empty)
    /// went out.
    DataIn {
        data: Vec<u8>,
        sent: usize,
        started: bool,
        csw: Vec<u8>,
    },
    /// Taking `expected` bytes from the host. A write lands at `lba`; `None` discards the data
    /// of a command that already failed (BOT §6.7.3: the host sends it anyway).
    DataOut {
        cbw: Cbw,
        expected: usize,
        buf: Vec<u8>,
        lba: Option<u64>,
    },
    /// The CSW, for the next IN transfer.
    Status(Vec<u8>),
}

struct Inner {
    configured: bool,
    phase: Phase,
    sense: Sense,
    /// The host ejected the medium (START STOP UNIT, LoEj).
    ejected: bool,
    /// The host forbade removal (PREVENT ALLOW MEDIUM REMOVAL): it has the volume mounted.
    locked: bool,
    bytes_read: u64,
    bytes_written: u64,
}

/// What the host has done with the device, for `get`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MscView {
    pub configured: bool,
    pub read_only: bool,
    pub ejected: bool,
    pub locked: bool,
    pub bytes_read: u64,
    pub bytes_written: u64,
    pub capacity: u64,
}

pub struct MscDevice {
    identity: Identity,
    device_descriptor: Vec<u8>,
    configuration: Vec<u8>,
    store: Box<dyn BlockStore>,
    read_only: bool,
    inner: Mutex<Inner>,
    ready: Notify,
}

/// `text` as a space-padded ASCII field of `len` bytes (SPC-2 §7.3.2, INQUIRY strings).
fn ascii_field(text: &str, len: usize) -> Vec<u8> {
    let mut f: Vec<u8> = text
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .map(|c| c as u8)
        .take(len)
        .collect();
    f.resize(len, b' ');
    f
}

fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn be64(b: &[u8]) -> u64 {
    u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

impl MscDevice {
    pub fn new(identity: Identity, store: Box<dyn BlockStore>, read_only: bool) -> Arc<Self> {
        let (device_descriptor, configuration) = descriptors(&identity);
        Arc::new(MscDevice {
            identity,
            device_descriptor,
            configuration,
            store,
            read_only,
            inner: Mutex::new(Inner {
                configured: false,
                phase: Phase::Idle,
                sense: Sense::NONE,
                ejected: false,
                locked: false,
                bytes_read: 0,
                bytes_written: 0,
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

    pub fn view(&self) -> MscView {
        let s = self.lock();
        MscView {
            configured: s.configured,
            read_only: self.read_only,
            ejected: s.ejected,
            locked: s.locked,
            bytes_read: s.bytes_read,
            bytes_written: s.bytes_written,
            capacity: self.store.block_count() * BLOCK_SIZE as u64,
        }
    }

    /// The blocks a READ/WRITE addresses, checked against the medium.
    fn range(&self, s: &Inner, lba: u64, count: u64) -> Result<(u64, u64), Sense> {
        if s.ejected {
            return Err(Sense::MEDIUM_NOT_PRESENT);
        }
        match lba.checked_add(count) {
            Some(end) if end <= self.store.block_count() => Ok((lba, count)),
            _ => Err(Sense::LBA_OUT_OF_RANGE),
        }
    }

    /// Run a command with no data from the host; its data for the host, or the sense of its
    /// failure.
    fn execute(&self, s: &mut Inner, cdb: &[u8; 16]) -> Result<Vec<u8>, Sense> {
        const TEST_UNIT_READY: u8 = 0x00;
        const REQUEST_SENSE: u8 = 0x03;
        const INQUIRY: u8 = 0x12;
        const MODE_SENSE_6: u8 = 0x1A;
        const START_STOP_UNIT: u8 = 0x1B;
        const PREVENT_ALLOW_REMOVAL: u8 = 0x1E;
        const READ_FORMAT_CAPACITIES: u8 = 0x23;
        const READ_CAPACITY_10: u8 = 0x25;
        const READ_10: u8 = 0x28;
        const VERIFY_10: u8 = 0x2F;
        const SYNCHRONIZE_CACHE_10: u8 = 0x35;
        const MODE_SENSE_10: u8 = 0x5A;
        const READ_16: u8 = 0x88;
        const SERVICE_ACTION_IN_16: u8 = 0x9E;
        const READ_CAPACITY_16: u8 = 0x10;
        let blocks = self.store.block_count();
        match cdb[0] {
            TEST_UNIT_READY => {
                if s.ejected {
                    Err(Sense::MEDIUM_NOT_PRESENT)
                } else {
                    Ok(Vec::new())
                }
            }
            REQUEST_SENSE => {
                // Fixed-format sense data (SPC-2 §7.20.2), current error; reading it clears it.
                let Sense(key, asc, ascq) = std::mem::replace(&mut s.sense, Sense::NONE);
                let mut d = vec![
                    0x70, 0, key, 0, 0, 0, 0, 10, 0, 0, 0, 0, asc, ascq, 0, 0, 0, 0,
                ];
                d.truncate(cdb[4] as usize);
                Ok(d)
            }
            INQUIRY => {
                let alloc = be16(&cdb[3..5]) as usize;
                let mut d = match (cdb[1] & 1, cdb[2]) {
                    // Standard data (SPC-2 §7.3.2): direct access, removable, SPC-2, format 2.
                    (0, 0) => {
                        let mut d = vec![0x00, 0x80, 0x04, 0x02, 31, 0, 0, 0];
                        d.extend(ascii_field("agent-hw", 8));
                        d.extend(ascii_field(&self.identity.product, 16));
                        d.extend(ascii_field("1.00", 4));
                        d
                    }
                    // VPD pages (SPC-2 §8.4): the supported list, and the unit serial number.
                    (1, 0x00) => vec![0x00, 0x00, 0x00, 2, 0x00, 0x80],
                    (1, 0x80) => {
                        let serial =
                            ascii_field(&self.identity.serial, self.identity.serial.len().min(250));
                        let mut d = vec![0x00, 0x80, 0x00, serial.len() as u8];
                        d.extend(serial);
                        d
                    }
                    _ => return Err(Sense::INVALID_FIELD),
                };
                d.truncate(alloc);
                Ok(d)
            }
            MODE_SENSE_6 | MODE_SENSE_10 => {
                // One page, caching (SBC-2 §6.3.3), with the write cache off: every write is
                // in the store when it completes.
                let page = match cdb[2] & 0x3F {
                    0x08 | 0x3F => [
                        0x08, 0x12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                    ],
                    _ => return Err(Sense::INVALID_FIELD),
                };
                let protect = if self.read_only { 0x80 } else { 0 };
                let mut d = if cdb[0] == MODE_SENSE_6 {
                    vec![(3 + page.len()) as u8, 0, protect, 0]
                } else {
                    let len = ((6 + page.len()) as u16).to_be_bytes();
                    vec![len[0], len[1], 0, protect, 0, 0, 0, 0]
                };
                d.extend_from_slice(&page);
                let alloc = if cdb[0] == MODE_SENSE_6 {
                    cdb[4] as usize
                } else {
                    be16(&cdb[7..9]) as usize
                };
                d.truncate(alloc);
                Ok(d)
            }
            START_STOP_UNIT => {
                // LoEj with Start clear ejects; with Start set, loads (SBC-2 §5.17).
                if cdb[4] & 0x02 != 0 {
                    s.ejected = cdb[4] & 0x01 == 0;
                }
                Ok(Vec::new())
            }
            PREVENT_ALLOW_REMOVAL => {
                s.locked = cdb[4] & 0x01 != 0;
                Ok(Vec::new())
            }
            READ_FORMAT_CAPACITIES => {
                // UFI §4.10, which Windows asks even of SCSI devices: one descriptor, formatted
                // media (2) or none (3).
                let mut d = vec![0, 0, 0, 8];
                d.extend_from_slice(&(blocks.min(u32::MAX as u64) as u32).to_be_bytes());
                d.push(if s.ejected { 0x03 } else { 0x02 });
                d.extend_from_slice(&(BLOCK_SIZE as u32).to_be_bytes()[1..]);
                d.truncate(be16(&cdb[7..9]) as usize);
                Ok(d)
            }
            READ_CAPACITY_10 => {
                if s.ejected {
                    return Err(Sense::MEDIUM_NOT_PRESENT);
                }
                // The last block's address; 0xFFFFFFFF sends the host to READ CAPACITY(16).
                let mut d = (blocks.saturating_sub(1).min(u32::MAX as u64) as u32)
                    .to_be_bytes()
                    .to_vec();
                d.extend_from_slice(&(BLOCK_SIZE as u32).to_be_bytes());
                Ok(d)
            }
            SERVICE_ACTION_IN_16 if cdb[1] & 0x1F == READ_CAPACITY_16 => {
                if s.ejected {
                    return Err(Sense::MEDIUM_NOT_PRESENT);
                }
                let mut d = blocks.saturating_sub(1).to_be_bytes().to_vec();
                d.extend_from_slice(&(BLOCK_SIZE as u32).to_be_bytes());
                d.resize(32, 0);
                d.truncate(be32(&cdb[10..14]) as usize);
                Ok(d)
            }
            READ_10 | READ_16 => {
                let (lba, count) = if cdb[0] == READ_10 {
                    (be32(&cdb[2..6]) as u64, be16(&cdb[7..9]) as u64)
                } else {
                    (be64(&cdb[2..10]), be32(&cdb[10..14]) as u64)
                };
                let (lba, count) = self.range(s, lba, count)?;
                let len = count as usize * BLOCK_SIZE;
                if len > MAX_DATA {
                    return Err(Sense::INVALID_FIELD);
                }
                let mut d = vec![0u8; len];
                self.store
                    .read(lba, &mut d)
                    .map_err(|_| Sense::READ_ERROR)?;
                s.bytes_read += len as u64;
                Ok(d)
            }
            SYNCHRONIZE_CACHE_10 | VERIFY_10 => {
                if s.ejected {
                    Err(Sense::MEDIUM_NOT_PRESENT)
                } else {
                    Ok(Vec::new())
                }
            }
            _ => Err(Sense::INVALID_OPCODE),
        }
    }

    /// Start the command in `cbw`: decide its data phase.
    fn command(&self, s: &mut Inner, cbw: Cbw) -> Phase {
        const WRITE_10: u8 = 0x2A;
        const WRITE_16: u8 = 0x8A;
        let expected = cbw.length as usize;
        let cdb = &cbw.cdb;
        let result: Result<Vec<u8>, Sense> = if cbw.lun != 0 {
            Err(Sense::LUN_NOT_SUPPORTED)
        } else if matches!(cdb[0], WRITE_10 | WRITE_16) {
            let (lba, count) = if cdb[0] == WRITE_10 {
                (be32(&cdb[2..6]) as u64, be16(&cdb[7..9]) as u64)
            } else {
                (be64(&cdb[2..10]), be32(&cdb[10..14]) as u64)
            };
            let checked = if self.read_only {
                Err(Sense::WRITE_PROTECTED)
            } else {
                self.range(s, lba, count)
            };
            match checked {
                Ok((lba, count)) if !cbw.dir_in && expected > 0 && expected <= MAX_DATA => {
                    let take = expected.min(count as usize * BLOCK_SIZE);
                    return Phase::DataOut {
                        cbw,
                        expected: take,
                        buf: Vec::with_capacity(take),
                        lba: Some(lba),
                    };
                }
                Ok(_) if expected == 0 => Ok(Vec::new()),
                Ok(_) => Err(Sense::INVALID_FIELD),
                Err(sense) => Err(sense),
            }
        } else {
            self.execute(s, cdb)
        };
        let passed = result.is_ok();
        let data = result.unwrap_or_else(|sense| {
            s.sense = sense;
            Vec::new()
        });
        if passed && cdb[0] != 0x03 {
            s.sense = Sense::NONE;
        }
        match (expected, cbw.dir_in) {
            (0, _) => Phase::Status(cbw.csw(0, passed)),
            (_, true) => {
                let data = data[..data.len().min(expected)].to_vec();
                let csw = cbw.csw(data.len(), passed);
                Phase::DataIn {
                    data,
                    sent: 0,
                    started: false,
                    csw,
                }
            }
            // Data the command did not want: take it and drop it, then report.
            (_, false) => {
                if passed {
                    s.sense = Sense::INVALID_FIELD;
                }
                Phase::DataOut {
                    cbw,
                    expected: expected.min(MAX_DATA),
                    buf: Vec::new(),
                    lba: None,
                }
            }
        }
    }
}

impl Function for MscDevice {
    fn control(&self, setup: Setup, _data: &[u8]) -> ControlReply {
        const SET_CONFIGURATION: u8 = 0x09;
        const BULK_ONLY_RESET: u8 = 0xFF;
        const GET_MAX_LUN: u8 = 0xFE;
        match (setup.kind(), setup.recipient(), setup.request) {
            (0, 0, SET_CONFIGURATION) => {
                let mut s = self.lock();
                s.configured = setup.value == 1;
                s.phase = Phase::Idle;
                ControlReply::Ack
            }
            // BOT §3.1: ready for the next CBW.
            (1, 1, BULK_ONLY_RESET) => {
                self.lock().phase = Phase::Idle;
                ControlReply::Ack
            }
            // BOT §3.2: one logical unit, number 0.
            (1, 1, GET_MAX_LUN) => ControlReply::Data(vec![0]),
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
        if ep != IN_EP as u32 {
            return None;
        }
        let mut s = self.lock();
        match std::mem::replace(&mut s.phase, Phase::Idle) {
            Phase::DataIn {
                data,
                sent,
                started,
                csw,
            } if !started || sent < data.len() => {
                let end = data.len().min(sent + max_len);
                // An empty first piece is a zero-length packet: no data, as BOT §6.7.2 allows.
                let piece = data[sent..end].to_vec();
                s.phase = Phase::DataIn {
                    data,
                    sent: end,
                    started: true,
                    csw,
                };
                Some(piece)
            }
            Phase::DataIn { csw, .. } | Phase::Status(csw) => Some(csw),
            other => {
                s.phase = other;
                None
            }
        }
    }

    // A piece of the data goes back by rewinding what was sent; the CSW, by making it the
    // status to send again. The host takes nothing else from this endpoint in between.
    fn unpoll_in(&self, ep: u32, data: Vec<u8>) {
        if ep != IN_EP as u32 {
            return;
        }
        let mut s = self.lock();
        let is_csw = data.len() == 13 && data[..4] == CSW_SIGNATURE.to_le_bytes();
        match &mut s.phase {
            Phase::DataIn { sent, started, .. } if *sent >= data.len() => {
                *sent -= data.len();
                if *sent == 0 {
                    *started = false;
                }
            }
            Phase::Idle if is_csw => s.phase = Phase::Status(data),
            _ => {}
        }
    }

    fn has_in(&self, ep: u32) -> bool {
        ep == IN_EP as u32
    }

    fn ready(&self) -> &Notify {
        &self.ready
    }

    fn has_out(&self, ep: u32) -> bool {
        ep == OUT_EP as u32
    }

    fn bulk_out(&self, _ep: u32, data: &[u8]) -> bool {
        let mut s = self.lock();
        let next = match std::mem::replace(&mut s.phase, Phase::Idle) {
            Phase::Idle => match Cbw::parse(data) {
                Some(cbw) => self.command(&mut s, cbw),
                // An invalid CBW: stall, and the host resets (BOT §6.6.1).
                None => return false,
            },
            Phase::DataOut {
                cbw,
                expected,
                mut buf,
                lba,
            } => {
                let take = data.len().min(expected - buf.len());
                buf.extend_from_slice(&data[..take]);
                if buf.len() < expected {
                    Phase::DataOut {
                        cbw,
                        expected,
                        buf,
                        lba,
                    }
                } else {
                    let passed = match lba {
                        Some(lba) => match self
                            .store
                            .write(lba, &buf[..buf.len() / BLOCK_SIZE * BLOCK_SIZE])
                        {
                            Ok(()) => {
                                s.bytes_written += buf.len() as u64;
                                s.sense = Sense::NONE;
                                true
                            }
                            Err(_) => {
                                s.sense = Sense::WRITE_ERROR;
                                false
                            }
                        },
                        None => false,
                    };
                    Phase::Status(cbw.csw(buf.len(), passed))
                }
            }
            // Data out while the device has data or status to send: a phase error.
            other => {
                s.phase = other;
                return false;
            }
        };
        s.phase = next;
        drop(s);
        self.ready.notify_one();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Data and the CSW the host discarded are sent again: the data from where it was, the
    // CSW as the status still to send.
    #[test]
    fn discarded_data_and_status_are_sent_again() {
        let dev = MscDevice::new(identity(), Box::new(MemStore::new(2048)), false);
        let mut cbw = Vec::with_capacity(CBW_LEN);
        cbw.extend_from_slice(&CBW_SIGNATURE.to_le_bytes());
        cbw.extend_from_slice(&1u32.to_le_bytes());
        cbw.extend_from_slice(&36u32.to_le_bytes());
        cbw.extend_from_slice(&[0x80, 0, 6, 0x12, 0, 0, 0, 36, 0]);
        cbw.resize(CBW_LEN, 0);
        assert!(dev.bulk_out(OUT_EP as u32, &cbw));
        let inquiry = dev.poll_in(IN_EP as u32, 512).unwrap();
        assert_eq!(inquiry.len(), 36);
        dev.unpoll_in(IN_EP as u32, inquiry.clone());
        assert_eq!(dev.poll_in(IN_EP as u32, 512).unwrap(), inquiry);
        let csw = dev.poll_in(IN_EP as u32, 512).unwrap();
        assert_eq!(csw[..4], CSW_SIGNATURE.to_le_bytes());
        dev.unpoll_in(IN_EP as u32, csw.clone());
        assert_eq!(dev.poll_in(IN_EP as u32, 512).unwrap(), csw);
        assert!(dev.poll_in(IN_EP as u32, 512).is_none());
    }
    use crate::server::serve;
    use crate::server::testing::*;
    use crate::usbip::cmd_submit;
    use tokio::io::{AsyncWriteExt, DuplexStream};

    fn identity() -> Identity {
        Identity {
            vendor_id: 0x1209,
            product_id: 0x0007,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "Storage".into(),
            serial: "AH-disk".into(),
        }
    }

    struct Host {
        io: DuplexStream,
        seq: u32,
        tag: u32,
    }

    /// The result of one SCSI command: data in, CSW status and residue.
    struct Done {
        data: Vec<u8>,
        status: u8,
        residue: u32,
    }

    impl Host {
        async fn start(dev: &Arc<MscDevice>) -> Host {
            let (mut io, dev_end) = tokio::io::duplex(1024 * 1024);
            tokio::spawn(serve(dev_end, dev.clone()));
            assert_eq!(
                control_out(&mut io, 1, [0x00, 0x09, 1, 0, 0, 0, 0, 0], &[])
                    .await
                    .status,
                0
            );
            Host {
                io,
                seq: 10,
                tag: 0,
            }
        }

        fn next(&mut self) -> u32 {
            self.seq += 1;
            self.seq
        }

        /// CBW, data stage (`len` bytes, in or out), CSW: what usb-storage does.
        async fn run(&mut self, cdb: &[u8], dir_in: bool, len: u32, out: &[u8]) -> Done {
            self.tag += 1;
            let mut cbw = Vec::with_capacity(CBW_LEN);
            cbw.extend_from_slice(&CBW_SIGNATURE.to_le_bytes());
            cbw.extend_from_slice(&self.tag.to_le_bytes());
            cbw.extend_from_slice(&len.to_le_bytes());
            cbw.extend_from_slice(&[if dir_in { 0x80 } else { 0 }, 0, cdb.len() as u8]);
            let mut block = [0u8; 16];
            block[..cdb.len()].copy_from_slice(cdb);
            cbw.extend_from_slice(&block);
            let seq = self.next();
            self.io
                .write_all(&cmd_submit(
                    seq,
                    false,
                    OUT_EP as u32,
                    CBW_LEN as u32,
                    [0; 8],
                    &cbw,
                ))
                .await
                .unwrap();
            assert_eq!(
                reply_dir(&mut self.io, false).await.status,
                0,
                "CBW accepted"
            );
            let mut data = Vec::new();
            if len > 0 && dir_in {
                let seq = self.next();
                self.io
                    .write_all(&cmd_submit(seq, true, IN_EP as u32, len, [0; 8], &[]))
                    .await
                    .unwrap();
                data = reply_dir(&mut self.io, true).await.data;
            } else if len > 0 {
                let seq = self.next();
                self.io
                    .write_all(&cmd_submit(
                        seq,
                        false,
                        OUT_EP as u32,
                        out.len() as u32,
                        [0; 8],
                        out,
                    ))
                    .await
                    .unwrap();
                assert_eq!(reply_dir(&mut self.io, false).await.status, 0);
            }
            let seq = self.next();
            self.io
                .write_all(&cmd_submit(seq, true, IN_EP as u32, 13, [0; 8], &[]))
                .await
                .unwrap();
            let csw = reply_dir(&mut self.io, true).await.data;
            assert_eq!(csw.len(), 13);
            assert_eq!(
                u32::from_le_bytes([csw[0], csw[1], csw[2], csw[3]]),
                CSW_SIGNATURE
            );
            assert_eq!(
                u32::from_le_bytes([csw[4], csw[5], csw[6], csw[7]]),
                self.tag,
                "CSW tag echoes the CBW"
            );
            Done {
                data,
                status: csw[12],
                residue: u32::from_le_bytes([csw[8], csw[9], csw[10], csw[11]]),
            }
        }

        async fn sense(&mut self) -> (u8, u8) {
            let d = self.run(&[0x03, 0, 0, 0, 18, 0], true, 18, &[]).await;
            (d.data[2], d.data[12])
        }
    }

    fn rw10(op: u8, lba: u32, count: u16) -> [u8; 10] {
        let (l, c) = (lba.to_be_bytes(), count.to_be_bytes());
        [op, 0, l[0], l[1], l[2], l[3], 0, c[0], c[1], 0]
    }

    #[test]
    fn descriptor_layout() {
        let (_, config) = descriptors(&identity());
        assert_eq!(config.len(), 9 + 9 + 7 + 7);
        assert_eq!(
            u16::from_le_bytes([config[2], config[3]]) as usize,
            config.len()
        );
        assert_eq!(
            &config[9 + 5..9 + 8],
            &[0x08, 0x06, 0x50],
            "mass storage, SCSI, bulk-only"
        );
        assert_eq!(&config[18 + 2..18 + 6], &[0x81, 0x02, 0x00, 0x02]);
        assert_eq!(&config[25 + 2..25 + 6], &[0x02, 0x02, 0x00, 0x02]);
    }

    #[tokio::test]
    async fn identifies_itself() {
        let dev = MscDevice::new(identity(), Box::new(MemStore::new(2048)), false);
        let mut host = Host::start(&dev).await;
        assert_eq!(
            control_in(&mut host.io, 2, [0xA1, 0xFE, 0, 0, 0, 0, 1, 0])
                .await
                .data,
            vec![0],
            "max LUN"
        );

        let inq = host.run(&[0x12, 0, 0, 0, 36, 0], true, 36, &[]).await;
        assert_eq!((inq.status, inq.data.len()), (0, 36));
        assert_eq!((inq.data[0], inq.data[1]), (0x00, 0x80), "disk, removable");
        assert_eq!(&inq.data[8..32], b"agent-hwStorage         ");

        assert_eq!(host.run(&[0x00; 6], false, 0, &[]).await.status, 0, "ready");
        let cap = host
            .run(&[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], true, 8, &[])
            .await;
        assert_eq!((be32(&cap.data[0..4]), be32(&cap.data[4..8])), (2047, 512));

        let mode = host.run(&[0x1A, 0, 0x3F, 0, 192, 0], true, 192, &[]).await;
        assert_eq!(
            (mode.status, mode.data[2] & 0x80, mode.residue),
            (0, 0, 192 - 24),
            "writable, short data"
        );

        // An unknown command fails, and REQUEST SENSE says why.
        assert_eq!(
            host.run(&[0xC7, 0, 0, 0, 0, 0], false, 0, &[]).await.status,
            1
        );
        assert_eq!(host.sense().await, (0x05, 0x20));
        assert_eq!(host.sense().await, (0x00, 0x00), "reading sense clears it");
    }

    #[tokio::test]
    async fn writes_then_reads_back() {
        let dev = MscDevice::new(identity(), Box::new(MemStore::new(2048)), false);
        let mut host = Host::start(&dev).await;
        let data: Vec<u8> = (0..8 * BLOCK_SIZE).map(|i| (i % 251) as u8).collect();
        let w = host
            .run(&rw10(0x2A, 100, 8), false, data.len() as u32, &data)
            .await;
        assert_eq!((w.status, w.residue), (0, 0));
        let r = host
            .run(&rw10(0x28, 100, 8), true, data.len() as u32, &[])
            .await;
        assert_eq!(r.status, 0);
        assert!(r.data == data, "read back what was written");
        assert_eq!(
            (dev.view().bytes_written, dev.view().bytes_read),
            (4096, 4096)
        );

        // Past the end: nothing moves, and the sense says the address is out of range.
        let r = host.run(&rw10(0x28, 2047, 2), true, 1024, &[]).await;
        assert_eq!((r.status, r.data.len(), r.residue), (1, 0, 1024));
        assert_eq!(host.sense().await, (0x05, 0x21));
    }

    #[tokio::test]
    async fn read_only_refuses_writes() {
        let dev = MscDevice::new(identity(), Box::new(MemStore::new(64)), true);
        let mut host = Host::start(&dev).await;
        let mode = host.run(&[0x1A, 0, 0x3F, 0, 192, 0], true, 192, &[]).await;
        assert_eq!(mode.data[2] & 0x80, 0x80, "write protected");
        // The host sends the data anyway; the device takes it and fails the command.
        let w = host.run(&rw10(0x2A, 0, 1), false, 512, &[0xAA; 512]).await;
        assert_eq!(w.status, 1);
        assert_eq!(host.sense().await, (0x07, 0x27));
        let r = host.run(&rw10(0x28, 0, 1), true, 512, &[]).await;
        assert!(r.data.iter().all(|&b| b == 0));
    }

    #[tokio::test]
    async fn host_eject_removes_the_medium() {
        let dev = MscDevice::new(identity(), Box::new(MemStore::new(64)), false);
        let mut host = Host::start(&dev).await;
        assert_eq!(
            host.run(&[0x1E, 0, 0, 0, 1, 0], false, 0, &[]).await.status,
            0
        );
        assert!(dev.view().locked);
        assert_eq!(
            host.run(&[0x1E, 0, 0, 0, 0, 0], false, 0, &[]).await.status,
            0
        );
        // START STOP UNIT: LoEj, not Start.
        assert_eq!(
            host.run(&[0x1B, 0, 0, 0, 0x02, 0], false, 0, &[])
                .await
                .status,
            0
        );
        let v = dev.view();
        assert!(v.ejected && !v.locked);
        assert_eq!(host.run(&[0x00; 6], false, 0, &[]).await.status, 1);
        assert_eq!(host.sense().await, (0x02, 0x3A), "medium not present");
    }
}
