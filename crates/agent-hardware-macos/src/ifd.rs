//! `--via ifd`: a PIV smart card in one of the readers of agent-hardware's reader driver
//! (drivers/macos-smartcard), which `agent-hardware setup` installs and lists in
//! /etc/reader.conf, and macOS's reader service loads.
//!
//! Each reader listens on a localhost port ([`setup::CARD_PORT`] and after). A card is a
//! connection to one: the reader holds a card exactly while it is connected, so a daemon that
//! exits takes its cards out. The daemon answers the reader's power commands and APDUs with
//! the same [`PivCard`] the USB CCID reader carries, so macOS's built-in PIV support
//! (CryptoTokenKit's pivtoken) sees the card as it would a YubiKey's PIV application.
//!
//! `card <id> remove` closes the connection, and `insert` connects again. A reader service
//! that restarts (setup, `sudo pkill -9 -f com.apple.ifdreader.slotd`) drops the connection too; the card
//! then connects again once the reader listens, as the `hal` backend re-adds its devices
//! after coreaudiod restarts.

use crate::setup::{self, CARD_PORT, CARD_READERS};
use agent_hardware_core::{
    Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, InputEvent, PlugSpec, Result,
    State, Via,
};
use agent_hardware_usb::piv::{self, PivCard};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

const FIX: &str = "sudo agent-hardware setup";
/// How long a connection to a reader may take: it is on this machine.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
/// How often a card waiting to go (back) in tries its reader.
const RETRY: Duration = Duration::from_millis(250);

// The driver's messages (drivers/macos-smartcard/AgentHardwareCard.c).
const MSG_OFF: u8 = 0;
const MSG_ON: u8 = 1;
const MSG_RESET: u8 = 2;
const MSG_ATR: u8 = 4;
const VERDICT_YOURS: u8 = 1;

pub struct IfdBackend;

impl IfdBackend {
    /// Why the backend cannot plug, and the fix; `None` when the driver and readers are in
    /// place. Whether the reader service has loaded them shows at plug time: asking a reader
    /// here would put a card in it.
    fn missing() -> Option<(String, &'static str)> {
        if setup::CARD_DRIVER_BINARY.is_empty() {
            return Some((
                "this agent-hardware was built without the macOS SDK, so it carries no smart card reader driver".into(),
                "xcode-select --install, then rebuild agent-hardware",
            ));
        }
        if !std::path::Path::new(setup::CARD_DRIVER).exists() {
            return Some((
                "agent-hardware's smart card reader driver is not installed".into(),
                FIX,
            ));
        }
        if !setup::installed_card_driver_matches() {
            return Some((
                "the installed smart card reader driver is from another build of agent-hardware"
                    .into(),
                FIX,
            ));
        }
        if !setup::readers_listed() {
            return Some((
                format!(
                    "{} does not list agent-hardware's readers",
                    setup::READER_CONF
                ),
                FIX,
            ));
        }
        None
    }
}

impl Backend for IfdBackend {
    fn via(&self) -> Via {
        Via::Ifd
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Smartcard]
    }

    fn status(&self) -> BackendStatus {
        let missing = Self::missing();
        BackendStatus {
            via: Via::Ifd,
            available: missing.is_none(),
            kinds: self.kinds().to_vec(),
            reason: missing.as_ref().map(|(why, _)| why.clone()),
            fix: missing.map(|(_, fix)| fix.to_string()),
        }
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        if spec.kind != DeviceKind::Smartcard {
            return Err(Error::new(
                ErrorCode::Unsupported,
                format!("a smart card reader cannot be a {}", spec.kind.name()),
            ));
        }
        if let Some((why, fix)) = Self::missing() {
            return Err(Error::new(ErrorCode::BackendUnavailable, why).with_fix(fix));
        }
        let card = PivCard::new(&spec.card)?;
        let (stream, reader) = take_reader()?;
        Ok(Box::new(IfdCard::start(
            card,
            reader,
            CARD_PORT + reader,
            stream,
            &spec.id,
        )?))
    }
}

/// Connect to the first reader that takes a card: its connection and number (0-based).
fn take_reader() -> Result<(TcpStream, u16)> {
    let mut busy = 0;
    for reader in 0..CARD_READERS {
        match connect(CARD_PORT + reader) {
            Ok(Some(stream)) => return Ok((stream, reader)),
            Ok(None) => busy += 1,
            Err(_) => {}
        }
    }
    Err(if busy == CARD_READERS {
        Error::new(
            ErrorCode::BackendUnavailable,
            format!("all {CARD_READERS} of agent-hardware's smart card readers hold a card"),
        )
        .with_fix("unplug a smart card, in this session or another")
    } else {
        Error::new(ErrorCode::BackendUnavailable, "no agent-hardware smart card reader is listening: macOS's reader service has not loaded the driver")
            .with_fix("sudo pkill -9 -f com.apple.ifdreader.slotd  (launchd starts it again, and it reads /etc/reader.conf), or sudo agent-hardware setup")
    })
}

/// Connect to the reader on `port` as its card: the connection, `None` when the reader holds
/// another card, or the error when nothing listens there.
fn connect(port: u16) -> std::io::Result<Option<TcpStream>> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(CONNECT_TIMEOUT))?;
    let verdict = read_message(&mut stream)?;
    stream.set_read_timeout(None)?;
    Ok((verdict == [VERDICT_YOURS]).then_some(stream))
}

fn read_message(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut head = [0u8; 2];
    stream.read_exact(&mut head)?;
    let mut body = vec![0u8; u16::from_be_bytes(head) as usize];
    stream.read_exact(&mut body)?;
    Ok(body)
}

fn write_message(stream: &mut TcpStream, body: &[u8]) -> std::io::Result<()> {
    let len =
        u16::try_from(body.len()).map_err(|_| std::io::Error::other("a message over 64 KiB"))?;
    let mut out = len.to_be_bytes().to_vec();
    out.extend_from_slice(body);
    stream.write_all(&out)
}

struct Inner {
    card: PivCard,
    /// Whether the card is in the reader, as `card insert|remove` last said.
    inserted: bool,
    /// Whether the reader has it: connected to the driver.
    connected: bool,
    powered: bool,
    /// The connection, for `remove` and `unplug` to close.
    stream: Option<TcpStream>,
    /// Times the card went back in after the reader service dropped it.
    reconnects: u32,
}

struct Shared {
    reader: u16,
    port: u16,
    stop: AtomicBool,
    inner: Mutex<Inner>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Serve the reader while the card is in it; connect again when it is (back) in and the
    /// connection is gone. `first` is the connection plug made.
    fn pump(&self, mut first: Option<TcpStream>) {
        while !self.stop.load(Ordering::Acquire) {
            let stream = match first.take() {
                Some(s) => Some(s),
                None if self.lock().inserted => connect(self.port).ok().flatten(),
                None => None,
            };
            let Some(mut stream) = stream else {
                std::thread::sleep(RETRY);
                continue;
            };
            {
                let mut inner = self.lock();
                // Taken out, or unplugged, while connecting.
                if !inner.inserted || self.stop.load(Ordering::Acquire) {
                    let _ = stream.shutdown(Shutdown::Both);
                    continue;
                }
                if !inner.connected {
                    inner.reconnects += 1;
                }
                inner.connected = true;
                inner.stream = stream.try_clone().ok();
            }
            self.serve(&mut stream);
            let mut inner = self.lock();
            inner.connected = false;
            inner.powered = false;
            inner.stream = None;
            inner.card.reset();
        }
    }

    /// Answer the reader until the connection closes.
    fn serve(&self, stream: &mut TcpStream) {
        while let Ok(message) = read_message(stream) {
            let reply = {
                let mut inner = self.lock();
                match message.as_slice() {
                    [MSG_OFF] => {
                        inner.powered = false;
                        inner.card.reset();
                        None
                    }
                    [MSG_ON] => {
                        inner.powered = true;
                        None
                    }
                    [MSG_RESET] => {
                        inner.powered = true;
                        inner.card.reset();
                        None
                    }
                    [MSG_ATR] => Some(piv::atr()),
                    [_] | [] => None,
                    apdu => Some(inner.card.transmit(apdu)),
                }
            };
            if let Some(reply) = reply {
                if write_message(stream, &reply).is_err() {
                    return;
                }
            }
        }
    }

    /// Put the card in or take it out. Taking it out closes the connection, which the reader
    /// sees as the card pulled; the pump connects again on `insert`.
    fn insert(&self, inserted: bool) {
        let mut inner = self.lock();
        inner.inserted = inserted;
        if !inserted {
            if let Some(s) = inner.stream.take() {
                let _ = s.shutdown(Shutdown::Both);
            }
        }
    }
}

struct IfdCard {
    shared: Arc<Shared>,
    pump: Mutex<Option<JoinHandle<()>>>,
}

impl IfdCard {
    /// The card in reader `reader` (0-based), listening on `port`, connected as `stream`.
    fn start(
        card: PivCard,
        reader: u16,
        port: u16,
        stream: TcpStream,
        id: &str,
    ) -> Result<IfdCard> {
        let shared = Arc::new(Shared {
            reader,
            port,
            stop: AtomicBool::new(false),
            inner: Mutex::new(Inner {
                card,
                inserted: true,
                connected: true,
                powered: false,
                stream: None,
                reconnects: 0,
            }),
        });
        let pump = {
            let shared = Arc::clone(&shared);
            std::thread::Builder::new()
                .name(format!("ifd {id}"))
                .spawn(move || shared.pump(Some(stream)))
                .map_err(|e| Error::from_io("starting the card thread", &e))?
        };
        Ok(IfdCard {
            shared,
            pump: Mutex::new(Some(pump)),
        })
    }
}

impl Device for IfdCard {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::new(
            ErrorCode::WrongKind,
            "a smart card takes no input events: use `card <id> insert|remove`",
        ))
    }

    fn details(&self) -> Value {
        json!({
            "reader": format!("agent-hardware Reader {}", self.shared.reader + 1),
            "port": self.shared.port,
            "driver": setup::CARD_DRIVER,
        })
    }

    fn observed(&self) -> Value {
        let inner = self.shared.lock();
        let mut v = json!({
            "inserted": inner.inserted,
            "in_reader": inner.connected,
            "powered": inner.powered,
            "reconnects": inner.reconnects,
        });
        if let (Value::Object(o), Value::Object(card)) = (&mut v, inner.card.view()) {
            o.extend(card);
        }
        v
    }

    fn report(&self, state: &State) -> Result<()> {
        match state {
            State::Smartcard { inserted } => {
                self.shared.insert(*inserted);
                Ok(())
            }
            other => Err(Error::new(
                ErrorCode::WrongKind,
                format!("a smart card has no {} state", other.kind().name()),
            )),
        }
    }

    fn unplug(&self) -> Result<()> {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.insert(false);
        if let Some(pump) = self.pump.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = pump.join();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_hardware_core::CardSpec;
    use std::net::TcpListener;

    /// What the driver does: tell the card the reader is its, power it, ask its ATR, send
    /// it an APDU.
    fn reader_side(listener: &TcpListener) -> TcpStream {
        let (mut s, _) = listener.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write_message(&mut s, &[VERDICT_YOURS]).unwrap();
        s
    }

    #[test]
    fn the_card_answers_the_reader_and_comes_back_after_the_reader_restarts() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept = std::thread::spawn(move || (reader_side(&listener), listener));
        let stream = connect(port).unwrap().expect("the reader is ours");
        let (mut reader, listener) = accept.join().unwrap();
        let card = IfdCard::start(
            PivCard::new(&CardSpec::default()).unwrap(),
            0,
            port,
            stream,
            "card1",
        )
        .unwrap();

        write_message(&mut reader, &[MSG_ON]).unwrap();
        write_message(&mut reader, &[MSG_ATR]).unwrap();
        assert_eq!(read_message(&mut reader).unwrap(), piv::atr());
        // SELECT the PIV application (SP 800-73-4 Part 2 §3.1.1): its property template, 9000.
        let mut select = vec![0x00, 0xA4, 0x04, 0x00, piv::PIV_AID.len() as u8];
        select.extend_from_slice(&piv::PIV_AID);
        let answer = read_after(&mut reader, &select);
        assert_eq!(
            (answer[0], &answer[answer.len() - 2..]),
            (0x61, &[0x90, 0x00][..]),
            "{answer:02x?}"
        );
        assert_eq!(card.observed()["powered"], true);

        // The reader service restarts: the card goes back in once the reader listens again.
        drop(reader);
        let mut reader = reader_side(&listener);
        assert_eq!(
            read_after(&mut reader, &select)[answer.len() - 2..],
            [0x90, 0x00]
        );
        assert_eq!(card.observed()["reconnects"], 1);

        // Taken out: the reader sees the connection close, and no new one comes.
        card.report(&State::Smartcard { inserted: false }).unwrap();
        assert!(read_message(&mut reader).is_err());
        listener.set_nonblocking(true).unwrap();
        std::thread::sleep(RETRY * 3);
        assert!(listener.accept().is_err(), "a removed card stays out");
        listener.set_nonblocking(false).unwrap();

        // Back in.
        card.report(&State::Smartcard { inserted: true }).unwrap();
        let mut reader = reader_side(&listener);
        assert_eq!(
            read_after(&mut reader, &select)[answer.len() - 2..],
            [0x90, 0x00]
        );
        card.unplug().unwrap();
        assert!(read_message(&mut reader).is_err());
    }

    fn read_after(reader: &mut TcpStream, apdu: &[u8]) -> Vec<u8> {
        write_message(reader, apdu).unwrap();
        read_message(reader).unwrap()
    }
}
