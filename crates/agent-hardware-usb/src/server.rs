//! Drives one attached USB device over a USB/IP stream, whatever its class.

use crate::descriptors::{self, Identity};
use crate::usbip::{self, Command, Submit};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, Notify};
use tokio::time::Instant;

/// How far an isochronous endpoint's clock may fall behind real time before it restarts from
/// now. A host keeps several transfers queued, so the clock normally runs ahead; if the queue
/// ran dry for longer than this, the frames in between are lost, as on a real bus.
const ISO_SLACK: Duration = Duration::from_millis(20);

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

    /// Take back what `poll_in` gave for a transfer the host then discarded: it unlinked the
    /// transfer before our answer reached it. Send it first again, as hardware does with data
    /// the host never acknowledged. Every device whose IN data the host must see whole
    /// implements it; a camera need not, since the next frame replaces a spoiled one.
    fn unpoll_in(&self, _ep: u32, _data: Vec<u8>) {}

    /// Whether `ep` is one of this device's IN endpoints.
    fn has_in(&self, ep: u32) -> bool;

    /// Signalled whenever [`Function::poll_in`] may now return data.
    fn ready(&self) -> &Notify;

    /// Whether `ep` is one of this device's bulk or interrupt OUT endpoints.
    fn has_out(&self, _ep: u32) -> bool {
        false
    }

    /// Take the data of one OUT transfer on `ep`. `false` stalls the endpoint.
    fn bulk_out(&self, _ep: u32, _data: &[u8]) -> bool {
        false
    }

    /// For devices with their own clock (a camera's frame rate): how often to call
    /// [`Function::tick`].
    fn tick_interval(&self) -> Option<Duration> {
        None
    }

    fn tick(&self) {}

    /// Whether `ep` is one of this device's isochronous IN endpoints.
    fn has_iso_in(&self, _ep: u32) -> bool {
        false
    }

    /// The data of one isochronous IN transfer on `ep`, one entry per packet, each at most
    /// the length the host asked for. Called when the transfer's time is up (see [`serve`]).
    fn iso_in(&self, _ep: u32, _lengths: &[u32]) -> Vec<Vec<u8>> {
        Vec::new()
    }

    /// Whether `ep` is one of this device's isochronous OUT endpoints.
    fn has_iso_out(&self, _ep: u32) -> bool {
        false
    }

    /// The packets of one isochronous OUT transfer on `ep`, delivered when the transfer's time
    /// is up, as a device consumes them one frame at a time.
    fn iso_out(&self, _ep: u32, _packets: &[&[u8]]) {}

    /// How long one isochronous packet lasts: a 1 ms frame at full speed.
    fn iso_packet_time(&self) -> Duration {
        Duration::from_millis(1)
    }
}

/// Requests every device answers the same way, from its descriptors. Returns `None` for
/// anything class-specific, which the function handles itself.
pub fn standard(
    setup: Setup,
    identity: &Identity,
    device: &[u8],
    configuration: &[u8],
) -> Option<ControlReply> {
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
                descriptors::DT_CONFIGURATION if index == 0 => {
                    ControlReply::Data(configuration.to_vec())
                }
                descriptors::DT_STRING => descriptors::string(identity, index)
                    .map(ControlReply::Data)
                    .unwrap_or(ControlReply::Stall),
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

/// How many answered IN transfers `serve` remembers: an unlink names one of the last few.
const ANSWERED_KEPT: usize = 32;

/// Serve `device` over `stream` until the host detaches or the stream fails.
///
/// IN transfers wait until the device has data; one the host unlinks meanwhile is answered
/// with `RET_UNLINK` and never completed. One the host unlinks after we answered it lost our
/// answer: vhci sends CMD_UNLINK only for a transfer it still holds, and completes it with the
/// unlink's status when our RET_SUBMIT comes, so usbhid drops the report (Linux kills an
/// interrupt IN transfer when the last reader of the device closes it). The data goes back to
/// the device to be sent again.
///
/// The host controller (vhci) does not time isochronous transfers, so this does: each
/// endpoint has a clock, and a transfer of `n` packets completes `n` packet times after the
/// one before it. The device fills an IN transfer, or takes an OUT transfer's data, at that
/// moment, so a stream runs at exactly its nominal rate however far ahead the host queues
/// transfers, in either direction.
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
    // The latest IN transfers answered with data, by seqnum, for an unlink that comes after.
    let mut answered: VecDeque<(u32, u32, Vec<u8>)> = VecDeque::new();
    let mut iso: Vec<(Instant, Submit)> = Vec::new();
    // Keyed by (IN, endpoint number): endpoint 1 IN and endpoint 1 OUT are different pipes.
    let mut clocks: BTreeMap<(bool, u32), Instant> = BTreeMap::new();
    let packet_time = device.iso_packet_time();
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
                        if answered.len() == ANSWERED_KEPT {
                            answered.pop_front();
                        }
                        answered.push_back((urb.seqnum, urb.ep, data));
                    }
                    None => {
                        blocked.push(ep);
                        i += 1;
                    }
                }
            }
            // Complete isochronous transfers whose time is up, in order.
            let now = Instant::now();
            while let Some(i) = iso.iter().enumerate().filter(|(_, (due, _))| *due <= now).min_by_key(|(_, (due, _))| *due).map(|(i, _)| i) {
                let (_, urb) = iso.remove(i);
                let msg = if urb.dir_in {
                    let lengths: Vec<u32> = urb.iso.iter().map(|p| p.length).collect();
                    usbip::ret_submit_iso(&urb, 0, &device.iso_in(urb.ep, &lengths))
                } else {
                    // The reader checked every packet lies inside the transfer buffer.
                    let packets: Vec<&[u8]> =
                        urb.iso.iter().map(|p| &urb.data[p.offset as usize..(p.offset + p.length) as usize]).collect();
                    device.iso_out(urb.ep, &packets);
                    usbip::ret_submit_iso(&urb, 0, &[])
                };
                wr.write_all(&msg).await?;
            }
            let next_iso = iso.iter().map(|(due, _)| *due).min();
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
                        } else if s.is_iso() {
                            let known = if s.dir_in { device.has_iso_in(s.ep) } else { device.has_iso_out(s.ep) };
                            if known {
                                let now = Instant::now();
                                let pipe = (s.dir_in, s.ep);
                                let start = clocks.get(&pipe).copied().filter(|t| *t + ISO_SLACK >= now).unwrap_or(now);
                                let due = start + packet_time * s.iso.len() as u32;
                                clocks.insert(pipe, due);
                                iso.push((due, s));
                            } else {
                                wr.write_all(&usbip::ret_submit_iso(&s, usbip::STATUS_STALL, &[])).await?;
                            }
                        } else if s.dir_in && device.has_in(s.ep) {
                            pending.push_back(s);
                        } else if !s.dir_in && device.has_out(s.ep) {
                            let status = if device.bulk_out(s.ep, &s.data) { 0 } else { usbip::STATUS_STALL };
                            wr.write_all(&usbip::ret_submit(&s, status, &[])).await?;
                        } else {
                            wr.write_all(&usbip::ret_submit(&s, usbip::STATUS_STALL, &[])).await?;
                        }
                    }
                    Some(Ok(Command::Unlink { seqnum, unlink_seqnum })) => {
                        let before = pending.len() + iso.len();
                        pending.retain(|u| u.seqnum != unlink_seqnum);
                        iso.retain(|(_, u)| u.seqnum != unlink_seqnum);
                        // An endpoint with nothing queued starts its clock afresh.
                        clocks.retain(|&(dir_in, ep), _| iso.iter().any(|(_, u)| (u.dir_in, u.ep) == (dir_in, ep)));
                        let status = if pending.len() + iso.len() < before { usbip::STATUS_UNLINKED } else { 0 };
                        if let Some(at) = answered.iter().position(|(seq, _, _)| *seq == unlink_seqnum) {
                            let (_, ep, data) = answered.remove(at).expect("index in range");
                            device.unpoll_in(ep, data);
                        }
                        wr.write_all(&usbip::ret_unlink(seqnum, status)).await?;
                    }
                },
                _ = device.ready().notified() => {}
                _ = tokio::time::sleep_until(next_iso.unwrap_or(now)), if next_iso.is_some() => {}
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
        timeout(Duration::from_secs(2), host.read_exact(&mut h))
            .await
            .expect("reply in time")
            .unwrap();
        let be = |at: usize| u32::from_be_bytes([h[at], h[at + 1], h[at + 2], h[at + 3]]);
        let command = be(0);
        let actual = if command == RET_SUBMIT && dir_in {
            be(24) as usize
        } else {
            0
        };
        let mut data = vec![0u8; actual];
        timeout(Duration::from_secs(2), host.read_exact(&mut data))
            .await
            .expect("payload in time")
            .unwrap();
        Reply {
            command,
            seqnum: be(4),
            status: be(20) as i32,
            data,
        }
    }

    pub async fn control_in(host: &mut DuplexStream, seq: u32, setup: [u8; 8]) -> Reply {
        let len = u16::from_le_bytes([setup[6], setup[7]]) as u32;
        host.write_all(&cmd_submit(seq, true, 0, len, setup, &[]))
            .await
            .unwrap();
        reply_dir(host, true).await
    }

    pub async fn control_out(
        host: &mut DuplexStream,
        seq: u32,
        setup: [u8; 8],
        data: &[u8],
    ) -> Reply {
        host.write_all(&cmd_submit(seq, false, 0, data.len() as u32, setup, data))
            .await
            .unwrap();
        reply_dir(host, false).await
    }

    pub fn get_descriptor(kind: u8, index: u8, recipient: u8, len: u16) -> [u8; 8] {
        let l = len.to_le_bytes();
        [0x80 | recipient, 0x06, index, kind, 0, 0, l[0], l[1]]
    }
}
