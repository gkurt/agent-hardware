//! The USB/IP handshake that precedes [`usbip`](crate::usbip) traffic on a network connection
//! (Linux `Documentation/usb/usbip_protocol.rst`, "OP_REQ_DEVLIST" and "OP_REQ_IMPORT").
//!
//! Linux's vhci-hcd takes an already-imported socket through sysfs, so it never needs this.
//! A client that connects by itself does: usbip-win2's driver, `usbip attach` on another
//! machine, or `usbip list -r`. Each connection carries one operation: a device list, after
//! which the server closes it, or an import, after which the same connection carries the
//! device's URBs until it is detached.
//!
//! The device's description in the replies is read from the device itself, by asking it for
//! its device and configuration descriptors on endpoint 0, so it cannot disagree with what
//! the host enumerates a moment later.

use crate::descriptors::{DT_CONFIGURATION, DT_DEVICE};
use crate::server::{ControlReply, Function, Setup};
use crate::Speed;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The protocol version every current client speaks (usbip-utils 1.1.1).
pub const VERSION: u16 = 0x0111;
pub const OP_REQ_DEVLIST: u16 = 0x8005;
pub const OP_REP_DEVLIST: u16 = 0x0005;
pub const OP_REQ_IMPORT: u16 = 0x8003;
pub const OP_REP_IMPORT: u16 = 0x0003;
/// `ST_OK` and `ST_NA` (`usbip_common.h`): the request succeeded, or the device is not
/// available (no such bus id).
const ST_OK: u32 = 0;
const ST_NA: u32 = 1;
/// The size of `struct usbip_usb_device` on the wire.
pub const DEVICE_LEN: usize = 312;

/// What one connection asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handshake {
    /// The client listed the exported devices; the connection is done.
    Listed,
    /// The client imported the device; URBs follow on the same connection.
    Imported,
    /// The client asked for a bus id this server does not export; it was told so.
    Refused { busid: String },
}

/// How the server describes its one device: the bus id it is exported under and its bus
/// numbers, which the client copies into the `devid` of every URB.
#[derive(Debug, Clone)]
pub struct Export {
    pub busid: String,
    pub busnum: u32,
    pub devnum: u32,
    pub speed: Speed,
}

impl Export {
    /// Bus id `<busnum>-<devnum>`, as Linux names a device on a root port.
    pub fn new(busnum: u32, devnum: u32, speed: Speed) -> Export {
        Export {
            busid: format!("{busnum}-{devnum}"),
            busnum,
            devnum,
            speed,
        }
    }
}

fn bad(msg: String) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, msg)
}

/// Read one operation request from `stream` and answer it.
pub async fn accept<S, F>(stream: &mut S, export: &Export, device: &F) -> std::io::Result<Handshake>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: Function + ?Sized,
{
    let mut head = [0u8; 8];
    stream.read_exact(&mut head).await?;
    let version = u16::from_be_bytes([head[0], head[1]]);
    let code = u16::from_be_bytes([head[2], head[3]]);
    // Clients send the version they speak and servers answer with theirs; Linux's usbipd
    // refuses a different one, and so does this.
    if version != VERSION {
        return Err(bad(format!(
            "USB/IP version {version:#06x}; this server speaks {VERSION:#06x}"
        )));
    }
    let described = describe(export, device);
    match code {
        OP_REQ_DEVLIST => {
            let (dev, interfaces) = described?;
            let mut reply = op_header(OP_REP_DEVLIST, ST_OK);
            reply.extend_from_slice(&1u32.to_be_bytes());
            reply.extend_from_slice(&dev);
            for (class, subclass, protocol) in interfaces {
                reply.extend_from_slice(&[class, subclass, protocol, 0]);
            }
            stream.write_all(&reply).await?;
            stream.flush().await?;
            Ok(Handshake::Listed)
        }
        OP_REQ_IMPORT => {
            let mut busid = [0u8; 32];
            stream.read_exact(&mut busid).await?;
            let end = busid.iter().position(|&b| b == 0).unwrap_or(busid.len());
            let asked = String::from_utf8_lossy(&busid[..end]).into_owned();
            if asked != export.busid {
                stream.write_all(&op_header(OP_REP_IMPORT, ST_NA)).await?;
                stream.flush().await?;
                return Ok(Handshake::Refused { busid: asked });
            }
            let (dev, _) = described?;
            let mut reply = op_header(OP_REP_IMPORT, ST_OK);
            reply.extend_from_slice(&dev);
            stream.write_all(&reply).await?;
            stream.flush().await?;
            Ok(Handshake::Imported)
        }
        other => Err(bad(format!("unknown USB/IP operation {other:#06x}"))),
    }
}

fn op_header(code: u16, status: u32) -> Vec<u8> {
    let mut m = Vec::with_capacity(8 + DEVICE_LEN);
    m.extend_from_slice(&VERSION.to_be_bytes());
    m.extend_from_slice(&code.to_be_bytes());
    m.extend_from_slice(&status.to_be_bytes());
    m
}

type Interfaces = Vec<(u8, u8, u8)>;

/// `struct usbip_usb_device` for the device, and its interfaces' class triples.
fn describe<F: Function + ?Sized>(
    export: &Export,
    device: &F,
) -> std::io::Result<(Vec<u8>, Interfaces)> {
    let get = |kind: u8, len: u16| -> std::io::Result<Vec<u8>> {
        let setup = Setup {
            request_type: 0x80,
            request: 0x06,
            value: (kind as u16) << 8,
            index: 0,
            length: len,
        };
        match device.control(setup, &[]) {
            ControlReply::Data(d) => Ok(d),
            ControlReply::Ack | ControlReply::Stall => {
                Err(bad(format!("the device has no descriptor of type {kind}")))
            }
        }
    };
    let dd = get(DT_DEVICE, 18)?;
    if dd.len() < 18 {
        return Err(bad("short device descriptor".into()));
    }
    let config = get(DT_CONFIGURATION, u16::MAX)?;
    // Interface descriptors (type 4) of alternate setting 0, in order.
    let mut interfaces = Vec::new();
    let mut at = 0;
    let mut configuration_value = 1;
    while at + 2 <= config.len() {
        let (len, kind) = (config[at] as usize, config[at + 1]);
        if len < 2 || at + len > config.len() {
            break;
        }
        match kind {
            DT_CONFIGURATION if len >= 6 => configuration_value = config[at + 5],
            0x04 if len >= 9 && config[at + 3] == 0 => {
                interfaces.push((config[at + 5], config[at + 6], config[at + 7]))
            }
            _ => {}
        }
        at += len;
    }

    let mut d = Vec::with_capacity(DEVICE_LEN);
    let mut path = [0u8; 256];
    let p = format!("/agent-hardware/{}", export.busid);
    path[..p.len().min(255)].copy_from_slice(&p.as_bytes()[..p.len().min(255)]);
    d.extend_from_slice(&path);
    let mut busid = [0u8; 32];
    busid[..export.busid.len().min(31)]
        .copy_from_slice(&export.busid.as_bytes()[..export.busid.len().min(31)]);
    d.extend_from_slice(&busid);
    d.extend_from_slice(&export.busnum.to_be_bytes());
    d.extend_from_slice(&export.devnum.to_be_bytes());
    d.extend_from_slice(&(export.speed as u32).to_be_bytes());
    // idVendor, idProduct and bcdDevice are little-endian in the descriptor, big-endian here.
    for at in [8, 10, 12] {
        d.extend_from_slice(&u16::from_le_bytes([dd[at], dd[at + 1]]).to_be_bytes());
    }
    // bDeviceClass, bDeviceSubClass, bDeviceProtocol, bConfigurationValue,
    // bNumConfigurations, bNumInterfaces.
    d.extend_from_slice(&[
        dd[4],
        dd[5],
        dd[6],
        configuration_value,
        dd[17],
        interfaces.len() as u8,
    ]);
    debug_assert_eq!(d.len(), DEVICE_LEN);
    Ok((d, interfaces))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptors::Identity;
    use tokio::io::duplex;
    use tokio::sync::Notify;

    /// A device with one HID interface, answering only GET_DESCRIPTOR.
    struct Dev {
        ready: Notify,
    }

    fn identity() -> Identity {
        Identity {
            vendor_id: 0x1209,
            product_id: 0x0001,
            bcd_device: 0x0100,
            manufacturer: "m".into(),
            product: "p".into(),
            serial: "AH1".into(),
        }
    }

    impl Function for Dev {
        fn control(&self, setup: Setup, _data: &[u8]) -> ControlReply {
            let device = crate::descriptors::device(&identity(), 64, 0, 0, 0);
            let mut config = vec![9, 2, 0, 0, 1, 1, 0, 0x80, 50];
            config.extend_from_slice(&[9, 4, 0, 0, 1, 3, 1, 1, 0]);
            let total = config.len() as u16;
            config[2..4].copy_from_slice(&total.to_le_bytes());
            crate::server::standard(setup, &identity(), &device, &config)
                .unwrap_or(ControlReply::Stall)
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
    }

    #[tokio::test]
    async fn import_and_list() {
        let export = Export::new(1, 2, Speed::Full);
        let dev = Dev {
            ready: Notify::new(),
        };

        let (mut client, mut server) = duplex(4096);
        let mut req = op_header(OP_REQ_IMPORT, 0);
        let mut busid = [0u8; 32];
        busid[..3].copy_from_slice(b"1-2");
        req.extend_from_slice(&busid);
        client.write_all(&req).await.unwrap();
        assert_eq!(
            accept(&mut server, &export, &dev).await.unwrap(),
            Handshake::Imported
        );
        let mut reply = vec![0u8; 8 + DEVICE_LEN];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply[..8], &[0x01, 0x11, 0x00, 0x03, 0, 0, 0, 0]);
        let d = &reply[8..];
        assert_eq!(&d[256..259], b"1-2");
        assert_eq!(
            u32::from_be_bytes(d[288..292].try_into().unwrap()),
            1,
            "busnum"
        );
        assert_eq!(
            u32::from_be_bytes(d[292..296].try_into().unwrap()),
            2,
            "devnum"
        );
        assert_eq!(
            u32::from_be_bytes(d[296..300].try_into().unwrap()),
            Speed::Full as u32
        );
        assert_eq!(
            &d[300..304],
            &[0x12, 0x09, 0x00, 0x01],
            "vendor and product, big-endian"
        );
        assert_eq!(d[311], 1, "one interface");

        let (mut client, mut server) = duplex(4096);
        client
            .write_all(&op_header(OP_REQ_DEVLIST, 0))
            .await
            .unwrap();
        assert_eq!(
            accept(&mut server, &export, &dev).await.unwrap(),
            Handshake::Listed
        );
        let mut reply = vec![0u8; 12 + DEVICE_LEN + 4];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(
            u32::from_be_bytes(reply[8..12].try_into().unwrap()),
            1,
            "one device"
        );
        assert_eq!(
            &reply[12 + DEVICE_LEN..],
            &[3, 1, 1, 0],
            "the HID boot interface"
        );

        let (mut client, mut server) = duplex(4096);
        let mut req = op_header(OP_REQ_IMPORT, 0);
        req.extend_from_slice(&[b'9'; 32]);
        client.write_all(&req).await.unwrap();
        assert!(matches!(
            accept(&mut server, &export, &dev).await.unwrap(),
            Handshake::Refused { .. }
        ));
        let mut reply = [0u8; 8];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply[4..], &[0, 0, 0, 1], "ST_NA");
    }
}
