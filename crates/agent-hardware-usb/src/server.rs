//! Drives one attached USB device over a USB/IP stream, whatever its class.

use crate::descriptors::{self, Identity};
use crate::usbip::{self, Command, Submit};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, Notify};

/// A decoded SETUP packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setup {
    pub request_type: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
    pub length: u16,
}

impl Setup {
    pub fn parse(b: [u8; 8]) -> Self {
        Setup {
            request_type: b[0],
            request: b[1],
            value: u16::from_le_bytes([b[2], b[3]]),
            index: u16::from_le_bytes([b[4], b[5]]),
            length: u16::from_le_bytes([b[6], b[7]]),
        }
    }

    /// Standard (0), class (1) or vendor (2) request.
    pub fn kind(&self) -> u8 {
        (self.request_type >> 5) & 0b11
    }

    /// Device (0), interface (1) or endpoint (2).
    pub fn recipient(&self) -> u8 {
        self.request_type & 0x1F
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlReply {
    Data(Vec<u8>),
    Ack,
    Stall,
}

/// One emulated USB device, as [`serve`] sees it.
pub trait Function: Send + Sync + 'static {
    /// Answer a control transfer on endpoint 0.
    fn control(&self, setup: Setup, data: &[u8]) -> ControlReply;

    /// Data for an IN transfer of up to `max_len` bytes on endpoint `ep`, if the device has
    /// any now. `None` holds the transfer, as a device NAKs until it has something to say.
    fn poll_in(&self, ep: u32, max_len: usize) -> Option<Vec<u8>>;

    /// Whether `ep` is one of this device's IN endpoints.
    fn has_in(&self, ep: u32) -> bool;

    /// Signalled whenever [`Function::poll_in`] may now return data.
    fn ready(&self) -> &Notify;

    /// For devices with their own clock (a camera's frame rate): how often to call
    /// [`Function::tick`].
    fn tick_interval(&self) -> Option<Duration> {
        None
    }

    fn tick(&self) {}
}

/// Requests every device answers the same way, from its descriptors. Returns `None` for
/// anything class-specific, which the function handles itself.
pub fn standard(setup: Setup, identity: &Identity, device: &[u8], configuration: &[u8]) -> Option<ControlReply> {
    const GET_STATUS: u8 = 0x00;
    const CLEAR_FEATURE: u8 = 0x01;
    const SET_FEATURE: u8 = 0x03;
    const SET_ADDRESS: u8 = 0x05;
    const GET_DESCRIPTOR: u8 = 0x06;
    const GET_CONFIGURATION: u8 = 0x08;
    const SET_CONFIGURATION: u8 = 0x09;
    const GET_INTERFACE: u8 = 0x0A;
    if setup.kind() != 0 {
        return None;
    }
    Some(match setup.request {
        GET_DESCRIPTOR if setup.recipient() == 0 => {
            let [index, kind] = setup.value.to_le_bytes();
            match kind {
                descriptors::DT_DEVICE => ControlReply::Data(device.to_vec()),
                descriptors::DT_CONFIGURATION if index == 0 => ControlReply::Data(configuration.to_vec()),
                descriptors::DT_STRING => {
                    descriptors::string(identity, index).map(ControlReply::Data).unwrap_or(ControlReply::Stall)
                }
                // Device qualifier, BOS, other-speed configuration: not offered.
                _ => ControlReply::Stall,
            }
        }
        GET_STATUS => ControlReply::Data(vec![0, 0]),
        GET_CONFIGURATION => ControlReply::Data(vec![1]),
        GET_INTERFACE => ControlReply::Data(vec![0]),
        SET_CONFIGURATION | SET_ADDRESS | CLEAR_FEATURE | SET_FEATURE => ControlReply::Ack,
        _ => return None,
    })
}

/// Serve `device` over `stream` until the host detaches or the stream fails.
///
/// IN transfers wait until the device has data; one the host unlinks meanwhile is answered
/// with `RET_UNLINK` and never completed.
pub async fn serve<S, F>(stream: S, device: Arc<F>) -> std::io::Result<()>
where
    S: AsyncRead + AsyncWrite + Send + 'static,
    F: Function + ?Sized,
{
    let (mut rd, mut wr) = tokio::io::split(stream);
    let (tx, mut rx) = mpsc::channel::<std::io::Result<Command>>(64);
    let reader = tokio::spawn(async move {
        loop {
            let item = match usbip::read_command(&mut rd).await {
                Ok(Some(cmd)) => Ok(cmd),
                Ok(None) => break,
                Err(e) => Err(e),
            };
            let failed = item.is_err();
            if tx.send(item).await.is_err() || failed {
                break;
            }
        }
    });

    let mut ticker = device.tick_interval().map(|period| {
        let mut t = tokio::time::interval(period);
        t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        t
    });
    let mut pending: VecDeque<Submit> = VecDeque::new();
    let result = async {
        loop {
            // Complete what can be completed, oldest first, keeping each endpoint in order.
            let mut blocked: Vec<u32> = Vec::new();
            let mut i = 0;
            while i < pending.len() {
                let ep = pending[i].ep;
                if blocked.contains(&ep) {
                    i += 1;
                    continue;
                }
                match device.poll_in(ep, pending[i].transfer_buffer_length as usize) {
                    Some(data) => {
                        let urb = pending.remove(i).expect("index in range");
                        wr.write_all(&usbip::ret_submit(&urb, 0, &data)).await?;
                    }
                    None => {
                        blocked.push(ep);
                        i += 1;
                    }
                }
            }
            tokio::select! {
                cmd = rx.recv() => match cmd {
                    None => return Ok(()),
                    Some(Err(e)) => return Err(e),
                    Some(Ok(Command::Submit(s))) => {
                        if s.ep == 0 {
                            let msg = match device.control(Setup::parse(s.setup), &s.data) {
                                ControlReply::Data(mut d) => {
                                    d.truncate(s.transfer_buffer_length as usize);
                                    usbip::ret_submit(&s, 0, &d)
                                }
                                ControlReply::Ack => usbip::ret_submit(&s, 0, &[]),
                                ControlReply::Stall => usbip::ret_submit(&s, usbip::STATUS_STALL, &[]),
                            };
                            wr.write_all(&msg).await?;
                        } else if s.dir_in && device.has_in(s.ep) {
                            pending.push_back(s);
                        } else {
                            wr.write_all(&usbip::ret_submit(&s, usbip::STATUS_STALL, &[])).await?;
                        }
                    }
                    Some(Ok(Command::Unlink { seqnum, unlink_seqnum })) => {
                        let before = pending.len();
                        pending.retain(|u| u.seqnum != unlink_seqnum);
                        let status = if pending.len() < before { usbip::STATUS_UNLINKED } else { 0 };
                        wr.write_all(&usbip::ret_unlink(seqnum, status)).await?;
                    }
                },
                _ = device.ready().notified() => {}
                _ = async { ticker.as_mut().expect("guarded").tick().await }, if ticker.is_some() => device.tick(),
            }
        }
    }
    .await;
    reader.abort();
    result
}

#[cfg(test)]
pub(crate) mod testing {
    //! A minimal USB/IP host for tests.
    use crate::usbip::{cmd_submit, HEADER_LEN, RET_SUBMIT};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
    use tokio::time::{timeout, Duration};

    pub struct Reply {
        pub command: u32,
        pub seqnum: u32,
        pub status: i32,
        pub data: Vec<u8>,
    }

    /// Read one reply as vhci does: a payload follows only for IN transfers.
    pub async fn reply_dir(host: &mut DuplexStream, dir_in: bool) -> Reply {
        let mut h = [0u8; HEADER_LEN];
        timeout(Duration::from_secs(2), host.read_exact(&mut h)).await.expect("reply in time").unwrap();
        let be = |at: usize| u32::from_be_bytes([h[at], h[at + 1], h[at + 2], h[at + 3]]);
        let command = be(0);
        let actual = if command == RET_SUBMIT && dir_in { be(24) as usize } else { 0 };
        let mut data = vec![0u8; actual];
        timeout(Duration::from_secs(2), host.read_exact(&mut data)).await.expect("payload in time").unwrap();
        Reply { command, seqnum: be(4), status: be(20) as i32, data }
    }

    pub async fn control_in(host: &mut DuplexStream, seq: u32, setup: [u8; 8]) -> Reply {
        let len = u16::from_le_bytes([setup[6], setup[7]]) as u32;
        host.write_all(&cmd_submit(seq, true, 0, len, setup, &[])).await.unwrap();
        reply_dir(host, true).await
    }

    pub async fn control_out(host: &mut DuplexStream, seq: u32, setup: [u8; 8], data: &[u8]) -> Reply {
        host.write_all(&cmd_submit(seq, false, 0, data.len() as u32, setup, data)).await.unwrap();
        reply_dir(host, false).await
    }

    pub fn get_descriptor(kind: u8, index: u8, recipient: u8, len: u16) -> [u8; 8] {
        let l = len.to_le_bytes();
        [0x80 | recipient, 0x06, index, kind, 0, 0, l[0], l[1]]
    }
}
