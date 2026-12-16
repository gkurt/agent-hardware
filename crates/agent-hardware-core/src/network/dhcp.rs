//! DHCPv4 (RFC 2131, options RFC 2132): the messages a client sends, read, and the server's
//! answers, built. The far side is the only server on its link, so it answers every
//! DISCOVER and every REQUEST naming it, and NAKs a REQUEST for an address it did not lease.

use std::net::Ipv4Addr;

pub const SERVER_PORT: u16 = 67;
pub const CLIENT_PORT: u16 = 68;

/// The options' magic cookie (RFC 2131 §3).
const COOKIE: [u8; 4] = [99, 130, 83, 99];

pub const DISCOVER: u8 = 1;
pub const OFFER: u8 = 2;
pub const REQUEST: u8 = 3;
pub const DECLINE: u8 = 4;
pub const ACK: u8 = 5;
pub const NAK: u8 = 6;
pub const RELEASE: u8 = 7;
pub const INFORM: u8 = 8;

const OPT_PAD: u8 = 0;
const OPT_SUBNET_MASK: u8 = 1;
const OPT_ROUTER: u8 = 3;
const OPT_DNS: u8 = 6;
const OPT_HOST_NAME: u8 = 12;
const OPT_DOMAIN_NAME: u8 = 15;
const OPT_BROADCAST: u8 = 28;
const OPT_VENDOR_SPECIFIC: u8 = 43;
const OPT_REQUESTED_IP: u8 = 50;
const OPT_LEASE_TIME: u8 = 51;
const OPT_MESSAGE_TYPE: u8 = 53;
const OPT_SERVER_ID: u8 = 54;
const OPT_PARAMETERS: u8 = 55;
const OPT_RENEWAL: u8 = 58;
const OPT_REBINDING: u8 = 59;
const OPT_VENDOR_CLASS: u8 = 60;
const OPT_CLIENT_ID: u8 = 61;
const OPT_CAPTIVE_PORTAL: u8 = 114;
const OPT_DOMAIN_SEARCH: u8 = 119;
const OPT_END: u8 = 255;

/// The broadcast flag: the client cannot take a unicast reply before it has an address.
const FLAG_BROADCAST: u16 = 0x8000;

/// A client's message, as far as the server needs it.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub kind: u8,
    pub xid: u32,
    pub flags: u16,
    pub ciaddr: Ipv4Addr,
    pub chaddr: [u8; 6],
    pub requested: Option<Ipv4Addr>,
    pub server_id: Option<Ipv4Addr>,
    pub host_name: Option<String>,
    pub vendor_class: Option<String>,
    pub client_id: Option<Vec<u8>>,
    pub parameters: Vec<u8>,
}

impl Message {
    pub fn wants_broadcast(&self) -> bool {
        self.flags & FLAG_BROADCAST != 0
    }
}

pub fn parse(data: &[u8]) -> Option<Message> {
    // A BOOTREQUEST over Ethernet: op 1, htype 1, hlen 6 (RFC 2131 table 1).
    if data.len() < 240 || data[0] != 1 || data[1] != 1 || data[2] != 6 || data[236..240] != COOKIE
    {
        return None;
    }
    let mut m = Message {
        kind: 0,
        xid: u32::from_be_bytes(data[4..8].try_into().ok()?),
        flags: u16::from_be_bytes([data[10], data[11]]),
        ciaddr: Ipv4Addr::new(data[12], data[13], data[14], data[15]),
        chaddr: data[28..34].try_into().ok()?,
        requested: None,
        server_id: None,
        host_name: None,
        vendor_class: None,
        client_id: None,
        parameters: Vec::new(),
    };
    let text = |v: &[u8]| {
        String::from_utf8_lossy(v)
            .trim_end_matches('\0')
            .to_string()
    };
    let address = |v: &[u8]| <[u8; 4]>::try_from(v).ok().map(Ipv4Addr::from);
    let mut at = 240;
    while at < data.len() {
        let code = data[at];
        if code == OPT_END {
            break;
        }
        if code == OPT_PAD {
            at += 1;
            continue;
        }
        let len = *data.get(at + 1)? as usize;
        let value = data.get(at + 2..at + 2 + len)?;
        match code {
            OPT_MESSAGE_TYPE => m.kind = *value.first()?,
            OPT_REQUESTED_IP => m.requested = address(value),
            OPT_SERVER_ID => m.server_id = address(value),
            OPT_HOST_NAME => m.host_name = Some(text(value)),
            OPT_VENDOR_CLASS => m.vendor_class = Some(text(value)),
            OPT_CLIENT_ID => m.client_id = Some(value.to_vec()),
            OPT_PARAMETERS => m.parameters = value.to_vec(),
            _ => {}
        }
        at += 2 + len;
    }
    (m.kind != 0).then_some(m)
}

/// What a reply offers besides the address: what `--route` lets the host have.
pub struct Offer<'a> {
    pub server: Ipv4Addr,
    pub mask: Ipv4Addr,
    pub broadcast: Ipv4Addr,
    pub router: Option<Ipv4Addr>,
    pub dns: Option<Ipv4Addr>,
    pub domain: Option<&'a str>,
    /// A captive portal's API URI (RFC 8910 §2.1).
    pub captive_portal: Option<&'a str>,
    /// Say the network is metered.
    pub metered: bool,
    pub lease_secs: u32,
}

/// The server's reply of type `kind` to `request`, giving `yiaddr` (unspecified for an INFORM's
/// ACK and a NAK).
pub fn reply(request: &Message, kind: u8, yiaddr: Ipv4Addr, offer: &Offer<'_>) -> Vec<u8> {
    let mut d = vec![0u8; 240];
    d[0] = 2; // BOOTREPLY
    d[1] = 1;
    d[2] = 6;
    d[4..8].copy_from_slice(&request.xid.to_be_bytes());
    d[10..12].copy_from_slice(&request.flags.to_be_bytes());
    if kind == ACK && request.kind == INFORM {
        d[12..16].copy_from_slice(&request.ciaddr.octets());
    }
    d[16..20].copy_from_slice(&yiaddr.octets());
    d[20..24].copy_from_slice(&offer.server.octets());
    d[28..34].copy_from_slice(&request.chaddr);
    d[236..240].copy_from_slice(&COOKIE);
    let mut option = |code: u8, value: &[u8]| {
        d.push(code);
        d.push(value.len() as u8);
        d.extend_from_slice(value);
    };
    option(OPT_MESSAGE_TYPE, &[kind]);
    option(OPT_SERVER_ID, &offer.server.octets());
    if kind != NAK {
        // An INFORM's client keeps its own address, so it gets no lease (RFC 2131 §4.3.5).
        if request.kind != INFORM {
            option(OPT_LEASE_TIME, &offer.lease_secs.to_be_bytes());
            option(OPT_RENEWAL, &(offer.lease_secs / 2).to_be_bytes());
            option(OPT_REBINDING, &(offer.lease_secs / 8 * 7).to_be_bytes());
        }
        option(OPT_SUBNET_MASK, &offer.mask.octets());
        option(OPT_BROADCAST, &offer.broadcast.octets());
        if let Some(router) = offer.router {
            option(OPT_ROUTER, &router.octets());
        }
        if let Some(dns) = offer.dns {
            option(OPT_DNS, &dns.octets());
        }
        if let Some(domain) = offer.domain {
            option(OPT_DOMAIN_NAME, domain.as_bytes());
            // Domain search (RFC 3397) is a list of names in DNS form.
            option(OPT_DOMAIN_SEARCH, &super::dns::encode_name(domain));
        }
        if let Some(uri) = offer.captive_portal {
            option(OPT_CAPTIVE_PORTAL, uri.as_bytes());
        }
        if offer.metered {
            // Vendor-specific information (RFC 2132 §8.4) holding this text is how Android's
            // hotspot says it is metered, and NetworkManager reads it so (its internal DHCP
            // client asks for option 43 to see it).
            option(OPT_VENDOR_SPECIFIC, b"ANDROID_METERED");
        }
    }
    d.push(OPT_END);
    d
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A DISCOVER as dhcpcd sends it: broadcast flag clear, a host name, a vendor class and a
    /// parameter list.
    pub(crate) fn discover(mac: [u8; 6]) -> Vec<u8> {
        let mut d = vec![0u8; 240];
        d[0] = 1;
        d[1] = 1;
        d[2] = 6;
        d[4..8].copy_from_slice(&0x1234_5678u32.to_be_bytes());
        d[28..34].copy_from_slice(&mac);
        d[236..240].copy_from_slice(&COOKIE);
        d.extend_from_slice(&[OPT_MESSAGE_TYPE, 1, DISCOVER]);
        d.extend_from_slice(&[OPT_HOST_NAME, 4, b'b', b'o', b'x', b'1']);
        d.extend_from_slice(&[OPT_VENDOR_CLASS, 6, b'd', b'h', b'c', b'p', b'c', b'd']);
        d.extend_from_slice(&[OPT_PARAMETERS, 3, 1, 3, 6]);
        d.push(OPT_END);
        d
    }

    #[test]
    fn reads_a_discover() {
        let m = parse(&discover([2, 0x41, 0x48, 1, 2, 3])).unwrap();
        assert_eq!(m.kind, DISCOVER);
        assert_eq!(m.host_name.as_deref(), Some("box1"));
        assert_eq!(m.vendor_class.as_deref(), Some("dhcpcd"));
        assert_eq!(m.parameters, [1, 3, 6]);
        assert!(!m.wants_broadcast());
    }

    // A link-only offer has no router and no DNS server, so the host keeps its own.
    #[test]
    fn a_link_offer_has_no_router() {
        let m = parse(&discover([2, 0x41, 0x48, 1, 2, 3])).unwrap();
        let offer = Offer {
            server: Ipv4Addr::new(198, 18, 0, 1),
            mask: Ipv4Addr::new(255, 255, 255, 0),
            broadcast: Ipv4Addr::new(198, 18, 0, 255),
            router: None,
            dns: None,
            domain: None,
            captive_portal: None,
            metered: false,
            lease_secs: 3600,
        };
        let r = reply(&m, OFFER, Ipv4Addr::new(198, 18, 0, 100), &offer);
        assert_eq!(&r[16..20], &[198, 18, 0, 100]);
        let options = &r[240..];
        let codes: Vec<u8> = {
            let mut codes = Vec::new();
            let mut at = 0;
            while options[at] != OPT_END {
                codes.push(options[at]);
                at += 2 + options[at + 1] as usize;
            }
            codes
        };
        assert!(codes.contains(&OPT_SUBNET_MASK));
        assert!(!codes.contains(&OPT_ROUTER));
        assert!(!codes.contains(&OPT_DNS));
    }
}
