//! A USB Bluetooth adapter: the controller of [`agent_hardware_core::HciController`] on the USB
//! transport layer for HCI (Bluetooth Core 5.4, Vol 4 Part B). Every OS binds its in-box driver
//! to the class code alone: Linux's btusb, Windows' BthUSB.
//!
//! Interface 0 carries HCI (§2.1.1): commands come as class requests on the control endpoint,
//! events go to the host on an interrupt IN endpoint, and ACL data both ways on bulk endpoints.
//! Interface 1 carries voice (SCO) on isochronous endpoints. Its alternate settings 0 to 5 give
//! them more bandwidth each (§2.1.1, table 2.1), and a host picks one when it opens a voice
//! link: btusb takes 2 for one 16-bit link, 17 bytes a millisecond. SCO packets go as a byte
//! stream across the frames, which each side joins by the packets' headers.
//! btusb and BthUSB both claim it, as on every real adapter.

use crate::descriptors::{self, Identity};
use crate::server::{standard, ControlReply, Function, Setup};
use agent_hardware_core::{
    address_text, BleCommand, ClassicPeripheral, HciController, HeadsetButton, LineEvent,
    ModemLines, Peripheral, PeripheralBattery, Radio, Result, Wear,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;
use web_time::{Duration, Instant};

/// The Wireless Controller class, RF Controller subclass, Bluetooth Programming Interface
/// protocol (§2.1.1).
const CLASS: [u8; 3] = [0xE0, 0x01, 0x01];
/// Interrupt IN: HCI events.
const EVENT_EP: u8 = 1;
/// Bulk IN and OUT: ACL data.
const ACL_EP: u8 = 2;
/// Isochronous IN and OUT: SCO data.
const SCO_EP: u8 = 3;
/// The isochronous endpoints' packet size in each of interface 1's alternate settings
/// (§2.1.1, table 2.1).
const SCO_PACKETS: [u16; 6] = [0, 9, 17, 25, 33, 49];
/// SCO bytes waiting for the host, at most: 64 ms of one link. More means the host stopped
/// reading, and the oldest go.
const SCO_BACKLOG: usize = 1088;
/// 16 bytes an interrupt packet, as §2.1.1 suggests for full speed.
const EVENT_PACKET: u16 = 16;
/// Bulk endpoints at full speed have at most 64-byte packets (USB 2.0 §5.8.3).
const ACL_PACKET: u16 = 64;
/// How often time passes for the controller: an inquiry's end is due within this.
const TICK: Duration = Duration::from_millis(10);

/// The device and configuration descriptors.
pub fn descriptors(identity: &Identity) -> (Vec<u8>, Vec<u8>) {
    let [class, subclass, protocol] = CLASS;
    let device = descriptors::device(identity, 64, class, subclass, protocol);
    let endpoint = |address: u8, attributes: u8, size: u16, interval: u8| {
        let mut d = vec![7, descriptors::DT_ENDPOINT, address, attributes];
        d.extend_from_slice(&size.to_le_bytes());
        d.push(interval);
        d
    };
    let mut body = vec![
        9,
        descriptors::DT_INTERFACE,
        0,
        0,
        3,
        class,
        subclass,
        protocol,
        0,
    ];
    body.extend(endpoint(0x80 | EVENT_EP, 0x03, EVENT_PACKET, 1));
    body.extend(endpoint(0x80 | ACL_EP, 0x02, ACL_PACKET, 0));
    body.extend(endpoint(ACL_EP, 0x02, ACL_PACKET, 0));
    for (alt, size) in SCO_PACKETS.into_iter().enumerate() {
        body.extend_from_slice(&[
            9,
            descriptors::DT_INTERFACE,
            1,
            alt as u8,
            2,
            class,
            subclass,
            protocol,
            0,
        ]);
        body.extend(endpoint(0x80 | SCO_EP, 0x01, size, 1));
        body.extend(endpoint(SCO_EP, 0x01, size, 1));
    }
    let total = (9 + body.len()) as u16;
    let mut configuration = vec![9, descriptors::DT_CONFIGURATION];
    configuration.extend_from_slice(&total.to_le_bytes());
    // Two interfaces, configuration 1, no string, bus powered, 100 mA.
    configuration.extend_from_slice(&[2, 1, 0, 0x80, 50]);
    configuration.extend(body);
    (device, configuration)
}

/// A packet going to the host, and how much of it the host has: a transfer carries one
/// packet's bytes at most, and the host joins the transfers by the packet's length (§2.1.1).
#[derive(Default)]
struct Sending {
    packet: Vec<u8>,
    sent: usize,
    /// The packet ended on a full-size transfer, so a zero-length one ends it (USB 2.0
    /// §5.7.3, §5.8.3). A host whose buffer is larger than the endpoint's packets waits for
    /// a short packet before it completes the transfer: QEMU's usb-redir does, so without
    /// it an event of exactly 16 bytes never reaches the guest.
    end_due: bool,
    /// Transfers given so far, and the last of them, each with its place in the stream.
    count: u64,
    given: VecDeque<((u64, usize), Vec<u8>)>,
    /// Transfers the host discarded, to send again first, in the stream's order.
    again: BTreeMap<(u64, usize), Vec<u8>>,
}

/// How many given transfers are remembered: more than a host keeps queued on an endpoint.
const GIVEN: usize = 64;

impl Sending {
    /// The next part of the packet, taking a new one from `next` once this one is sent.
    fn poll(&mut self, max_len: usize, next: impl FnOnce() -> Option<Vec<u8>>) -> Option<Vec<u8>> {
        let (place, part) = match self.again.pop_first() {
            Some(((n, at), mut part)) => {
                if part.len() > max_len {
                    self.again
                        .insert((n, at + max_len), part.split_off(max_len));
                }
                ((n, at), part)
            }
            None => {
                let part = self.fresh(max_len, next)?;
                self.count += 1;
                ((self.count, 0), part)
            }
        };
        if self.given.len() == GIVEN {
            self.given.pop_front();
        }
        self.given.push_back((place, part.clone()));
        Some(part)
    }

    fn fresh(&mut self, max_len: usize, next: impl FnOnce() -> Option<Vec<u8>>) -> Option<Vec<u8>> {
        if self.sent == self.packet.len() {
            if std::mem::take(&mut self.end_due) {
                return Some(Vec::new());
            }
            self.packet = next()?;
            self.sent = 0;
        }
        let from = self.sent;
        let to = self.packet.len().min(from + max_len);
        self.sent = to;
        self.end_due = to == self.packet.len() && to - from == max_len;
        Some(self.packet[from..to].to_vec())
    }

    /// The host discarded the transfer that carried `part`, which need not be the last one
    /// given: a host with several queued cancels them in any order. One given before the
    /// adapter was configured afresh is not remembered, and is dropped.
    fn unpoll(&mut self, part: Vec<u8>) {
        let Some(i) = self.given.iter().position(|(_, p)| *p == part) else {
            return;
        };
        let (place, part) = self.given.remove(i).expect("index in range");
        self.again.insert(place, part);
    }
}

struct Link {
    configured: bool,
    controller: HciController,
    events: Sending,
    acl: Sending,
    /// ACL data from the host not yet a whole packet: a host may split a packet across
    /// transfers, and joins none (§2.1.1).
    acl_in: Vec<u8>,
    /// SCO data from the host not yet a whole packet, and SCO data for it not yet sent: both
    /// cross frame boundaries.
    sco_in: Vec<u8>,
    sco_out: VecDeque<u8>,
    /// Interface 1's alternate setting.
    voice_alt: u16,
}

pub struct UsbBluetooth {
    identity: Identity,
    device_descriptor: Vec<u8>,
    configuration: Vec<u8>,
    plugged: Instant,
    link: Mutex<Link>,
    ready: Notify,
}

impl UsbBluetooth {
    /// An adapter whose controller is called `name`, its address made from the device's serial.
    pub fn new(identity: Identity, name: &str) -> Arc<Self> {
        let (device_descriptor, configuration) = descriptors(&identity);
        let controller = HciController::new(name, &identity.serial);
        Arc::new(UsbBluetooth {
            identity,
            device_descriptor,
            configuration,
            plugged: Instant::now(),
            link: Mutex::new(Link {
                configured: false,
                controller,
                events: Sending::default(),
                acl: Sending::default(),
                acl_in: Vec::new(),
                sco_in: Vec::new(),
                sco_out: Default::default(),
                voice_alt: 0,
            }),
            ready: Notify::new(),
        })
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    fn lock(&self) -> MutexGuard<'_, Link> {
        self.link.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn now(&self) -> u64 {
        self.plugged.elapsed().as_micros() as u64
    }

    pub fn configured(&self) -> bool {
        self.lock().configured
    }

    /// The controller's public address, as printed.
    pub fn address(&self) -> String {
        address_text(&self.lock().controller.address())
    }

    /// What the host has done with the adapter, for `get`.
    pub fn observed(&self) -> Value {
        let link = self.lock();
        let mut o = json!({ "configured": link.configured });
        if let (Some(o), Value::Object(c)) = (o.as_object_mut(), link.controller.observed()) {
            o.extend(c);
        }
        o
    }
}

/// Peripherals put in range go on the controller's air; the next tick reports them to a scan.
impl Radio for UsbBluetooth {
    fn add(&self, id: &str, peripheral: Peripheral) -> Result<()> {
        let now = self.now();
        self.lock().controller.add_peripheral(id, peripheral, now);
        Ok(())
    }

    fn remove(&self, id: &str) {
        self.lock().controller.remove_peripheral(id);
    }

    fn observed(&self, id: &str) -> Option<Value> {
        self.lock().controller.peripheral_observed(id)
    }

    fn command(&self, id: &str, command: &BleCommand) -> Result<Value> {
        let done = self.lock().controller.peripheral_command(id, command);
        // It may have events or ACL data for the host now.
        self.ready.notify_one();
        done
    }

    fn input_report(&self, id: &str, report: &[u8]) -> Result<Value> {
        let done = self.lock().controller.peripheral_input(id, report);
        self.ready.notify_one();
        done
    }

    fn add_classic(&self, id: &str, peripheral: ClassicPeripheral) -> Result<()> {
        self.lock().controller.add_classic(id, peripheral);
        Ok(())
    }

    fn serial_send(&self, id: &str, data: &[u8]) {
        self.lock().controller.serial_send(id, data);
        self.ready.notify_one();
    }

    fn serial_signal(&self, id: &str, lines: ModemLines, events: &[LineEvent]) {
        self.lock().controller.serial_signal(id, lines, events);
        self.ready.notify_one();
    }

    fn headset_button(&self, id: &str, button: HeadsetButton, down: bool) -> Result<Value> {
        let done = self.lock().controller.headset_button(id, button, down);
        self.ready.notify_one();
        done
    }

    fn headset_battery(&self, id: &str, battery: PeripheralBattery) -> Result<()> {
        let done = self.lock().controller.headset_battery(id, battery);
        self.ready.notify_one();
        done
    }

    fn headset_wear(&self, id: &str, wear: Wear) -> Result<()> {
        let done = self.lock().controller.headset_wear(id, wear);
        self.ready.notify_one();
        done
    }
}

impl Function for UsbBluetooth {
    fn control(&self, setup: Setup, data: &[u8]) -> ControlReply {
        const SET_CONFIGURATION: u8 = 0x09;
        const SET_INTERFACE: u8 = 0x0B;
        match (setup.kind(), setup.recipient(), setup.request) {
            (0, 0, SET_CONFIGURATION) => {
                // Every endpoint starts over (USB 2.0 §9.1.1.5): the rest of a packet sent or
                // received by halves before, as a guest that reboots leaves it, means nothing to
                // the driver that starts now.
                let mut link = self.lock();
                link.configured = setup.value == 1;
                link.events = Sending::default();
                link.acl = Sending::default();
                link.acl_in.clear();
                link.sco_in.clear();
                link.sco_out.clear();
                link.voice_alt = 0;
                ControlReply::Ack
            }
            (0, 1, SET_INTERFACE) if setup.index == 0 && setup.value == 0 => ControlReply::Ack,
            (0, 1, SET_INTERFACE)
                if setup.index == 1 && usize::from(setup.value) < SCO_PACKETS.len() =>
            {
                let mut link = self.lock();
                link.voice_alt = setup.value;
                link.sco_in.clear();
                link.sco_out.clear();
                ControlReply::Ack
            }
            // An HCI command: a class request, host to device, bRequest 0 (§2.1.1, table 2.2).
            // The spec addresses it to the device; some hosts address it to interface 0.
            (1, 0 | 1, 0) if setup.request_type & 0x80 == 0 => {
                let now = self.now();
                self.lock().controller.command(data, now);
                self.ready.notify_one();
                ControlReply::Ack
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
        if max_len == 0 {
            return None;
        }
        let mut link = self.lock();
        let Link {
            controller,
            events,
            acl,
            ..
        } = &mut *link;
        match ep {
            e if e == EVENT_EP as u32 => events.poll(max_len, || controller.take_event()),
            e if e == ACL_EP as u32 => acl.poll(max_len, || controller.take_acl()),
            _ => None,
        }
    }

    fn unpoll_in(&self, ep: u32, data: Vec<u8>) {
        let mut link = self.lock();
        match ep {
            e if e == EVENT_EP as u32 => link.events.unpoll(data),
            e if e == ACL_EP as u32 => link.acl.unpoll(data),
            _ => {}
        }
    }

    fn has_in(&self, ep: u32) -> bool {
        ep == EVENT_EP as u32 || ep == ACL_EP as u32
    }

    fn ready(&self) -> &Notify {
        &self.ready
    }

    fn has_out(&self, ep: u32) -> bool {
        ep == ACL_EP as u32
    }

    /// ACL data from the host: each whole packet (a 4-byte header, then as many bytes as it
    /// says) goes to the controller.
    fn bulk_out(&self, ep: u32, data: &[u8]) -> bool {
        if ep != ACL_EP as u32 {
            return false;
        }
        let mut link = self.lock();
        let Link {
            controller, acl_in, ..
        } = &mut *link;
        acl_in.extend_from_slice(data);
        while let Some(&[_, _, lo, hi]) = acl_in.first_chunk::<4>() {
            let end = 4 + u16::from_le_bytes([lo, hi]) as usize;
            if acl_in.len() < end {
                break;
            }
            let packet: Vec<u8> = acl_in.drain(..end).collect();
            controller.acl(&packet);
        }
        drop(link);
        self.ready.notify_one();
        true
    }

    fn tick_interval(&self) -> Option<std::time::Duration> {
        Some(TICK)
    }

    fn has_iso_in(&self, ep: u32) -> bool {
        ep == SCO_EP as u32
    }

    /// Voice for the host: a millisecond of each link's microphone a frame, as SCO packets
    /// cut to the frames' lengths.
    fn iso_in(&self, _ep: u32, lengths: &[u32]) -> Vec<Vec<u8>> {
        let mut link = self.lock();
        let Link {
            controller,
            sco_out,
            voice_alt,
            ..
        } = &mut *link;
        if *voice_alt == 0 {
            return lengths.iter().map(|_| Vec::new()).collect();
        }
        sco_out.extend(controller.sco_take(lengths.len()).concat());
        let over = sco_out.len().saturating_sub(SCO_BACKLOG);
        sco_out.drain(..over);
        lengths
            .iter()
            .map(|&n| sco_out.drain(..sco_out.len().min(n as usize)).collect())
            .collect()
    }

    fn has_iso_out(&self, ep: u32) -> bool {
        ep == SCO_EP as u32
    }

    /// Voice from the host: each whole SCO packet (a 3-byte header, then as many bytes as it
    /// says, Vol 4 Part E §5.4.3) goes to the controller.
    fn iso_out(&self, _ep: u32, packets: &[&[u8]]) {
        let mut link = self.lock();
        let Link {
            controller, sco_in, ..
        } = &mut *link;
        for p in packets {
            sco_in.extend_from_slice(p);
        }
        while let Some(&[_, _, len]) = sco_in.first_chunk::<3>() {
            let end = 3 + usize::from(len);
            if sco_in.len() < end {
                break;
            }
            let packet: Vec<u8> = sco_in.drain(..end).collect();
            controller.sco(&packet);
        }
    }

    fn tick(&self) {
        let now = self.now();
        let mut link = self.lock();
        link.controller.tick(now);
        drop(link);
        self.ready.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter() -> Arc<UsbBluetooth> {
        let identity = Identity {
            vendor_id: 0x1209,
            product_id: 0x0016,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "Bluetooth".into(),
            serial: "AH0001-bt1".into(),
        };
        UsbBluetooth::new(identity, "agent-hardware Bluetooth")
    }

    fn hci_command(opcode: u16) -> (Setup, Vec<u8>) {
        let mut packet = opcode.to_le_bytes().to_vec();
        packet.push(0);
        (
            Setup {
                request_type: 0x20,
                request: 0,
                value: 0,
                index: 0,
                length: packet.len() as u16,
            },
            packet,
        )
    }

    #[test]
    fn the_class_is_bluetooth_on_device_and_interfaces() {
        let a = adapter();
        assert_eq!(&a.device_descriptor[4..7], &CLASS);
        let c = &a.configuration;
        assert_eq!(u16::from_le_bytes([c[2], c[3]]) as usize, c.len());
        assert_eq!(c[4], 2, "two interfaces");
        // Interface 0 right after the configuration, interface 1 after its three endpoints.
        assert_eq!(&c[9 + 5..9 + 8], &CLASS);
        let second = 9 + 9 + 3 * 7;
        assert_eq!(c[second + 2], 1);
        assert_eq!(&c[second + 5..second + 8], &CLASS);
        // Alternate settings 0 to 5, each an interface descriptor and its two endpoints.
        for (alt, size) in SCO_PACKETS.into_iter().enumerate() {
            let at = second + alt * (9 + 2 * 7);
            assert_eq!((c[at + 2], c[at + 3]), (1, alt as u8));
            assert_eq!(u16::from_le_bytes([c[at + 9 + 4], c[at + 9 + 5]]), size);
        }
        assert_eq!(second + 6 * (9 + 2 * 7), c.len());
    }

    #[test]
    fn the_voice_interface_takes_its_alternate_settings() {
        let a = adapter();
        let set = |alt: u16| {
            a.control(
                Setup {
                    request_type: 0x01,
                    request: 0x0B,
                    value: alt,
                    index: 1,
                    length: 0,
                },
                &[],
            )
        };
        assert_eq!(set(2), ControlReply::Ack);
        assert_eq!(set(6), ControlReply::Stall);
        // No voice link: the frames go empty.
        assert_eq!(
            a.iso_in(SCO_EP as u32, &[17, 17]),
            [Vec::<u8>::new(), Vec::new()]
        );
        // A packet split across frames, for no link, is dropped whole.
        a.iso_out(SCO_EP as u32, &[&[1, 0, 4, 9], &[9, 9, 9]]);
        assert!(a.lock().sco_in.is_empty());
    }

    #[test]
    fn a_command_is_answered_on_the_interrupt_endpoint_in_packets() {
        let a = adapter();
        // Read Local Name: a 252-byte Command Complete, sent 16 bytes at a time.
        let (setup, packet) = hci_command(0x0C14);
        assert_eq!(a.control(setup, &packet), ControlReply::Ack);
        let mut event = Vec::new();
        while let Some(chunk) = a.poll_in(EVENT_EP as u32, 16) {
            assert!(chunk.len() <= 16);
            event.extend(chunk);
        }
        assert_eq!(event.len(), 2 + 4 + 248);
        assert_eq!(&event[..6], &[0x0E, 252, 1, 0x14, 0x0C, 0]);
        assert!(event[6..].starts_with(b"agent-hardware Bluetooth\0"));
    }

    #[test]
    fn a_transfer_carries_one_event_at_most() {
        let a = adapter();
        for opcode in [0x0C03, 0x0C03] {
            let (setup, packet) = hci_command(opcode);
            a.control(setup, &packet);
        }
        // Each Reset's Command Complete is 6 bytes; a 16-byte transfer takes one.
        assert_eq!(a.poll_in(EVENT_EP as u32, 16).unwrap().len(), 6);
        assert_eq!(a.poll_in(EVENT_EP as u32, 16).unwrap().len(), 6);
        assert!(a.poll_in(EVENT_EP as u32, 16).is_none());
    }

    #[test]
    fn an_event_that_fills_its_last_packet_is_ended_by_a_zero_length_one() {
        let a = adapter();
        // Read Local Extended Features: a 16-byte Command Complete, one full packet.
        command(&a, 0x1004, &[0]);
        assert_eq!(a.poll_in(EVENT_EP as u32, 16).unwrap().len(), 16);
        let end = a.poll_in(EVENT_EP as u32, 16).unwrap();
        assert!(end.is_empty());
        a.unpoll_in(EVENT_EP as u32, end);
        assert!(
            a.poll_in(EVENT_EP as u32, 16).unwrap().is_empty(),
            "an unsent end is due again"
        );
        assert!(a.poll_in(EVENT_EP as u32, 16).is_none());
        // A 6-byte event is short already.
        let (setup, packet) = hci_command(0x0C03);
        a.control(setup, &packet);
        assert_eq!(a.poll_in(EVENT_EP as u32, 16).unwrap().len(), 6);
        assert!(a.poll_in(EVENT_EP as u32, 16).is_none());
    }

    fn command(a: &UsbBluetooth, opcode: u16, params: &[u8]) {
        let mut packet = opcode.to_le_bytes().to_vec();
        packet.push(params.len() as u8);
        packet.extend_from_slice(params);
        let setup = Setup {
            request_type: 0x20,
            request: 0,
            value: 0,
            index: 0,
            length: packet.len() as u16,
        };
        assert_eq!(a.control(setup, &packet), ControlReply::Ack);
    }

    #[test]
    fn acl_data_goes_both_ways_on_the_bulk_endpoints() {
        let a = adapter();
        let spec = agent_hardware_core::GattSpec::preset("battery").unwrap();
        let peripheral = Peripheral::new(&spec, "b", "AH0001-ble1", Default::default()).unwrap();
        let mut address = peripheral.address();
        address.reverse();
        Radio::add(a.as_ref(), "ble1", peripheral).unwrap();
        // Set Event Mask with LE Meta, then LE Create Connection to it.
        command(&a, 0x0C01, &(0x1FFF_FFFF_FFFFu64 | 1 << 61).to_le_bytes());
        let mut p = vec![0x60, 0, 0x60, 0, 0, 1];
        p.extend(address);
        p.extend_from_slice(&[0, 0x18, 0, 0x28, 0, 0, 0, 0x90, 0x01, 0, 0, 0, 0]);
        command(&a, 0x200D, &p);
        Function::tick(a.as_ref());
        while a.poll_in(EVENT_EP as u32, 64).is_some() {}
        assert_eq!(
            Radio::observed(a.as_ref(), "ble1").unwrap()["connected"],
            true
        );
        // Read Request for the Device Name (handle 3), split across two transfers.
        let packet = [1, 0, 7, 0, 3, 0, 4, 0, 0x0A, 3, 0];
        assert!(a.bulk_out(ACL_EP as u32, &packet[..5]));
        assert!(a.poll_in(ACL_EP as u32, 64).is_none(), "half a packet");
        assert!(a.bulk_out(ACL_EP as u32, &packet[5..]));
        assert_eq!(
            a.poll_in(ACL_EP as u32, 64).unwrap(),
            [1, 0x20, 6, 0, 2, 0, 4, 0, 0x0B, b'b']
        );
    }

    #[test]
    fn an_unlinked_transfer_is_sent_again() {
        let a = adapter();
        let (setup, packet) = hci_command(0x0C14);
        a.control(setup, &packet);
        let first = a.poll_in(EVENT_EP as u32, 16).unwrap();
        a.unpoll_in(EVENT_EP as u32, first.clone());
        assert_eq!(a.poll_in(EVENT_EP as u32, 16).unwrap(), first);
    }

    #[test]
    fn unlinked_transfers_are_sent_again_in_the_streams_order() {
        let a = adapter();
        let (setup, packet) = hci_command(0x0C14);
        a.control(setup, &packet);
        let parts: Vec<_> = (0..3)
            .map(|_| a.poll_in(EVENT_EP as u32, 16).unwrap())
            .collect();
        // The host has the third, and drops the first two, the older one first.
        a.unpoll_in(EVENT_EP as u32, parts[0].clone());
        a.unpoll_in(EVENT_EP as u32, parts[1].clone());
        assert_eq!(a.poll_in(EVENT_EP as u32, 16).unwrap(), parts[0]);
        assert_eq!(a.poll_in(EVENT_EP as u32, 8).unwrap(), parts[1][..8]);
        assert_eq!(a.poll_in(EVENT_EP as u32, 16).unwrap(), parts[1][8..]);
    }

    #[test]
    fn a_driver_that_starts_anew_gets_whole_packets() {
        let a = adapter();
        let (setup, packet) = hci_command(0x0C14);
        a.control(setup, &packet);
        let half = a.poll_in(EVENT_EP as u32, 16).unwrap();
        a.bulk_out(ACL_EP as u32, &[1, 0, 7, 0, 3]);
        let configure = Setup {
            request_type: 0,
            request: 9,
            value: 1,
            index: 0,
            length: 0,
        };
        assert_eq!(a.control(configure, &[]), ControlReply::Ack);
        a.unpoll_in(EVENT_EP as u32, half);
        let (setup, packet) = hci_command(0x0C03);
        a.control(setup, &packet);
        assert_eq!(
            a.poll_in(EVENT_EP as u32, 16).unwrap(),
            [0x0E, 4, 1, 0x03, 0x0C, 0]
        );
        assert!(a.lock().acl_in.is_empty());
    }
}
