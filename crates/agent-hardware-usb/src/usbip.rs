//! The USB/IP wire format after attachment (Linux `Documentation/usb/usbip_protocol.rst`).
//!
//! Every message starts with a 48-byte big-endian header: a 20-byte basic header
//! (command, seqnum, devid, direction, ep) and a 28-byte command-specific part. The
//! `OP_REQ_DEVLIST`/`OP_REQ_IMPORT` handshake that precedes this on a network connection is
//! not needed when the device is attached through vhci's sysfs `attach` file, and is not here.

use tokio::io::{AsyncRead, AsyncReadExt};

pub const CMD_SUBMIT: u32 = 0x0001;
pub const CMD_UNLINK: u32 = 0x0002;
pub const RET_SUBMIT: u32 = 0x0003;
pub const RET_UNLINK: u32 = 0x0004;

pub const HEADER_LEN: usize = 48;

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
            // Isochronous packet descriptors follow the payload. No device here uses
            // isochronous endpoints yet; consume them so the stream stays in step.
            if number_of_packets > 0 && number_of_packets != -1 {
                if number_of_packets > MAX_ISO_PACKETS {
                    return Err(bad(format!("{number_of_packets} iso packets")));
                }
                let mut skip = vec![0u8; number_of_packets as usize * 16];
                r.read_exact(&mut skip).await?;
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
            })))
        }
        CMD_UNLINK => Ok(Some(Command::Unlink { seqnum, unlink_seqnum: be32(&h, 20) })),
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
    let actual = if submit.dir_in { data.len() } else if status == 0 { submit.transfer_buffer_length as usize } else { 0 };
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

/// `RET_UNLINK`: `status` is [`STATUS_UNLINKED`] if the URB was still pending, else 0.
pub fn ret_unlink(seqnum: u32, status: i32) -> Vec<u8> {
    let mut m = header(RET_UNLINK, seqnum);
    m.extend_from_slice(&status.to_be_bytes());
    m.extend_from_slice(&[0u8; 24]);
    m
}

/// Encode a `CMD_SUBMIT` — what the host side sends. Used by tests and by host-side tooling.
pub fn cmd_submit(seqnum: u32, dir_in: bool, ep: u32, length: u32, setup: [u8; 8], data: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(HEADER_LEN + data.len());
    for v in [CMD_SUBMIT, seqnum, 0x0001_0002, dir_in as u32, ep, 0, length, 0, 0, 0] {
        m.extend_from_slice(&v.to_be_bytes());
    }
    m.extend_from_slice(&setup);
    if !dir_in {
        m.extend_from_slice(data);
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
        let Command::Submit(s) = cmd else { panic!("not a submit") };
        assert_eq!((s.seqnum, s.dir_in, s.ep, s.setup, s.data.clone()), (7, false, 0, setup, vec![0x02]));
        let ret = ret_submit(&s, 0, &[]);
        assert_eq!(ret.len(), HEADER_LEN);
        assert_eq!(be32(&ret, 0), RET_SUBMIT);
        assert_eq!(be32(&ret, 24), 1, "OUT transfer reports its full length as done");
    }

    #[tokio::test]
    async fn unlink_and_eof() {
        let bytes = cmd_unlink(9, 4);
        assert_eq!(bytes.len(), HEADER_LEN);
        assert_eq!(read_command(&mut &bytes[..]).await.unwrap(), Some(Command::Unlink { seqnum: 9, unlink_seqnum: 4 }));
        assert_eq!(read_command(&mut &[][..]).await.unwrap(), None);
        assert_eq!(ret_unlink(9, STATUS_UNLINKED).len(), HEADER_LEN);
    }
}
