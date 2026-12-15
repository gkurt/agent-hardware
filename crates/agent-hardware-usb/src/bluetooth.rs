//! A USB Bluetooth adapter: the controller of [`agent_hardware_core::HciController`] on the USB
//! transport layer for HCI (Bluetooth Core 5.4, Vol 4 Part B). Every OS binds its in-box driver
//! to the class code alone: Linux's btusb, Windows' BthUSB.
//!
//! Interface 0 carries HCI (§2.1.1): commands come as class requests on the control endpoint,
//! events go to the host on an interrupt IN endpoint, and ACL data both ways on bulk endpoints.
//! Interface 1 carries voice (SCO) on isochronous endpoints. It has only alternate setting 0,
//! where both endpoints have no bandwidth (§2.1.1, table 2.1), as the adapter carries no voice.
//! btusb and BthUSB both claim it, as on every real adapter.

use crate::descriptors::{self, Identity};
use crate::server::{standard, ControlReply, Function, Setup};
use agent_hardware_core::{address_text, HciController, Peripheral, Radio, Result};
use serde_json::{json, Value};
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
/// Isochronous IN and OUT: SCO data, unused.
const SCO_EP: u8 = 3;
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
    let mut body = vec![9, descriptors::DT_INTERFACE, 0, 0, 3, class, subclass, protocol, 0];
    body.extend(endpoint(0x80 | EVENT_EP, 0x03, EVENT_PACKET, 1));
    body.extend(endpoint(0x80 | ACL_EP, 0x02, ACL_PACKET, 0));
    body.extend(endpoint(ACL_EP, 0x02, ACL_PACKET, 0));
    body.extend_from_slice(&[9, descriptors::DT_INTERFACE, 1, 0, 2, class, subclass, protocol, 0]);
    body.extend(endpoint(0x80 | SCO_EP, 0x01, 0, 1));
    body.extend(endpoint(SCO_EP, 0x01, 0, 1));
    let total = (9 + body.len()) as u16;
    let mut configuration = vec![9, descriptors::DT_CONFIGURATION];
    configuration.extend_from_slice(&total.to_le_bytes());
    // Two interfaces, configuration 1, no string, bus powered, 100 mA.
    configuration.extend_from_slice(&[2, 1, 0, 0x80, 50]);
    configuration.extend(body);
    (device, configuration)
}

struct Link {
    configured: bool,
    controller: HciController,
    /// The event being sent, and how much of it the host has: an interrupt transfer carries
    /// one event's bytes at most, and the host joins the packets by the event's length
    /// (§2.1.1).
    sending: Vec<u8>,
    sent: usize,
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
            link: Mutex::new(Link { configured: false, controller, sending: Vec::new(), sent: 0 }),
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
}

impl Function for UsbBluetooth {
    fn control(&self, setup: Setup, data: &[u8]) -> ControlReply {
        const SET_CONFIGURATION: u8 = 0x09;
        const SET_INTERFACE: u8 = 0x0B;
        match (setup.kind(), setup.recipient(), setup.request) {
            (0, 0, SET_CONFIGURATION) => {
                self.lock().configured = setup.value == 1;
                ControlReply::Ack
            }
            // Both interfaces have only alternate setting 0.
            (0, 1, SET_INTERFACE) if setup.index <= 1 && setup.value == 0 => ControlReply::Ack,
            // An HCI command: a class request, host to device, bRequest 0 (§2.1.1, table 2.2).
            // The spec addresses it to the device; some hosts address it to interface 0.
            (1, 0 | 1, 0) if setup.request_type & 0x80 == 0 => {
                let now = self.now();
                self.lock().controller.command(data, now);
                self.ready.notify_one();
                ControlReply::Ack
            }
            _ => standard(setup, &self.identity, &self.device_descriptor, &self.configuration).unwrap_or(ControlReply::Stall),
        }
    }

    fn poll_in(&self, ep: u32, max_len: usize) -> Option<Vec<u8>> {
        if ep != EVENT_EP as u32 || max_len == 0 {
            // No connections yet, so no ACL data for the host.
            return None;
        }
        let mut link = self.lock();
        if link.sent == link.sending.len() {
            link.sending = link.controller.take_event()?;
            link.sent = 0;
        }
        let from = link.sent;
        let to = link.sending.len().min(from + max_len);
        link.sent = to;
        Some(link.sending[from..to].to_vec())
    }

    fn unpoll_in(&self, ep: u32, data: Vec<u8>) {
        if ep != EVENT_EP as u32 {
            return;
        }
        let mut link = self.lock();
        link.sent = link.sent.saturating_sub(data.len());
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

    /// ACL data from the host. There are no connections yet, so a host sends none; any that
    /// comes has no link to go out on and is dropped, as a controller drops data for a handle
    /// it does not have.
    fn bulk_out(&self, _ep: u32, _data: &[u8]) -> bool {
        true
    }

    fn tick_interval(&self) -> Option<std::time::Duration> {
        Some(TICK)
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
        (Setup { request_type: 0x20, request: 0, value: 0, index: 0, length: packet.len() as u16 }, packet)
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
    fn an_unlinked_transfer_is_sent_again() {
        let a = adapter();
        let (setup, packet) = hci_command(0x0C14);
        a.control(setup, &packet);
        let first = a.poll_in(EVENT_EP as u32, 16).unwrap();
        a.unpoll_in(EVENT_EP as u32, first.clone());
        assert_eq!(a.poll_in(EVENT_EP as u32, 16).unwrap(), first);
    }
}
