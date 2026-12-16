//! MIDI devices as CoreMIDI virtual endpoints: for each port, a virtual source (what the agent
//! plays, which apps read as an instrument's output) and a virtual destination (what apps
//! play to, which the agent reads). macOS has no USB/IP client, but CoreMIDI lets any process
//! add endpoints that every CoreMIDI app, Web MIDI included, lists beside a USB instrument's
//! ports. No entitlement, no install.
//!
//! It behaves as the USB MIDI device ([`agent_hardware_usb::UsbMidi`]) does where it can:
//! the same messages each way, the same inbox for `read`, `expect` and `timeline`, and the
//! same `observed` fields. Two things differ, both CoreMIDI's:
//!
//! - A source has no transmit buffer. `MIDIReceived` hands the messages to the apps connected
//!   to the source at that moment, and to no one when none is, as a MIDI cable with nothing
//!   plugged into it. So there is nothing `pending`, and CoreMIDI does not say who listens.
//! - The endpoints are the daemon's CoreMIDI client's, and the MIDI server removes a client's
//!   endpoints when its process ends. So a dead daemon's ports go with it (principle 7).
//!
//! Port names follow macOS's own USB MIDI driver: a one-port device's endpoints are named
//! after the device, and a device with more ports names each "<device> Port N", as the
//! driver names the entities of a class-compliant interface without jack names. `get`
//! reports the display names CoreMIDI gives apps, read back from the endpoints.

#![allow(non_upper_case_globals)]

use crate::cf::{CFStringRef, Owned};
use agent_hardware_core::{
    Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, InputEvent, MidiEvent, MidiInbox,
    MidiMessage, MidiParser, MidiPort, PlugSpec, Result, State, Via, MAX_PORTS,
};
use block2::RcBlock;
use serde_json::{json, Value};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

type MIDIObjectRef = u32;
type OSStatus = i32;

/// CoreMIDI's MIDIPacketList, only ever behind a pointer.
#[repr(C)]
struct MIDIPacketList {
    _private: [u8; 0],
}

/// The packet list as `*const c_void`: block arguments need an Objective-C type encoding,
/// which an opaque struct of our own does not have.
type ReadBlock = block2::Block<dyn Fn(*const c_void, *mut c_void)>;

#[link(name = "CoreMIDI", kind = "framework")]
extern "C" {
    static kMIDIPropertyDisplayName: CFStringRef;
    static kMIDIPropertyUniqueID: CFStringRef;
    static kMIDIPropertyManufacturer: CFStringRef;
    static kMIDIPropertyModel: CFStringRef;
    fn MIDIClientCreate(
        name: CFStringRef,
        notify: *const c_void,
        refcon: *mut c_void,
        out: *mut MIDIObjectRef,
    ) -> OSStatus;
    fn MIDISourceCreate(
        client: MIDIObjectRef,
        name: CFStringRef,
        out: *mut MIDIObjectRef,
    ) -> OSStatus;
    // The MIDI 1.0 packet list form, which every macOS since 10.11 has. The newer
    // MIDIDestinationCreateWithProtocol hands over Universal MIDI Packets, which this device
    // does not speak.
    fn MIDIDestinationCreateWithBlock(
        client: MIDIObjectRef,
        name: CFStringRef,
        out: *mut MIDIObjectRef,
        read: &ReadBlock,
    ) -> OSStatus;
    fn MIDIReceived(source: MIDIObjectRef, list: *const MIDIPacketList) -> OSStatus;
    fn MIDIEndpointDispose(endpoint: MIDIObjectRef) -> OSStatus;
    fn MIDIObjectSetIntegerProperty(
        object: MIDIObjectRef,
        property: CFStringRef,
        value: i32,
    ) -> OSStatus;
    fn MIDIObjectSetStringProperty(
        object: MIDIObjectRef,
        property: CFStringRef,
        value: CFStringRef,
    ) -> OSStatus;
    fn MIDIObjectGetStringProperty(
        object: MIDIObjectRef,
        property: CFStringRef,
        out: *mut CFStringRef,
    ) -> OSStatus;
    fn MIDIObjectGetIntegerProperty(
        object: MIDIObjectRef,
        property: CFStringRef,
        out: *mut i32,
    ) -> OSStatus;
    fn MIDIPacketListInit(list: *mut MIDIPacketList) -> *mut c_void;
    fn MIDIPacketListAdd(
        list: *mut MIDIPacketList,
        size: usize,
        current: *mut c_void,
        time: u64,
        len: usize,
        data: *const u8,
    ) -> *mut c_void;
}

/// The most bytes one packet carries. A SysEx goes over several, which CoreMIDI and its apps
/// put back together, as they do a SysEx from a USB instrument.
const PACKET_DATA: usize = 256;

/// The daemon's CoreMIDI client, made once: every device's endpoints belong to it.
fn client() -> std::result::Result<MIDIObjectRef, String> {
    static CLIENT: OnceLock<std::result::Result<MIDIObjectRef, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            // On the main thread where it runs its run loop: CoreMIDI delivers a client's
            // notifications on the run loop it was made on. None are asked for, but a client
            // made on a thread that never runs one has been seen to stall the MIDI server.
            crate::sys::on_main(|| {
                let name = Owned::string("agent-hardware");
                let mut client = 0;
                // SAFETY: a live name, no notification proc, and an out-parameter.
                let status = unsafe { MIDIClientCreate(name.as_ptr(), std::ptr::null(), std::ptr::null_mut(), &mut client) };
                if status != 0 {
                    return Err(format!("MIDIClientCreate failed (OSStatus {status}): the MIDI server (MIDIServer) is not answering"));
                }
                Ok(client)
            })
        })
        .clone()
}

pub struct CoreMidiBackend;

impl Backend for CoreMidiBackend {
    fn via(&self) -> Via {
        Via::CoreMidi
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Midi]
    }

    fn status(&self) -> BackendStatus {
        let client = client();
        BackendStatus {
            via: Via::CoreMidi,
            available: client.is_ok(),
            kinds: self.kinds().to_vec(),
            reason: client.err(),
            fix: None,
        }
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        if spec.kind != DeviceKind::Midi {
            return Err(Error::new(
                ErrorCode::Unsupported,
                format!("CoreMIDI cannot make a {}", spec.kind.name()),
            ));
        }
        if !(1..=MAX_PORTS).contains(&spec.ports) {
            return Err(Error::invalid(format!(
                "a MIDI device has 1 to {MAX_PORTS} ports"
            )));
        }
        let client = client().map_err(|why| Error::new(ErrorCode::BackendUnavailable, why))?;
        let shared = Arc::new(Shared {
            plugged: Instant::now(),
            parsers: Mutex::new(vec![MidiParser::default(); spec.ports as usize]),
            inbox: Mutex::new(MidiInbox::default()),
        });
        let mut device = CoreMidiDevice {
            ports: Vec::new(),
            shared,
            sent: AtomicU64::new(0),
            lost: AtomicU64::new(0),
        };
        for port in 1..=spec.ports {
            // On failure `device` drops, and with it the endpoints made so far.
            let endpoints = Endpoints::create(client, spec, port, &device.shared)?;
            device.ports.push(endpoints);
        }
        Ok(Box::new(device))
    }
}

/// What the read blocks share with the device.
struct Shared {
    plugged: Instant,
    /// One per port, so a message split over packets is put back together per port.
    parsers: Mutex<Vec<MidiParser>>,
    inbox: Mutex<MidiInbox>,
}

impl Shared {
    /// The bytes of a packet list an app sent to port `port`'s destination.
    fn received(&self, port: u8, bytes: &[u8]) {
        let ms = self.plugged.elapsed().as_millis() as u64;
        let messages = {
            let mut parsers = self.parsers.lock().unwrap_or_else(|e| e.into_inner());
            let Some(parser) = parsers.get_mut(port as usize - 1) else {
                return;
            };
            parser.feed(bytes)
        };
        let mut inbox = self.inbox.lock().unwrap_or_else(|e| e.into_inner());
        for message in messages {
            inbox.push(MidiEvent { ms, port, message });
        }
    }
}

/// The data of each packet of a CoreMIDI packet list, concatenated: MIDI is a byte stream,
/// and a SysEx may run over several packets.
///
/// # Safety
/// `list` is a live MIDIPacketList.
unsafe fn packet_bytes(list: *const MIDIPacketList) -> Vec<u8> {
    // MIDIServices.h lays these out under `#pragma pack(4)`: a u32 count, then packets of a
    // u64 timestamp, a u16 length and the data. MIDIPacketNext rounds the next packet up to 4
    // bytes on ARM and not on Intel; this does what it does.
    let base = list.cast::<u8>();
    let count = std::ptr::read_unaligned(base.cast::<u32>());
    let mut packet = base.add(4);
    let mut out = Vec::new();
    for _ in 0..count {
        let len = std::ptr::read_unaligned(packet.add(8).cast::<u16>()) as usize;
        out.extend_from_slice(std::slice::from_raw_parts(packet.add(10), len));
        let next = packet.add(10 + len);
        packet = if cfg!(target_arch = "aarch64") {
            next.add(next.align_offset(4))
        } else {
            next
        };
    }
    out
}

/// A port's source and destination.
struct Endpoints {
    port: u8,
    source: MIDIObjectRef,
    destination: MIDIObjectRef,
}

impl Endpoints {
    fn create(
        client: MIDIObjectRef,
        spec: &PlugSpec,
        port: u8,
        shared: &Arc<Shared>,
    ) -> Result<Endpoints> {
        let name = if spec.ports == 1 {
            spec.name.clone()
        } else {
            format!("{} Port {port}", spec.name)
        };
        let cf_name = Owned::string(&name);
        let failed = |what: &str, status: OSStatus| {
            Error::new(
                ErrorCode::BackendUnavailable,
                format!("{what} failed for {name} (OSStatus {status})"),
            )
        };
        let mut endpoints = Endpoints {
            port,
            source: 0,
            destination: 0,
        };
        // SAFETY: a live client and name, and out-parameters; the block is a heap block, which
        // CoreMIDI copies and keeps until the destination is disposed.
        unsafe {
            let status = MIDISourceCreate(client, cf_name.as_ptr(), &mut endpoints.source);
            if status != 0 {
                return Err(failed("MIDISourceCreate", status));
            }
            let shared = Arc::clone(shared);
            let read = RcBlock::new(move |list: *const c_void, _: *mut c_void| {
                if !list.is_null() {
                    shared.received(port, &packet_bytes(list.cast()));
                }
            });
            let status = MIDIDestinationCreateWithBlock(
                client,
                cf_name.as_ptr(),
                &mut endpoints.destination,
                &read,
            );
            if status != 0 {
                return Err(failed("MIDIDestinationCreateWithBlock", status));
            }
        }
        for (endpoint, direction) in [(endpoints.source, "out"), (endpoints.destination, "in")] {
            let manufacturer = Owned::string("agent-hardware");
            let model = Owned::string(&spec.name);
            // SAFETY: live endpoints and strings. A unique id CoreMIDI already has elsewhere is
            // refused (kMIDIIDNotUnique), and the endpoint keeps the random one it was given.
            unsafe {
                MIDIObjectSetStringProperty(
                    endpoint,
                    kMIDIPropertyManufacturer,
                    manufacturer.as_ptr(),
                );
                MIDIObjectSetStringProperty(endpoint, kMIDIPropertyModel, model.as_ptr());
                MIDIObjectSetIntegerProperty(
                    endpoint,
                    kMIDIPropertyUniqueID,
                    unique_id(&spec.serial, port, direction),
                );
            }
        }
        Ok(endpoints)
    }

    /// What apps list the endpoint as, and the id they remember it by.
    fn seen(endpoint: MIDIObjectRef) -> Value {
        let mut name: CFStringRef = std::ptr::null();
        let mut id = 0;
        // SAFETY: a live endpoint and out-parameters; the string is +1, released by `Owned`.
        let (name, id) = unsafe {
            let name = (MIDIObjectGetStringProperty(endpoint, kMIDIPropertyDisplayName, &mut name)
                == 0)
                .then(|| Owned::from_create(name))
                .flatten()
                .and_then(|n| n.to_string());
            (
                name,
                (MIDIObjectGetIntegerProperty(endpoint, kMIDIPropertyUniqueID, &mut id) == 0)
                    .then_some(id),
            )
        };
        json!({ "name": name, "unique_id": id })
    }

    fn json(&self) -> Value {
        json!({ "port": self.port, "source": Self::seen(self.source), "destination": Self::seen(self.destination) })
    }
}

impl Drop for Endpoints {
    fn drop(&mut self) {
        for endpoint in [self.source, self.destination] {
            if endpoint != 0 {
                // SAFETY: an endpoint this device made and has not disposed of.
                unsafe { MIDIEndpointDispose(endpoint) };
            }
        }
    }
}

/// A unique id for an endpoint that stays the same from plug to plug of a device with the
/// same serial, so a DAW that remembers its ports by id finds them again. CoreMIDI's are
/// non-zero signed 32-bit numbers.
fn unique_id(serial: &str, port: u8, direction: &str) -> i32 {
    let key = format!("agent-hardware {serial} {port} {direction}");
    let hash = key.bytes().fold(0x811c_9dc5u32, |h, b| {
        (h ^ b as u32).wrapping_mul(0x0100_0193)
    });
    (hash | 1) as i32
}

/// `messages` as a packet list: each message in packets of at most [`PACKET_DATA`] bytes,
/// all to be played now (timestamp 0).
fn packet_list(messages: &[MidiMessage]) -> Vec<u32> {
    let chunks: Vec<Vec<u8>> = messages
        .iter()
        .flat_map(|m| {
            m.to_bytes()
                .chunks(PACKET_DATA)
                .map(<[u8]>::to_vec)
                .collect::<Vec<_>>()
        })
        .collect();
    // The count, then per packet its 10-byte header, its data and up to 3 bytes of padding.
    let size = 4 + chunks.iter().map(|c| 13 + c.len()).sum::<usize>();
    let mut buffer = vec![0u32; size.div_ceil(4)];
    let list = buffer.as_mut_ptr().cast::<MIDIPacketList>();
    // SAFETY: a 4-byte aligned buffer of `size` bytes, room for every packet as counted
    // above; MIDIPacketListAdd returns NULL rather than write past it.
    unsafe {
        let mut current = MIDIPacketListInit(list);
        for chunk in &chunks {
            current = MIDIPacketListAdd(list, size, current, 0, chunk.len(), chunk.as_ptr());
            debug_assert!(
                !current.is_null(),
                "the packet list is sized for every chunk"
            );
        }
    }
    buffer
}

pub struct CoreMidiDevice {
    ports: Vec<Endpoints>,
    shared: Arc<Shared>,
    /// Messages handed to CoreMIDI for the apps listening.
    sent: AtomicU64,
    /// Messages CoreMIDI refused.
    lost: AtomicU64,
}

impl MidiPort for CoreMidiDevice {
    fn ports(&self) -> u8 {
        self.ports.len() as u8
    }

    fn send(&self, port: u8, messages: &[MidiMessage]) -> Result<()> {
        agent_hardware_core::parse_port(port, self.ports())?;
        if messages.is_empty() {
            return Ok(());
        }
        let list = packet_list(messages);
        let source = self.ports[port as usize - 1].source;
        // SAFETY: a live source and a packet list built by CoreMIDI's own functions.
        let status = unsafe { MIDIReceived(source, list.as_ptr().cast()) };
        if status != 0 {
            self.lost
                .fetch_add(messages.len() as u64, Ordering::Relaxed);
            return Err(Error::new(
                ErrorCode::Internal,
                format!("MIDIReceived failed (OSStatus {status})"),
            ));
        }
        self.sent
            .fetch_add(messages.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    fn inbox(&self) -> MutexGuard<'_, MidiInbox> {
        self.shared.inbox.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Device for CoreMidiDevice {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::new(
            ErrorCode::WrongKind,
            "a MIDI device plays with midi or play, not input events",
        ))
    }

    fn details(&self) -> Value {
        json!({
            "ports": self.ports.len(),
            "protocol": "MIDI 1.0 (CoreMIDI virtual endpoints)",
            "endpoints": self.ports.iter().map(Endpoints::json).collect::<Vec<_>>(),
        })
    }

    fn observed(&self) -> Value {
        let inbox = self.inbox();
        json!({
            // What the host played last, as `read` would give it: the timeline logs each
            // change of it.
            "last": inbox.recent().last().map(MidiEvent::line),
            "received": inbox.received(),
            "unread": inbox.len(),
            "dropped": inbox.dropped(),
            "sent": self.sent.load(Ordering::Relaxed),
            "lost": self.lost.load(Ordering::Relaxed),
            "recent": inbox.recent().map(MidiEvent::json).collect::<Vec<_>>(),
        })
    }

    fn midi(&self) -> Option<&dyn MidiPort> {
        Some(self)
    }

    fn unplug(&self) -> Result<()> {
        // The endpoints go when the device drops, right after this.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_lists_round_trip() {
        let sysex = MidiMessage::SysEx {
            data: [vec![0xF0], vec![0x11; 600], vec![0xF7]].concat(),
            truncated: false,
        };
        let messages = [
            MidiMessage::NoteOn {
                channel: 0,
                note: 60,
                velocity: 90,
            },
            sysex,
            MidiMessage::Clock,
        ];
        let list = packet_list(&messages);
        // SAFETY: a packet list made above.
        let bytes = unsafe { packet_bytes(list.as_ptr().cast()) };
        let expected: Vec<u8> = messages.iter().flat_map(MidiMessage::to_bytes).collect();
        assert_eq!(bytes, expected);
        assert_eq!(MidiParser::default().feed(&bytes), messages);
    }

    #[test]
    fn unique_ids_differ_and_are_not_zero() {
        let ids = [
            unique_id("AH1", 1, "in"),
            unique_id("AH1", 1, "out"),
            unique_id("AH1", 2, "in"),
            unique_id("AH2", 1, "in"),
        ];
        assert!(ids.iter().all(|&id| id != 0));
        assert_eq!(
            ids.iter().collect::<std::collections::BTreeSet<_>>().len(),
            ids.len()
        );
    }
}
