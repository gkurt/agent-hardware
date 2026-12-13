//! What Windows made of a network adapter, and the routes it has: IP Helper's adapter list and
//! IPv4 route table.

use agent_hardware_core::{Mac, Subnet};
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetAdaptersAddresses, GetBestInterfaceEx, GetIpForwardTable2, GAA_FLAG_INCLUDE_GATEWAYS, IP_ADAPTER_ADDRESSES_LH, MIB_IPFORWARD_TABLE2,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6};

/// An address from a `SOCKADDR` IP Helper hands out.
///
/// # Safety
/// `sa` is null or points at a SOCKADDR_IN or SOCKADDR_IN6, as its family says.
unsafe fn ip(sa: *const SOCKADDR) -> Option<IpAddr> {
    let family = sa.as_ref()?.sa_family;
    if family == AF_INET {
        let v4 = &*(sa as *const SOCKADDR_IN);
        Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(v4.sin_addr.S_un.S_addr))))
    } else if family == AF_INET6 {
        let v6 = &*(sa as *const SOCKADDR_IN6);
        Some(IpAddr::V6(Ipv6Addr::from(v6.sin6_addr.u.Byte)))
    } else {
        None
    }
}

/// The adapter with this MAC address, as `Get-NetAdapter` and `Get-NetIPAddress` show it.
pub fn adapter(mac: Mac) -> Option<Value> {
    // SAFETY: `describe` gets an entry of the list while its buffer is alive.
    find_adapter(|a| a.PhysicalAddressLength == 6 && a.PhysicalAddress[..6] == mac.0, |a| unsafe { describe(a) })
}

/// Where Windows sends traffic for the internet: the interface for IPv4 and for IPv6, by
/// index, the first one's alias, and its DNS servers.
pub struct WayOut {
    pub alias: String,
    pub index4: Option<u32>,
    pub index6: Option<u32>,
    pub dns_servers: Vec<IpAddr>,
}

/// Where Windows sends traffic for the internet, before an adapter takes the default route.
/// `--internet nat` pins its sockets there (IP_UNICAST_IF), and asks its DNS servers.
pub fn way_out() -> Option<WayOut> {
    // Any address on the internet will do: GetBestInterfaceEx only consults the route table.
    let best = |to: IpAddr| -> Option<u32> {
        let mut index = 0u32;
        let status = match to {
            IpAddr::V4(a) => {
                let mut sa = SOCKADDR_IN { sin_family: AF_INET, ..Default::default() };
                sa.sin_addr.S_un.S_addr = u32::from(a).to_be();
                // SAFETY: a SOCKADDR_IN that outlives the call.
                unsafe { GetBestInterfaceEx(&sa as *const _ as *const SOCKADDR, &mut index) }
            }
            IpAddr::V6(a) => {
                let mut sa = SOCKADDR_IN6 { sin6_family: AF_INET6, ..Default::default() };
                sa.sin6_addr.u.Byte = a.octets();
                // SAFETY: a SOCKADDR_IN6 that outlives the call.
                unsafe { GetBestInterfaceEx(&sa as *const _ as *const SOCKADDR, &mut index) }
            }
        };
        (status == NO_ERROR.0).then_some(index)
    };
    let v4 = best(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)));
    let v6 = best(IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)));
    let index = v4.or(v6)?;
    let (alias, dns_servers) = find_adapter(
        |a| unsafe { a.Anonymous1.Anonymous.IfIndex } == index || a.Ipv6IfIndex == index,
        // SAFETY: an entry of the list while its buffer is alive.
        |a| unsafe {
            let mut dns = Vec::new();
            let mut d = a.FirstDnsServerAddress;
            while let Some(entry) = d.as_ref() {
                dns.extend(ip(entry.Address.lpSockaddr));
                d = entry.Next;
            }
            (a.FriendlyName.to_string().unwrap_or_default(), dns)
        },
    )?;
    Some(WayOut { alias, index4: v4, index6: v6, dns_servers })
}

/// What `read` makes of the first adapter `pick` chooses, from GetAdaptersAddresses' list.
fn find_adapter<T>(pick: impl Fn(&IP_ADAPTER_ADDRESSES_LH) -> bool, read: impl Fn(&IP_ADAPTER_ADDRESSES_LH) -> T) -> Option<T> {
    let mut size: u32 = 16 * 1024;
    // The list can grow between the call that sizes it and the one that fills it.
    for _ in 0..4 {
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let head = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        // SAFETY: the buffer is `size` bytes, 8-aligned, as GetAdaptersAddresses needs.
        let status = unsafe { GetAdaptersAddresses(AF_UNSPEC.0 as u32, GAA_FLAG_INCLUDE_GATEWAYS, None, Some(head), &mut size) };
        if status == ERROR_BUFFER_OVERFLOW.0 {
            continue;
        }
        if status != NO_ERROR.0 {
            return None;
        }
        let mut at = head as *const IP_ADAPTER_ADDRESSES_LH;
        // SAFETY: a linked list inside `buf`, which lives until the loop ends.
        while let Some(a) = unsafe { at.as_ref() } {
            if pick(a) {
                return Some(read(a));
            }
            at = a.Next;
        }
        return None;
    }
    None
}

/// # Safety
/// `a` comes from GetAdaptersAddresses, whose buffer is still alive.
unsafe fn describe(a: &IP_ADAPTER_ADDRESSES_LH) -> Value {
    let mut unicast = Vec::new();
    let mut u = a.FirstUnicastAddress;
    while let Some(entry) = u.as_ref() {
        if let Some(address) = ip(entry.Address.lpSockaddr) {
            unicast.push(json!(format!("{address}/{}", entry.OnLinkPrefixLength)));
        }
        u = entry.Next;
    }
    let mut dns = Vec::new();
    let mut d = a.FirstDnsServerAddress;
    while let Some(entry) = d.as_ref() {
        dns.extend(ip(entry.Address.lpSockaddr));
        d = entry.Next;
    }
    let mut gateways = Vec::new();
    let mut g = a.FirstGatewayAddress;
    while let Some(entry) = g.as_ref() {
        gateways.extend(ip(entry.Address.lpSockaddr));
        g = entry.Next;
    }
    json!({
        // The name Get-NetAdapter and the Settings app show ("Ethernet 3").
        "alias": a.FriendlyName.to_string().unwrap_or_default(),
        "description": a.Description.to_string().unwrap_or_default(),
        "interface_index": a.Anonymous1.Anonymous.IfIndex,
        "status": if a.OperStatus == IfOperStatusUp { "up" } else { "down" },
        "addresses": unicast,
        "gateways": gateways,
        "dns_servers": dns,
        "dns_suffix": a.DnsSuffix.to_string().unwrap_or_default(),
        // What Windows says the link's speed is, from the adapter's speed notification.
        "receive_bps": a.ReceiveLinkSpeed,
        "transmit_bps": a.TransmitLinkSpeed,
    })
}

/// The IPv4 subnets Windows routes, from its route table: a network adapter's subnet is chosen
/// clear of them.
pub fn ipv4_routes() -> Vec<Subnet> {
    let mut table: *mut MIB_IPFORWARD_TABLE2 = std::ptr::null_mut();
    // SAFETY: GetIpForwardTable2 allocates the table, which FreeMibTable releases below.
    if unsafe { GetIpForwardTable2(AF_INET, &mut table) }.is_err() || table.is_null() {
        return Vec::new();
    }
    // SAFETY: the table holds NumEntries rows, as it says. The pointer is taken from the table
    // itself (addr_of!), not through a reference to its one-element `Table` array, whose bounds
    // would not cover the rows past the first.
    let rows = unsafe { std::slice::from_raw_parts(std::ptr::addr_of!((*table).Table).cast::<windows::Win32::NetworkManagement::IpHelper::MIB_IPFORWARD_ROW2>(), (*table).NumEntries as usize) };
    let routes = rows
        .iter()
        .map(|row| {
            let prefix = &row.DestinationPrefix;
            // SAFETY: an AF_INET table's prefixes are IPv4.
            let address = Ipv4Addr::from(u32::from_be(unsafe { prefix.Prefix.Ipv4.sin_addr.S_un.S_addr }));
            Subnet::new(address, prefix.PrefixLength)
        })
        .collect();
    // SAFETY: allocated by GetIpForwardTable2 above, and not used after.
    unsafe { FreeMibTable(table as *const _) };
    routes
}
