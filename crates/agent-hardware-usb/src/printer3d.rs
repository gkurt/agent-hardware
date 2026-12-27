//! A 3D printer on its transports: core's simulated Marlin printer ([`Machine`]) behind a
//! serial port. [`UsbPrinter3d`] is the USB one, a CDC-ACM port as printers with a native USB
//! controller have; [`SerialPrinter`] puts the same printer behind any other backend's serial
//! port (a pseudo-terminal, a com0com pair). [`crate::octoprint`] is the one on the network.
//!
//! The printer does not reset when a program opens the port, as boards with a USB-to-serial
//! chip do through DTR: one with native USB, which this is, keeps printing.

use crate::cdc::CdcAcm;
use crate::descriptors::Identity;
use agent_hardware_core::{
    Device, Error, ErrorCode, InputEvent, Laid, Machine, Print3d, PrintAction, Printer3d, Result,
    SerialPort, State,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// The printer, shared by the thread that runs it, the host's side and the agent's.
pub struct SharedMachine {
    machine: Mutex<Machine>,
    stop: AtomicBool,
}

impl SharedMachine {
    pub fn new(name: &str, serial: &str) -> Arc<SharedMachine> {
        Arc::new(SharedMachine {
            machine: Mutex::new(Machine::new(name, serial)),
            stop: AtomicBool::new(false),
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, Machine> {
        self.machine.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn report(&self, state: &State) -> Result<()> {
        let State::Printer3d(next) = state else {
            return Err(Error::new(
                ErrorCode::WrongKind,
                format!("a 3D printer has no {} state", state.kind().name()),
            ));
        };
        self.lock().set(*next)
    }

    /// Let `seconds` pass, moving bytes between the printer and `port` if it has one. Whether
    /// the host sent any.
    pub fn step(&self, port: Option<&dyn SerialPort>, seconds: f64) -> bool {
        let received = port.map_or_else(Vec::new, |p| {
            let mut inbox = p.inbox();
            let data = inbox.unread().to_vec();
            inbox.consume(data.len());
            data
        });
        let said = {
            let mut m = self.lock();
            m.receive(&received);
            m.tick(seconds);
            m.take_output()
        };
        // A native USB port sends to nobody while no program has it open, so the next one
        // does not read what the last was told.
        if let Some(p) = port.filter(|p| !said.is_empty() && p.open() != Some(false)) {
            p.send(&said);
        }
        !received.is_empty()
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// Run the printer on a thread until it is stopped or gone. `port` finds its serial port,
    /// or says the device is gone.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn run<P>(self: &Arc<Self>, port: P) -> Result<()>
    where
        P: Fn(&mut dyn FnMut(Option<&dyn SerialPort>)) -> bool + Send + 'static,
    {
        use web_time::{Duration, Instant};
        /// Between steps while a host is talking: it waits for each `ok`, so this bounds how
        /// fast it streams.
        const BUSY: Duration = Duration::from_millis(1);
        const IDLE: Duration = Duration::from_millis(10);
        /// How long after the last byte a host still counts as talking.
        const LINGER: Duration = Duration::from_millis(500);
        let weak = Arc::downgrade(self);
        std::thread::Builder::new()
            .name("printer3d".into())
            .spawn(move || {
                let mut last = Instant::now();
                let mut heard = None::<Instant>;
                loop {
                    let talking = heard.is_some_and(|h| h.elapsed() < LINGER);
                    std::thread::sleep(if talking { BUSY } else { IDLE });
                    let Some(printer) = weak.upgrade() else {
                        return;
                    };
                    if printer.stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let now = Instant::now();
                    let seconds = (now - last).as_secs_f64();
                    last = now;
                    let alive = port(&mut |p| {
                        if printer.step(p, seconds) {
                            heard = Some(now);
                        }
                    });
                    if !alive {
                        return;
                    }
                }
            })
            .map(|_| ())
            .map_err(|e| Error::from_io("starting the 3D printer's thread", &e))
    }
}

impl Printer3d for SharedMachine {
    fn prints(&self) -> Vec<Print3d> {
        self.lock().prints()
    }

    fn gcode(&self, id: u32) -> Option<Arc<Vec<u8>>> {
        self.lock().gcode(id)
    }

    fn laid(&self, id: u32) -> Option<Laid> {
        self.lock().laid(id)
    }

    fn act(&self, action: PrintAction) -> Result<()> {
        self.lock().act(action)
    }
}

/// The USB 3D printer: a serial port with the printer at its end.
pub struct UsbPrinter3d {
    port: Arc<CdcAcm>,
    printer: Arc<SharedMachine>,
    /// When [`UsbPrinter3d::tick`] last ran.
    ticked: Mutex<web_time::Instant>,
}

impl UsbPrinter3d {
    pub fn new(identity: Identity, name: &str) -> Result<Arc<Self>> {
        let printer = SharedMachine::new(name, &identity.serial);
        let port = CdcAcm::new(identity);
        // A web page has no threads: there agent-hardware-wasm calls `tick`.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let weak = Arc::downgrade(&port);
            printer.run(move |step| match weak.upgrade() {
                Some(port) => {
                    step(Some(port.as_ref()));
                    true
                }
                None => false,
            })?;
        }
        Ok(Arc::new(UsbPrinter3d {
            port,
            printer,
            ticked: Mutex::new(web_time::Instant::now()),
        }))
    }

    pub fn port(&self) -> &Arc<CdcAcm> {
        &self.port
    }

    pub fn printer(&self) -> &Arc<SharedMachine> {
        &self.printer
    }

    pub fn identity(&self) -> &Identity {
        self.port.identity()
    }

    /// Run the printer up to now, in a web page, where no thread does.
    pub fn tick(&self) {
        let now = web_time::Instant::now();
        let last = std::mem::replace(
            &mut *self.ticked.lock().unwrap_or_else(|e| e.into_inner()),
            now,
        );
        self.printer
            .step(Some(self.port.as_ref()), (now - last).as_secs_f64());
    }

    pub fn view(&self) -> Value {
        let serial = self.port.view();
        let mut v = self.printer.lock().view();
        v["configured"] = json!(serial.configured);
        v["open"] = json!(serial.dtr);
        v["line"] = json!(serial.line.summary());
        v
    }
}

/// A 3D printer behind another backend's serial port.
pub struct SerialPrinter {
    port: Arc<dyn Device>,
    printer: Arc<SharedMachine>,
}

impl SerialPrinter {
    /// Put a printer of this name and serial number behind `port`, a serial port.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn start(port: Box<dyn Device>, name: &str, serial: &str) -> Result<SerialPrinter> {
        let port: Arc<dyn Device> = Arc::from(port);
        let printer = SharedMachine::new(name, serial);
        let weak = Arc::downgrade(&port);
        let started = printer.run(move |step| match weak.upgrade() {
            Some(port) => {
                step(port.serial());
                true
            }
            None => false,
        });
        if let Err(e) = started {
            let _ = port.unplug();
            return Err(e);
        }
        Ok(SerialPrinter { port, printer })
    }
}

impl Device for SerialPrinter {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::new(
            ErrorCode::WrongKind,
            "a 3D printer takes no input events",
        ))
    }

    fn details(&self) -> Value {
        self.port.details()
    }

    /// As the USB printer reports it.
    fn observed(&self) -> Value {
        let serial = self.port.observed();
        let mut v = self.printer.lock().view();
        v["open"] = serial["open"].clone();
        v["line"] = serial["line"].clone();
        v
    }

    fn printer3d(&self) -> Option<&dyn Printer3d> {
        Some(self.printer.as_ref())
    }

    fn report(&self, state: &State) -> Result<()> {
        self.printer.report(state)
    }

    fn unplug(&self) -> Result<()> {
        self.printer.stop();
        self.port.unplug()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{serve, testing::*};
    use crate::usbip::cmd_submit;
    use tokio::io::AsyncWriteExt;

    fn identity() -> Identity {
        Identity {
            vendor_id: 0x1209,
            product_id: 0x0018,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "3D Printer".into(),
            serial: "AH-p3d1".into(),
        }
    }

    // A host over USB: opens the port, asks for the firmware, and is answered.
    #[tokio::test]
    async fn a_host_talks_to_it_over_usb() {
        let dev = UsbPrinter3d::new(identity(), "agent-hardware 3D Printer").unwrap();
        let (mut host, ours) = tokio::io::duplex(1 << 16);
        tokio::spawn(serve(ours, dev.port().clone()));
        // SET_CONTROL_LINE_STATE with DTR and RTS: the port is open.
        let r = control_out(&mut host, 1, [0x21, 0x22, 3, 0, 0, 0, 0, 0], &[]).await;
        assert_eq!(r.status, 0);
        host.write_all(&cmd_submit(2, false, 2, 5, [0; 8], b"M115\n"))
            .await
            .unwrap();
        assert_eq!(reply_dir(&mut host, false).await.status, 0);
        let mut said = Vec::new();
        let mut seq = 3;
        while !said.ends_with(b"\nok\n") {
            host.write_all(&cmd_submit(seq, true, 1, 64, [0; 8], &[]))
                .await
                .unwrap();
            said.extend(reply_dir(&mut host, true).await.data);
            seq += 1;
        }
        let said = String::from_utf8(said).unwrap();
        assert!(said.starts_with("FIRMWARE_NAME:Marlin"), "{said}");
        assert_eq!(dev.view()["open"], true);
    }

    #[test]
    fn a_closed_port_is_told_nothing() {
        let printer = SharedMachine::new("p", "s");
        let port = CdcAcm::new(identity());
        port.inbox().push(b"M105\n");
        printer.step(Some(port.as_ref()), 0.01);
        assert_eq!(port.view().pending, 0);
        assert_eq!(port.view().unread, 0, "but it was heard");
    }
}
