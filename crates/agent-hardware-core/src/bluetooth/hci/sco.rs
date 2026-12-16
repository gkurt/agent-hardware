//! Synchronous (SCO and eSCO) connections: the voice links of a call (Core 5.4, Vol 4 Part E
//! §7.1.26, §7.7.35). The host sets one up over an ACL link to earbuds, and voice then flows
//! both ways as SCO data packets (§5.4.3).
//!
//! The voice setting the host writes is CVSD over the air with 16-bit linear samples at the
//! host (0x0060, which Linux and Windows write): the controller would transcode CVSD on the
//! air, and since it is both ends there is no air, so the samples go to the earbuds as they
//! are: 8 kHz, 16-bit, little-endian.

use super::*;

/// eSCO, the link Setup Synchronous Connection makes when the host allows eSCO packet types
/// (§7.7.35).
const LINK_ESCO: u8 = 0x02;
/// EV3's timing: a packet every 6 slots in a window of 2, of up to 30 octets, which carries
/// 64 kbit/s of CVSD (Vol 2 Part B §6.7.5).
const TX_INTERVAL: u8 = 6;
const RETRANSMISSION_WINDOW: u8 = 2;
const PACKET_LENGTH: u16 = 30;
/// CVSD air coding (§7.7.35).
const AIR_CVSD: u8 = 0x02;
/// The voice data in one SCO packet to the host: 24 samples, 3 ms. With its 3-octet header it
/// is 51 octets, three 17-octet frames of the USB alternate setting a host picks for one
/// 16-bit voice link (Vol 4 Part B §2.1.1).
const SAMPLES_PER_PACKET: usize = 24;
/// 8 kHz voice: samples in a millisecond.
const SAMPLES_PER_MS: usize = 8;
/// HCI's 'Connection Rejected due to Limited Resources', for a device with no voice
/// or no Service Level Connection.
const LIMITED_RESOURCES: u8 = 0x0D;

/// A voice link on an ACL link.
#[derive(Debug)]
pub(super) struct Sco {
    pub(super) handle: u16,
    /// Microphone samples not yet sent: less than a packet's worth.
    pending: Vec<i16>,
}

impl HciController {
    /// Setup Synchronous Connection (§7.1.26): the host's call audio to earbuds. Earbuds take
    /// it at once if they have a Service Level Connection, as a hands-free unit does.
    pub(super) fn setup_sco(&mut self, p: &[u8]) -> Reply {
        let Some(i) = self.classic_link(p) else {
            return Reply::Status(UNKNOWN_CONNECTION);
        };
        if self.classic_links[i].sco.is_some() {
            return Reply::Status(CONNECTION_ALREADY_EXISTS);
        }
        let address = self.classic_links[i].address;
        let accepted = self.peer(i).is_some_and(|d| d.sco_open());
        let mut e = vec![if accepted { SUCCESS } else { LIMITED_RESOURCES }];
        let handle = if accepted { self.new_handle() } else { 0 };
        e.extend(handle.to_le_bytes());
        e.extend(reversed(address));
        e.extend([LINK_ESCO, TX_INTERVAL, RETRANSMISSION_WINDOW]);
        e.extend(PACKET_LENGTH.to_le_bytes());
        e.extend(PACKET_LENGTH.to_le_bytes());
        e.push(AIR_CVSD);
        if accepted {
            self.classic_links[i].sco = Some(Sco {
                handle,
                pending: Vec::new(),
            });
        }
        self.event(EV_SYNCHRONOUS_CONNECTION_COMPLETE, &e);
        Reply::Status(SUCCESS)
    }

    /// The ACL link whose voice link has this handle.
    pub(super) fn sco_link(&self, p: &[u8]) -> Option<usize> {
        let handle = u16::from_le_bytes([p[0], p[1]]);
        self.classic_links
            .iter()
            .position(|l| l.sco.as_ref().is_some_and(|s| s.handle == handle))
    }

    /// End link `index`'s voice link, with `reason`.
    pub(super) fn sco_disconnect(&mut self, index: usize, reason: u8) {
        let Some(sco) = self.classic_links[index].sco.take() else {
            return;
        };
        if let Some(d) = self.peer(index) {
            d.sco_closed();
        }
        let mut e = vec![SUCCESS];
        e.extend(sco.handle.to_le_bytes());
        e.push(reason);
        self.event(EV_DISCONNECTION_COMPLETE, &e);
    }

    /// `ms` milliseconds of each voice link's microphone: the SCO packets for the host, whole
    /// packets only.
    pub fn sco_take(&mut self, ms: usize) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        for i in 0..self.classic_links.len() {
            if self.classic_links[i].sco.is_none() {
                continue;
            }
            let samples = self
                .peer(i)
                .map(|d| d.voice_in(ms * SAMPLES_PER_MS))
                .unwrap_or_default();
            let Some(sco) = self.classic_links[i].sco.as_mut() else {
                continue;
            };
            sco.pending.extend(samples);
            while sco.pending.len() >= SAMPLES_PER_PACKET {
                let mut packet = sco.handle.to_le_bytes().to_vec();
                packet.push((SAMPLES_PER_PACKET * 2) as u8);
                packet.extend(
                    sco.pending
                        .drain(..SAMPLES_PER_PACKET)
                        .flat_map(i16::to_le_bytes),
                );
                out.push(packet);
            }
        }
        out
    }

    /// One SCO data packet from the host (§5.4.3): its samples go to the earbuds' speaker.
    pub fn sco(&mut self, packet: &[u8]) {
        let Some(&[h0, h1, len]) = packet.first_chunk::<3>() else {
            return;
        };
        let Some(data) = packet.get(3..3 + usize::from(len)) else {
            return;
        };
        let Some(i) = self.sco_link(&[h0, h1 & 0x0F]) else {
            return;
        };
        let samples: Vec<i16> = data
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        if let Some(d) = self.peer(i) {
            d.voice_out(&samples);
        }
    }
}
