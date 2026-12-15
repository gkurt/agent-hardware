//! L2CAP on an LE link (Core 5.4, Vol 3 Part A): the fixed channels a peripheral answers on.
//! ATT goes to its GATT server. The peripheral does not pair, so SMP's Pairing Request gets
//! Pairing Failed, and it opens no channels of its own, so a signaling request gets Command
//! Reject.

use super::att::Database;

/// Fixed LE channels (Vol 3 Part A §2.1).
pub const ATT: u16 = 0x0004;
const SIGNALING: u16 = 0x0005;
const SMP: u16 = 0x0006;

// LE signaling codes (Vol 3 Part A §4): the requests a peripheral may be sent.
const COMMAND_REJECT: u8 = 0x01;
const DISCONNECTION_REQUEST: u8 = 0x06;
const CONNECTION_PARAMETER_UPDATE_REQUEST: u8 = 0x12;
const CREDIT_BASED_CONNECTION_REQUEST: u8 = 0x14;
const ENHANCED_CONNECTION_REQUEST: u8 = 0x17;
const RECONFIGURE_REQUEST: u8 = 0x19;

// SMP (Vol 3 Part H §3.5).
const PAIRING_REQUEST: u8 = 0x01;
const PAIRING_FAILED: u8 = 0x05;
const PAIRING_NOT_SUPPORTED: u8 = 0x05;

/// A basic-mode frame: length, channel, payload (Vol 3 Part A §3.1).
pub fn frame(cid: u16, payload: &[u8]) -> Vec<u8> {
    let mut f = (payload.len() as u16).to_le_bytes().to_vec();
    f.extend_from_slice(&cid.to_le_bytes());
    f.extend_from_slice(payload);
    f
}

/// One whole frame's payload from the host on channel `cid`: what goes back, and on which
/// channel, if anything does. `mtu` is the link's ATT_MTU.
pub fn receive(cid: u16, payload: &[u8], gatt: &mut Database, mtu: &mut u16) -> Option<(u16, Vec<u8>)> {
    match cid {
        ATT => gatt.request(payload, mtu).map(|r| (ATT, r)),
        SMP if payload.first() == Some(&PAIRING_REQUEST) => Some((SMP, vec![PAIRING_FAILED, PAIRING_NOT_SUPPORTED])),
        SIGNALING => {
            let [code, identifier, ..] = *payload else { return None };
            let request = matches!(
                code,
                DISCONNECTION_REQUEST | CONNECTION_PARAMETER_UPDATE_REQUEST | CREDIT_BASED_CONNECTION_REQUEST | ENHANCED_CONNECTION_REQUEST | RECONFIGURE_REQUEST
            );
            // Command Reject, "Command not understood" (§4.1).
            request.then(|| (SIGNALING, vec![COMMAND_REJECT, identifier, 2, 0, 0, 0]))
        }
        // Responses, and anything on a channel no one opened, are dropped (§2.1).
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GattSpec;

    fn gatt() -> Database {
        Database::new(&GattSpec::preset("battery").unwrap(), "b")
    }

    #[test]
    fn pairing_is_refused() {
        let mut mtu = 23;
        assert_eq!(receive(SMP, &[PAIRING_REQUEST, 3, 0, 1, 16, 0, 0], &mut gatt(), &mut mtu), Some((SMP, vec![PAIRING_FAILED, PAIRING_NOT_SUPPORTED])));
    }

    #[test]
    fn signaling_requests_are_rejected_and_responses_dropped() {
        let mut mtu = 23;
        assert_eq!(receive(SIGNALING, &[CREDIT_BASED_CONNECTION_REQUEST, 7, 10, 0, 0x80, 0, 0x40, 0, 0xF7, 0, 0x17, 0, 1, 0], &mut gatt(), &mut mtu), Some((SIGNALING, vec![COMMAND_REJECT, 7, 2, 0, 0, 0])));
        assert_eq!(receive(SIGNALING, &[0x13, 1, 2, 0, 0, 0], &mut gatt(), &mut mtu), None);
    }

    #[test]
    fn a_frame_carries_its_length_and_channel() {
        assert_eq!(frame(ATT, &[0x13]), [1, 0, 4, 0, 0x13]);
    }
}
