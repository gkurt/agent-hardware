//! The USB/IP wire format after attachment (Linux `Documentation/usb/usbip_protocol.rst`).
//!
//! Every message starts with a 48-byte big-endian header: a 20-byte basic header
//! (command, seqnum, devid, direction, ep) and a 28-byte command-specific part. The
//! `OP_REQ_DEVLIST`/`OP_REQ_IMPORT` handshake that precedes this on a network connection is
//! not needed when the device is attached through vhci's sysfs `attach` file; it is in
//! [`usbip_net`](crate::usbip_net).

use tokio::io::{AsyncRead, AsyncReadExt};

pub const CMD_SUBMIT: u32 = 0x0001;
pub const CMD_UNLINK: u32 = 0x0002;
pub const RET_SUBMIT: u32 = 0x0003;
pub const RET_UNLINK: u32 = 0x0004;

pub const HEADER_LEN: usize = 48;
/// An isochronous packet descriptor: offset, length, actual_length, status.
pub const ISO_DESCRIPTOR_LEN: usize = 16;

/// `-EPIPE`: the endpoint stalled (an unsupported request).
pub const STATUS_STALL: i32 = -32;
/// `-ECONNRESET`: the URB was unlinked before it completed.
pub const STATUS_UNLINKED: i32 = -104;

/// Largest transfer accepted from the host, to bound allocation on a corrupt stream.
const MAX_TRANSFER: u32 = 16 * 1024 * 1024;
const MAX_ISO_PACKETS: i32 = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submit {
    pub seqnum: u32,
    pub devid: u32,
    /// The data stage goes device-to-host.
    pub dir_in: bool,
    /// Endpoint number, without the direction bit.
    pub ep: u32,
    pub transfer_flags: u32,
    pub transfer_buffer_length: u32,
    pub number_of_packets: i32,
    pub interval: i32,
    pub setup: [u8; 8],
    /// Host-to-device payload (empty for IN transfers).
    pub data: Vec<u8>,
    /// The packets of an isochronous transfer; empty for any other kind.
    pub iso: Vec<IsoPacket>,
}

impl Submit {
    pub fn is_iso(&self) -> bool {
        !self.iso.is_empty()
    }
}

/// One packet of an isochronous transfer: where it sits in the transfer buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IsoPacket {
    pub offset: u32,
    pub length: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Submit(Submit),
    Unlink { seqnum: u32, unlink_seqnum: u32 },
}

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn bad(msg: String) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, msg)
}

/// Read the next command. `Ok(None)` is a clean end of stream (the host detached).
pub async fn read_command<R: AsyncRead + Unpin>(r: &mut R) -> std::io::Result<Option<Command>> {
    let mut h = [0u8; HEADER_LEN];
    match r.read_exact(&mut h).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let command = be32(&h, 0);
    let seqnum = be32(&h, 4);
    match command {
        CMD_SUBMIT => {
            let dir_in = be32(&h, 12) == 1;
            let transfer_buffer_length = be32(&h, 24);
            let number_of_packets = be32(&h, 32) as i32;
            if transfer_buffer_length > MAX_TRANSFER {
                return Err(bad(format!("transfer of {transfer_buffer_length} bytes")));
            }
            let mut data = Vec::new();
            if !dir_in && transfer_buffer_length > 0 {
                data = vec![0u8; transfer_buffer_length as usize];
                r.read_exact(&mut data).await?;
            }
            // Isochronous packet descriptors follow the payload, in both directions (vhci sends
            // them for IN transfers too). Non-isochronous transfers carry 0, or -1 from some
            // clients.
            let mut iso = Vec::new();
            if number_of_packets > 0 && number_of_packets != -1 {
                if number_of_packets > MAX_ISO_PACKETS {
                    return Err(bad(format!("{number_of_packets} iso packets")));
                }
                let mut raw = vec![0u8; number_of_packets as usize * ISO_DESCRIPTOR_LEN];
                r.read_exact(&mut raw).await?;
                iso = raw
                    .chunks_exact(ISO_DESCRIPTOR_LEN)
                    .map(|d| IsoPacket {
                        offset: be32(d, 0),
                        length: be32(d, 4),
                    })
                    .collect();
                if iso
                    .iter()
                    .any(|p| p.offset.saturating_add(p.length) > transfer_buffer_length)
                {
                    return Err(bad("iso packet outside its transfer buffer".into()));
                }
            }
            let mut setup = [0u8; 8];
            setup.copy_from_slice(&h[40..48]);
            Ok(Some(Command::Submit(Submit {
                seqnum,
                devid: be32(&h, 8),
                dir_in,
                ep: be32(&h, 16),
                transfer_flags: be32(&h, 20),
                transfer_buffer_length,
                number_of_packets,
                interval: be32(&h, 36) as i32,
                setup,
                data,
                iso,
            })))
        }
        CMD_UNLINK => Ok(Some(Command::Unlink {
            seqnum,
            unlink_seqnum: be32(&h, 20),
        })),
        other => Err(bad(format!("unknown USB/IP command {other:#x}"))),
    }
}

fn header(command: u32, seqnum: u32) -> Vec<u8> {
    let mut h = Vec::with_capacity(HEADER_LEN);
    h.extend_from_slice(&command.to_be_bytes());
    h.extend_from_slice(&seqnum.to_be_bytes());
    h.extend_from_slice(&[0u8; 12]); // devid, direction, ep: zero in replies
    h
}

/// `RET_SUBMIT` for `submit`, carrying `data` back for IN transfers.
pub fn ret_submit(submit: &Submit, status: i32, data: &[u8]) -> Vec<u8> {
    let mut m = header(RET_SUBMIT, submit.seqnum);
    let actual = if submit.dir_in {
        data.len()
    } else if status == 0 {
        submit.transfer_buffer_length as usize
    } else {
        0
    };
    m.extend_from_slice(&status.to_be_bytes());
    m.extend_from_slice(&(actual as u32).to_be_bytes());
    m.extend_from_slice(&0u32.to_be_bytes()); // start_frame
    m.extend_from_slice(&submit.number_of_packets.to_be_bytes());
    m.extend_from_slice(&0u32.to_be_bytes()); // error_count
    m.extend_from_slice(&[0u8; 8]);
    if submit.dir_in {
        m.extend_from_slice(data);
    }
    m
}

/// `RET_SUBMIT` for an isochronous `submit`. For IN, `packets` holds each packet's data (at
/// most its requested length; missing packets are empty), sent back to back with no gaps, as
/// the Linux stub driver does; vhci spreads them to their offsets from the descriptors that
/// follow. For OUT, `packets` is ignored and every packet reports its full length.
pub fn ret_submit_iso(submit: &Submit, status: i32, packets: &[Vec<u8>]) -> Vec<u8> {
    let actual: Vec<u32> = submit
        .iso
        .iter()
        .enumerate()
        .map(|(i, p)| match (submit.dir_in, status) {
            (_, s) if s != 0 => 0,
            (true, _) => packets.get(i).map_or(0, |d| (d.len() as u32).min(p.length)),
            (false, _) => p.length,
        })
        .collect();
    let total: u32 = actual.iter().sum();
    let mut m = header(RET_SUBMIT, submit.seqnum);
    m.extend_from_slice(&status.to_be_bytes());
    m.extend_from_slice(&total.to_be_bytes());
    m.extend_from_slice(&0u32.to_be_bytes()); // start_frame
    m.extend_from_slice(&(submit.iso.len() as u32).to_be_bytes());
    m.extend_from_slice(&0u32.to_be_bytes()); // error_count
    m.extend_from_slice(&[0u8; 8]);
    if submit.dir_in {
        for (i, &n) in actual.iter().enumerate() {
            if n > 0 {
                m.extend_from_slice(&packets[i][..n as usize]);
            }
        }
    }
    for (p, n) in submit.iso.iter().zip(&actual) {
        m.extend_from_slice(&p.offset.to_be_bytes());
        m.extend_from_slice(&p.length.to_be_bytes());
        m.extend_from_slice(&n.to_be_bytes());
        m.extend_from_slice(&if status != 0 { status } else { 0 }.to_be_bytes());
    }
    m
}

/// `RET_UNLINK`: `status` is [`STATUS_UNLINKED`] if the URB was still pending, else 0.
pub fn ret_unlink(seqnum: u32, status: i32) -> Vec<u8> {
    let mut m = header(RET_UNLINK, seqnum);
    m.extend_from_slice(&status.to_be_bytes());
    m.extend_from_slice(&[0u8; 24]);
    m
}

/// Encode a `CMD_SUBMIT` — what the host side sends. Used by tests and by host-side tooling.
pub fn cmd_submit(
    seqnum: u32,
    dir_in: bool,
    ep: u32,
    length: u32,
    setup: [u8; 8],
    data: &[u8],
) -> Vec<u8> {
    let mut m = Vec::with_capacity(HEADER_LEN + data.len());
    for v in [
        CMD_SUBMIT,
        seqnum,
        0x0001_0002,
        dir_in as u32,
        ep,
        0,
        length,
        0,
        0,
        0,
    ] {
        m.extend_from_slice(&v.to_be_bytes());
    }
    m.extend_from_slice(&setup);
    if !dir_in {
        m.extend_from_slice(data);
    }
    m
}

/// Encode an isochronous IN `CMD_SUBMIT` of packets of the given lengths, as vhci does.
pub fn cmd_submit_iso_in(seqnum: u32, ep: u32, lengths: &[u32]) -> Vec<u8> {
    let total: u32 = lengths.iter().sum();
    let mut m = Vec::new();
    for v in [
        CMD_SUBMIT,
        seqnum,
        0x0001_0002,
        1,
        ep,
        0,
        total,
        0,
        lengths.len() as u32,
        1,
    ] {
        m.extend_from_slice(&v.to_be_bytes());
    }
    m.extend_from_slice(&[0u8; 8]);
    let mut offset = 0;
    for &len in lengths {
        for v in [offset, len, 0, 0] {
            m.extend_from_slice(&v.to_be_bytes());
        }
        offset += len;
    }
    m
}

/// Encode an isochronous OUT `CMD_SUBMIT` carrying `packets` back to back, as vhci does: the
/// whole transfer buffer, then one descriptor per packet.
pub fn cmd_submit_iso_out(seqnum: u32, ep: u32, packets: &[&[u8]]) -> Vec<u8> {
    let total: u32 = packets.iter().map(|p| p.len() as u32).sum();
    let mut m = Vec::new();
    for v in [
        CMD_SUBMIT,
        seqnum,
        0x0001_0002,
        0,
        ep,
        0,
        total,
        0,
        packets.len() as u32,
        1,
    ] {
        m.extend_from_slice(&v.to_be_bytes());
    }
    m.extend_from_slice(&[0u8; 8]);
    for p in packets {
        m.extend_from_slice(p);
    }
    let mut offset = 0;
    for p in packets {
        for v in [offset, p.len() as u32, 0, 0] {
            m.extend_from_slice(&v.to_be_bytes());
        }
        offset += p.len() as u32;
    }
    m
}

pub fn cmd_unlink(seqnum: u32, unlink_seqnum: u32) -> Vec<u8> {
    let mut m = Vec::with_capacity(HEADER_LEN);
    for v in [CMD_UNLINK, seqnum, 0x0001_0002, 0, 0, unlink_seqnum] {
        m.extend_from_slice(&v.to_be_bytes());
    }
    m.extend_from_slice(&[0u8; 24]);
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn submit_round_trip() {
        let setup = [0x21, 0x09, 0x00, 0x02, 0, 0, 1, 0];
        let bytes = cmd_submit(7, false, 0, 1, setup, &[0x02]);
        assert_eq!(bytes.len(), HEADER_LEN + 1);
        let cmd = read_command(&mut &bytes[..]).await.unwrap().unwrap();
        let Command::Submit(s) = cmd else {
            panic!("not a submit")
        };
        assert_eq!(
            (s.seqnum, s.dir_in, s.ep, s.setup, s.data.clone()),
            (7, false, 0, setup, vec![0x02])
        );
        let ret = ret_submit(&s, 0, &[]);
        assert_eq!(ret.len(), HEADER_LEN);
        assert_eq!(be32(&ret, 0), RET_SUBMIT);
        assert_eq!(
            be32(&ret, 24),
            1,
            "OUT transfer reports its full length as done"
        );
    }

    #[tokio::test]
    async fn iso_round_trip() {
        let bytes = cmd_submit_iso_in(3, 1, &[96, 96, 96]);
        assert_eq!(bytes.len(), HEADER_LEN + 3 * ISO_DESCRIPTOR_LEN);
        let Command::Submit(s) = read_command(&mut &bytes[..]).await.unwrap().unwrap() else {
            panic!("not a submit")
        };
        assert_eq!(
            s.iso,
            vec![
                IsoPacket {
                    offset: 0,
                    length: 96
                },
                IsoPacket {
                    offset: 96,
                    length: 96
                },
                IsoPacket {
                    offset: 192,
                    length: 96
                }
            ]
        );

        // Packed data (96 + 0 + 40 bytes), then descriptors keeping the requested offsets.
        let ret = ret_submit_iso(&s, 0, &[vec![1; 100], vec![], vec![2; 40]]);
        assert_eq!(ret.len(), HEADER_LEN + 136 + 3 * ISO_DESCRIPTOR_LEN);
        assert_eq!(
            (be32(&ret, 24), be32(&ret, 32)),
            (136, 3),
            "actual_length and number_of_packets"
        );
        assert_eq!(&ret[HEADER_LEN + 95..HEADER_LEN + 97], &[1, 2]);
        let d = HEADER_LEN + 136 + 2 * ISO_DESCRIPTOR_LEN;
        assert_eq!(
            (be32(&ret, d), be32(&ret, d + 4), be32(&ret, d + 8)),
            (192, 96, 40)
        );
        assert_eq!(
            be32(&ret, HEADER_LEN + 136 + 8),
            96,
            "a long packet is cut to its length"
        );
    }

    #[tokio::test]
    async fn iso_out_round_trip() {
        let bytes = cmd_submit_iso_out(5, 1, &[&[1; 192], &[2; 188]]);
        assert_eq!(bytes.len(), HEADER_LEN + 380 + 2 * ISO_DESCRIPTOR_LEN);
        let Command::Submit(s) = read_command(&mut &bytes[..]).await.unwrap().unwrap() else {
            panic!("not a submit")
        };
        assert!(!s.dir_in && s.is_iso());
        assert_eq!(
            s.iso,
            vec![
                IsoPacket {
                    offset: 0,
                    length: 192
                },
                IsoPacket {
                    offset: 192,
                    length: 188
                }
            ]
        );
        assert_eq!((s.data[191], s.data[192]), (1, 2));

        // No data comes back; every packet reports its whole length done.
        let ret = ret_submit_iso(&s, 0, &[]);
        assert_eq!(ret.len(), HEADER_LEN + 2 * ISO_DESCRIPTOR_LEN);
        assert_eq!(be32(&ret, 24), 380);
        assert_eq!(be32(&ret, HEADER_LEN + ISO_DESCRIPTOR_LEN + 8), 188);
    }

    #[tokio::test]
    async fn unlink_and_eof() {
        let bytes = cmd_unlink(9, 4);
        assert_eq!(bytes.len(), HEADER_LEN);
        assert_eq!(
            read_command(&mut &bytes[..]).await.unwrap(),
            Some(Command::Unlink {
                seqnum: 9,
                unlink_seqnum: 4
            })
        );
        assert_eq!(read_command(&mut &[][..]).await.unwrap(), None);
        assert_eq!(ret_unlink(9, STATUS_UNLINKED).len(), HEADER_LEN);
    }
}
