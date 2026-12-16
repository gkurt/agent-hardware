//! L2CAP on an LE link (Core 5.4, Vol 3 Part A): the fixed channels a peripheral answers on.
//! ATT goes to its GATT server and SMP to its Security Manager. It opens no channels of its
//! own, so a signaling request gets Command Reject.

use super::att::Database;
use super::smp::{Addresses, Smp};

/// Fixed LE channels (Vol 3 Part A §2.1).
pub const ATT: u16 = 0x0004;
const SIGNALING: u16 = 0x0005;
pub const SMP: u16 = 0x0006;

// LE signaling codes (Vol 3 Part A §4): the requests a peripheral may be sent.
const COMMAND_REJECT: u8 = 0x01;
const DISCONNECTION_REQUEST: u8 = 0x06;
const CONNECTION_PARAMETER_UPDATE_REQUEST: u8 = 0x12;
const CREDIT_BASED_CONNECTION_REQUEST: u8 = 0x14;
const ENHANCED_CONNECTION_REQUEST: u8 = 0x17;
const RECONFIGURE_REQUEST: u8 = 0x19;

/// A basic-mode frame: length, channel, payload (Vol 3 Part A §3.1).
pub fn frame(cid: u16, payload: &[u8]) -> Vec<u8> {
    let mut f = (payload.len() as u16).to_le_bytes().to_vec();
    f.extend_from_slice(&cid.to_le_bytes());
    f.extend_from_slice(payload);
    f
}

/// One whole frame's payload from the host on channel `cid`: what goes back, on which
/// channels. `mtu` is the link's ATT_MTU.
pub fn receive(
    cid: u16,
    payload: &[u8],
    gatt: &mut Database,
    smp: &mut Smp,
    mtu: &mut u16,
    addresses: Addresses,
) -> Vec<(u16, Vec<u8>)> {
    match cid {
        ATT => gatt
            .request(payload, mtu)
            .map(|r| (ATT, r))
            .into_iter()
            .collect(),
        SMP => smp
            .receive(payload, addresses)
            .into_iter()
            .map(|pdu| (SMP, pdu))
            .collect(),
        SIGNALING => {
            let [code, identifier, ..] = *payload else {
                return Vec::new();
            };
            let request = matches!(
                code,
                DISCONNECTION_REQUEST
                    | CONNECTION_PARAMETER_UPDATE_REQUEST
                    | CREDIT_BASED_CONNECTION_REQUEST
                    | ENHANCED_CONNECTION_REQUEST
                    | RECONFIGURE_REQUEST
            );
            // Command Reject, "Command not understood" (§4.1).
            request
                .then(|| (SIGNALING, vec![COMMAND_REJECT, identifier, 2, 0, 0, 0]))
                .into_iter()
                .collect()
        }
        // Responses, and anything on a channel no one opened, are dropped (§2.1).
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GattSpec;

    fn ask(cid: u16, payload: &[u8]) -> Vec<(u16, Vec<u8>)> {
        let mut gatt = Database::new(&GattSpec::preset("battery").unwrap(), "b");
        let mut smp = Smp::new(Default::default());
        let addresses = Addresses {
            initiator: [0; 7],
            responder: [0; 7],
        };
        receive(cid, payload, &mut gatt, &mut smp, &mut 23, addresses)
    }

    #[test]
    fn pairing_goes_to_the_security_manager() {
        // A Pairing Request gets a Pairing Response.
        assert_eq!(ask(SMP, &[0x01, 3, 0, 1, 16, 0, 0])[0].1[0], 0x02);
    }

    #[test]
    fn signaling_requests_are_rejected_and_responses_dropped() {
        assert_eq!(
            ask(
                SIGNALING,
                &[
                    CREDIT_BASED_CONNECTION_REQUEST,
                    7,
                    10,
                    0,
                    0x80,
                    0,
                    0x40,
                    0,
                    0xF7,
                    0,
                    0x17,
                    0,
                    1,
                    0
                ]
            ),
            [(SIGNALING, vec![COMMAND_REJECT, 7, 2, 0, 0, 0])]
        );
        assert!(ask(SIGNALING, &[0x13, 1, 2, 0, 0, 0]).is_empty());
    }

    #[test]
    fn a_frame_carries_its_length_and_channel() {
        assert_eq!(frame(ATT, &[0x13]), [1, 0, 4, 0, 0x13]);
    }
}
