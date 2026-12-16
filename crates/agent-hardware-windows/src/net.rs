//! What Windows made of a network adapter, and the routes it has: IP Helper's adapter list and
//! IPv4 route table, and the Network List Manager's networks.

use agent_hardware_core::{Mac, Subnet};
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::core::GUID;
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, FILETIME, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetAdaptersAddresses, GetBestInterfaceEx, GetIpForwardTable2,
    GAA_FLAG_INCLUDE_GATEWAYS, IP_ADAPTER_ADDRESSES_LH, MIB_IPFORWARD_TABLE2,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::NetworkListManager::{
    INetworkListManager, NetworkListManager, NLM_NETWORK_CATEGORY_DOMAIN_AUTHENTICATED,
    NLM_NETWORK_CATEGORY_PRIVATE, NLM_NETWORK_CATEGORY_PUBLIC,
};
use windows::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime,
};

/// An address from a `SOCKADDR` IP Helper hands out.
///
/// # Safety
/// `sa` is null or points at a SOCKADDR_IN or SOCKADDR_IN6, as its family says.
unsafe fn ip(sa: *const SOCKADDR) -> Option<IpAddr> {
    let family = sa.as_ref()?.sa_family;
    if family == AF_INET {
        let v4 = &*(sa as *const SOCKADDR_IN);
        Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(
            v4.sin_addr.S_un.S_addr,
        ))))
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
    find_adapter(
        |a| a.PhysicalAddressLength == 6 && a.PhysicalAddress[..6] == mac.0,
        |a| unsafe { describe(a) },
    )
}

/// The network Windows took the adapter with this MAC address to be, as the Network List
/// Manager (and Settings' network list) has it: its name, its category (public, private or
/// domain), and when Windows first saw it. Windows keeps a network after the adapter goes,
/// and knows it again by its gateway's MAC address; so a network first seen before `plugged`
/// is one Windows remembered from an earlier plug with the same subnet. None until Windows
/// has identified the network, a few seconds after the lease.
///
/// Its registry keys (NetworkList\Profiles and Signatures) are for administrators only; the
/// Network List Manager's COM interface is not.
pub fn network(mac: Mac, plugged: SystemTime) -> Option<Value> {
    // The adapter's own GUID is its AdapterName, "{...}"; NetworkGuid is something else.
    // SAFETY: AdapterName is a C string in the list's buffer, alive while `read` runs.
    let name = find_adapter(
        |a| a.PhysicalAddressLength == 6 && a.PhysicalAddress[..6] == mac.0,
        |a| unsafe { a.AdapterName.to_string() }.ok(),
    )??;
    let text = name.trim_start_matches('{').trim_end_matches('}');
    // GUID's From<&str> panics on anything but 8-4-4-4-12 hex digits.
    let form = text.len() == 36
        && text.char_indices().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == '-'
            } else {
                c.is_ascii_hexdigit()
            }
        });
    let guid = form.then(|| GUID::from(text))?;
    // In a thread of its own, so its apartment is its own whatever thread asks.
    std::thread::scope(|s| {
        s.spawn(|| on_its_own_apartment(guid, plugged))
            .join()
            .ok()
            .flatten()
    })
}

fn on_its_own_apartment(adapter: GUID, plugged: SystemTime) -> Option<Value> {
    // SAFETY: this thread's apartment, left below.
    if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
        return None;
    }
    let found = network_of(adapter, plugged).ok().flatten();
    // SAFETY: matches the CoInitializeEx above, after every interface from it is released.
    unsafe { CoUninitialize() };
    found
}

fn network_of(adapter: GUID, plugged: SystemTime) -> windows::core::Result<Option<Value>> {
    // SAFETY: COM calls on interfaces this thread made, in its own apartment.
    unsafe {
        let nlm: INetworkListManager = CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL)?;
        let connections = nlm.GetNetworkConnections()?;
        loop {
            let mut one = [None];
            let mut fetched = 0;
            connections.Next(&mut one, Some(&mut fetched))?;
            let Some(connection) = one[0].take().filter(|_| fetched == 1) else {
                return Ok(None);
            };
            if connection.GetAdapterId()? != adapter {
                continue;
            }
            let network = connection.GetNetwork()?;
            let (mut created_low, mut created_high, mut connected_low, mut connected_high) =
                (0, 0, 0, 0);
            network.GetTimeCreatedAndConnected(
                &mut created_low,
                &mut created_high,
                &mut connected_low,
                &mut connected_high,
            )?;
            let category = network.GetCategory()?;
            let category = if category == NLM_NETWORK_CATEGORY_PUBLIC {
                "public"
            } else if category == NLM_NETWORK_CATEGORY_PRIVATE {
                "private"
            } else if category == NLM_NETWORK_CATEGORY_DOMAIN_AUTHENTICATED {
                "domain"
            } else {
                "unknown"
            };
            let first_seen = filetime(created_low, created_high);
            return Ok(Some(json!({
                "name": network.GetName()?.to_string(),
                "id": format!("{:?}", network.GetNetworkId()?),
                "category": category,
                "first_seen_unix": first_seen.map(unix),
                // Windows dates a new network a moment after the plug, so a second's slack.
                "remembered": first_seen.is_some_and(|t| t + Duration::from_secs(1) < plugged),
            })));
        }
    }
}

/// A FILETIME's two halves as a time: 100 ns ticks since 1601-01-01, in local time, as the
/// Network List Manager gives it (on a UTC+3 computer, its times are three hours ahead of
/// UTC). It is taken back to UTC by the time zone's rule for that date, not today's bias as
/// `LocalFileTimeToFileTime` does, so a network first seen across a daylight-saving change is
/// not an hour off.
fn filetime(low: u32, high: u32) -> Option<SystemTime> {
    const UNIX_FROM_1601: u64 = 11_644_473_600;
    let local = FILETIME {
        dwLowDateTime: low,
        dwHighDateTime: high,
    };
    let (mut local_st, mut utc_st, mut utc) = (
        SYSTEMTIME::default(),
        SYSTEMTIME::default(),
        FILETIME::default(),
    );
    // SAFETY: all on this stack; no time zone given means the computer's current one.
    unsafe {
        FileTimeToSystemTime(&local, &mut local_st).ok()?;
        TzSpecificLocalTimeToSystemTime(None, &local_st, &mut utc_st).ok()?;
        SystemTimeToFileTime(&utc_st, &mut utc).ok()?;
    }
    let ticks = (u64::from(utc.dwHighDateTime) << 32) | u64::from(utc.dwLowDateTime);
    let since_unix = (ticks / 10_000_000).checked_sub(UNIX_FROM_1601)?;
    Some(UNIX_EPOCH + Duration::from_secs(since_unix))
}

/// Seconds since 1970, as `get` gives times.
fn unix(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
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
                let mut sa = SOCKADDR_IN {
                    sin_family: AF_INET,
                    ..Default::default()
                };
                sa.sin_addr.S_un.S_addr = u32::from(a).to_be();
                // SAFETY: a SOCKADDR_IN that outlives the call.
                unsafe { GetBestInterfaceEx(&sa as *const _ as *const SOCKADDR, &mut index) }
            }
            IpAddr::V6(a) => {
                let mut sa = SOCKADDR_IN6 {
                    sin6_family: AF_INET6,
                    ..Default::default()
                };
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
    Some(WayOut {
        alias,
        index4: v4,
        index6: v6,
        dns_servers,
    })
}

/// What `read` makes of the first adapter `pick` chooses, from GetAdaptersAddresses' list.
fn find_adapter<T>(
    pick: impl Fn(&IP_ADAPTER_ADDRESSES_LH) -> bool,
    read: impl Fn(&IP_ADAPTER_ADDRESSES_LH) -> T,
) -> Option<T> {
    let mut size: u32 = 16 * 1024;
    // The list can grow between the call that sizes it and the one that fills it.
    for _ in 0..4 {
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let head = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        // SAFETY: the buffer is `size` bytes, 8-aligned, as GetAdaptersAddresses needs.
        let status = unsafe {
            GetAdaptersAddresses(
                AF_UNSPEC.0 as u32,
                GAA_FLAG_INCLUDE_GATEWAYS,
                None,
                Some(head),
                &mut size,
            )
        };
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
    let rows = unsafe {
        std::slice::from_raw_parts(
            std::ptr::addr_of!((*table).Table)
                .cast::<windows::Win32::NetworkManagement::IpHelper::MIB_IPFORWARD_ROW2>(),
            (*table).NumEntries as usize,
        )
    };
    let routes = rows
        .iter()
        .map(|row| {
            let prefix = &row.DestinationPrefix;
            // SAFETY: an AF_INET table's prefixes are IPv4.
            let address = Ipv4Addr::from(u32::from_be(unsafe {
                prefix.Prefix.Ipv4.sin_addr.S_un.S_addr
            }));
            Subnet::new(address, prefix.PrefixLength)
        })
        .collect();
    // SAFETY: allocated by GetIpForwardTable2 above, and not used after.
    unsafe { FreeMibTable(table as *const _) };
    routes
}
