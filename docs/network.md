# Design spec: the network adapter

Status: phases 1 to 4 and 6 are built, and phase 5 but for `tap` (see [Phases](#phases)): the
Linux and Windows `usb` backends and `vm`, the far side with smoltcp ending TCP, the HTTP
responder, the captive portal, `--internet nat` with pinned sockets, `--metered`, the
`network` verb, `record`, the probe's scenarios, and the macOS `tunnel` and `dext`, both
verified on a Mac from a development-signed build. Linux `tap` is still a proposal.
API.md, DESIGN.md and the agent guide describe what is built. When every phase is built,
the rest of this text moves into them, and this file goes.

Facts about the OSes that have not been checked yet are marked **unverified**. Each one is
also listed under [Open questions](#open-questions), with what would settle it.

## What it is for

A network adapter is a device kind, `network`. The OS sees a new wired Ethernet adapter. The
other end of its cable is a small network that the daemon runs and the agent controls. It is
not the host's real network.

An agent can test what no other tool lets it test from outside the app:

- **Losing the network.** It can pull the cable and put it back. Apps see a real link-down,
  not a mocked `navigator.onLine`.
- **A bad network.** It can add latency, jitter, loss and a bandwidth cap, on this adapter
  only. The host's real adapters are not touched.
- **A network that lies.** It decides what DNS answers, which connections are refused or
  dropped, and what plain HTTP returns. This covers captive portals, DNS failures and
  servers that hang.
- **What the app sent.** It can record the link as a pcapng file, and `get` lists the DNS
  queries, connections and DHCP requests the host made.
- **How the OS treats a network.** It can mark the network as metered, or make it IPv6-only.

The most useful setup is a VM guest (`plug network --vm <name>`). There, the adapter can be
the guest's only network, and nothing on the host changes. On the host itself, the defaults
keep the adapter out of the way of the host's real traffic. See
[Routing and the host's own traffic](#routing-and-the-hosts-own-traffic).

## Scope

In scope:

- An Ethernet adapter as a USB device of a standard class, on Linux and Windows.
- The same adapter in a QEMU guest.
- On macOS, which has no USB/IP client: an Ethernet adapter of a DriverKit driver, and a
  layer-3 tunnel.
- The far side, in core: DHCP, IPv6 router advertisements, ARP and neighbour discovery,
  ICMP echo, DNS, a plain-HTTP responder, link conditions and pcapng recording.
- An optional way out to the internet through the daemon's own sockets (`--internet nat`).

Out of scope:

- **Wi-Fi.** USB has no Wi-Fi class, and every Wi-Fi chip needs a vendor driver. Linux's
  `mac80211_hwsim` could be a Linux-only backend later.
- **Bridging to the host's real LAN.** Our frames never reach a real network. The way out
  is through the daemon's sockets, so the host's firewall, VPN and proxy policy still apply,
  and nothing on the LAN ever sees our MAC address.
- **Intercepting HTTPS.** That would need a CA in the host's trust store. It is a change to
  the host's security settings, so it stays out. TLS connections can still be refused,
  dropped, slowed or passed through. Only their content is out of reach.
- **Cellular modems** (MBIM). They are a later device kind that could reuse the far side.

## The USB device

The adapter is CDC-NCM: the Network Control Model of the USB communications class (USB CDC
1.2, and NCM 1.0). It is chosen because:

- Linux binds `cdc_ncm`.
- Windows 10 2004 and later, and Windows 11, ship an in-box NCM host driver, `UsbNcm.sys`.
  It binds the adapter over usbip-win2 under `usbccgp`, and takes NTB16 at high speed.
- macOS binds NCM too, which matters for a macOS guest someday.

The alternatives were weighed and passed over:

- **CDC-ECM** is simpler, but Windows has no in-box ECM driver.
- **RNDIS** has an in-box Windows driver, but Microsoft has deprecated it, and Linux
  distributions are dropping it.

### Descriptors

The layout follows NCM 1.0, section 5, and the CDC-ACM device in `cdc.rs`:

- An interface association (IAD) ties the two interfaces together.
- Interface 0 is the communication interface: class 0x02, subclass 0x0D (NCM), protocol 0.
  - It has a header, a union, an Ethernet networking functional descriptor and an NCM
    functional descriptor.
  - It has one interrupt IN endpoint, for notifications.
- Interface 1 is the data interface: class 0x0A, protocol 0x01 (NTB).
  - Alternate setting 0 has no endpoints. NCM requires this, and the host selects
    alternate setting 1 to start the link.
  - Alternate setting 1 has a bulk IN and a bulk OUT endpoint.
- The device is high speed, with 512-byte bulk packets (USB 2.0, section 5.8.3).
- The Ethernet networking functional descriptor names the MAC address in a string
  descriptor (`iMACAddress`).

### MAC addresses

Both MAC addresses are locally administered unicast addresses (IEEE 802, bit 1 of the first
octet set). They start `02:41:48`, which is "AH" after the 0x02 octet, so they read as ours
(principle 10). The rest comes from the device's `AH` serial. A user can override them for an
app that filters on vendor prefixes, as `--vendor-id` does for USB ids. The two addresses
are:

- the host's adapter address, which is in the descriptor;
- the far side's gateway address.

The gateway's address stays the same for the same subnet. Windows and NetworkManager
recognise a network by its gateway's MAC address. So a stable gateway gives one remembered
network, not a new one each plug. See [Risks](#risks).

### Data path

Frames travel in NCM Transfer Blocks: NTB16, NCM 1.0, section 3.

- On the OUT side, the device parses each NTB's header and datagram pointer tables, and
  hands each Ethernet frame to the far side.
- On the IN side, the device packs the far side's frames into NTBs no larger than the
  host's `SET_NTB_INPUT_SIZE`, and offers them through `poll_in`.
- A frame the host never received comes back through `unpoll_in`, as the serial port's bytes
  do.

### Class requests

The device answers these requests (NCM 1.0, table 6-2):

- `GET_NTB_PARAMETERS`, `GET_NTB_FORMAT`, `SET_NTB_FORMAT` (NTB16 only), `GET_NTB_INPUT_SIZE`
  and `SET_NTB_INPUT_SIZE`;
- `SET_ETHERNET_PACKET_FILTER`. The device records it in `observed`. It tells whether the
  host asked for promiscuous or all-multicast mode.

### Notifications

The interrupt endpoint carries these notifications (CDC 1.2, section 6.3):

- `NETWORK_CONNECTION` is the cable: connected or disconnected.
- `CONNECTION_SPEED_CHANGE` is the link speed that the host's adapter shows. It follows the
  `rate` condition, or a nominal 1 Gbit/s.

The link comes up only after the host selects alternate setting 1, as a real adapter's
does.

## The far side, in core

Everything behind the cable is one transport-independent object in core, called `Lan` here.
It takes the host's frames and returns the frames for the host. It does nothing on its own:
whatever transport carries its frames calls `poll(now)` to drive it. So:

- `get` reports the same thing on every backend (principle 8).
- It builds for `wasm32-unknown-unknown`, as AGENTS.md requires. It has no threads and no
  files, and reads the time through `web-time`.
- unkernel could someday attach it to a paravirtual network device. Until then, the network
  kind is only enumerated there, like the gamepad.

`Lan` is to be built on smoltcp. smoltcp is pure Rust, has no C, does not need std and
builds for wasm. It would terminate TCP for the HTTP responder and for the NAT. The
protocols that are small and that the agent controls are core's own code, as the printer's
IPP is: DHCPv4, DNS, the router advertisement and the rules.

Phase 1 had no TCP to terminate: a flow was answered with a reset, an ICMP error or nothing,
in packets it writes itself (`network/wire.rs`). smoltcp came with phase 3. It runs on the IP
medium, behind core's own Ethernet, ARP and NDP, with AnyIP set, so it takes a connection to
any address. `Lan` decides each new connection by the rules first, and hands smoltcp only
those it takes, putting a socket in listen on the connection's far end just before its SYN
goes in (`network/tcp.rs`).

### Addresses

- **IPv4.** By default the subnet is a /24 from 198.18.0.0/15. RFC 2544 sets that range
  aside for testing, so it rarely clashes with a real network. Before a plug, the daemon
  reads the host's routes, and it takes the first /24 that no route covers.
  `--subnet <cidr>` chooses the subnet. If that subnet clashes with a route, the plug fails
  with INVALID_ARGS, and `details` names the route.
- **The far side's addresses.** The gateway is `.1`, and the DNS server is the gateway. The
  fake hosts the agent names get addresses from `.10` upwards. The host's lease comes from
  `.100` to `.199`.
- **IPv6.** A ULA /64 (RFC 4193) comes from the serial. The router advertisement gives it
  for SLAAC, with RDNSS (RFC 8106) naming the gateway.
- **`--ip`.** `--ip v4`, `--ip v6` or `--ip dual` (the default) chooses what the far side
  offers. With `v6`, it answers no DHCPv4 at all, and the network is IPv6-only. It offers no
  NAT64.

### DHCPv4

DHCPv4 follows RFC 2131 and 2132. The far side records everything the host's request says,
and `get` shows it:

- the host name (option 12);
- the vendor class (option 60), which tells Windows (`MSFT 5.0`) apart from dhcpcd or
  NetworkManager;
- the parameter request list (option 55);
- the client identifier (option 61).

What the far side offers depends on the routing mode, below. With `--metered`, it adds
option 43 with the text `ANDROID_METERED`, as Android's hotspot does. NetworkManager reads
this as a metered connection (`nmcli` shows `GENERAL.METERED: yes (guessed)`; verified in an
Ubuntu 24.04 guest). Windows 11 asks for option 43 but does not read this text: it rates the
network Unrestricted, as any wired one. Whether macOS reads it is unverified.

### DNS

The far side answers DNS on UDP and TCP port 53 (RFC 7766), from these sources in order:

1. **The agent's rules** (`network <id> dns`). A rule can give an answer, NXDOMAIN,
   SERVFAIL, or no answer at all (a timeout).
2. **The fake hosts.** Each `network <id> host` name has an A record, an AAAA record, or
   both.
3. **With `--internet nat`, the host's DNS servers.** The daemon notes the servers this
   computer used before the plug, and sends them the query as it came, through a pinned
   socket. So every record type works, and the daemon's own lookups never ask the far side
   back, as `getaddrinfo` would when the adapter is the host's DNS too. On Linux the servers
   come from systemd-resolved's own list, not its stub at 127.0.0.53. A query no server
   answers in five seconds gets SERVFAIL. A server's truncated answer is asked again over
   TCP. An answer too large for a datagram on the link goes to the host truncated (TC set),
   and the host asks again over TCP, as it would of a real resolver. Until the NAT is
   attached, a moment after the plug, and while 256 lookups are already out, such a query
   gets no answer, which the host retries, rather than a "no such name" it would cache.
4. **Otherwise, NXDOMAIN** for a name under the network's domain, or wherever the network is
   the host's whole DNS (`--route default`). Any other name gets REFUSED: Windows asks every
   adapter's server for every name, and a "no such name" from this one would not be the
   truth about the internet's names.

Every query is logged with its name, its type, the answer given and where the answer came
from.

### Flow rules

Every new TCP connection and UDP flow from the host is matched against the agent's flow
rules, by destination name or address and by port. A flow's name is the DNS name that the
far side answered for that address. A rule's action is one of:

| action | what the host sees |
|---|---|
| `allow` | The connection goes on: to a fake host's responder, or out through the NAT. |
| `refuse` | TCP RST, or ICMP port unreachable for UDP. The app fails at once. |
| `drop` | Nothing comes back. The app waits until it times out. |
| `reset-after <bytes>` | The connection works, then breaks partway through. |

With no matching rule, a flow is allowed if it has somewhere to go. Otherwise a port of a
far-side address refuses it (TCP RST or ICMP port unreachable), and any other address gets
ICMP net unreachable: it has no route.

### The HTTP responder

A fake host answers plain HTTP from the agent's routes, on the port each route's URL names (80
by default). A route sets a status, a body (from a file or as text), a content type, headers
and a delay. A request no route matches gets 404. Port 443 on a fake host is refused, because
there is no certificate it could honestly present.

The HTTP parsing is the printer's, which moved out of `ipp.rs` into core
(`agent_hardware_core::http`), since core cannot depend on the USB crate.

`reset-after` counts the bytes the host acknowledged, then waits a quarter second before the
reset. Windows throws away what an app has not read yet when a reset comes, so without the
wait curl saw 14 KB of a 50 KB rule; with it, exactly 50 KB.

### Captive portals

`--portal` puts a captive portal in front of the network:

- **While the portal is closed:**
  - The OS's connectivity probes get the portal's redirect: `msftconnecttest.com` on
    Windows, `captive.apple.com` on macOS, and NetworkManager's configured check URL.
  - Every other plain-HTTP request also gets the redirect, a 302 to
    `http://portal.<id>.test/` (the gateway's address under `--route link`, where the host
    has no name for it).
  - Every other flow is refused.
  - The far side also offers the portal's API in DHCP option 114 and the IPv6 RA option 37
    (RFC 8910). The API answers as RFC 8908 says, with `captive` and `user-portal-url`.
- **After `network <id> portal open`, or the page's Accept:** the probes get their expected
  answers, and flows follow the rules and `--internet` again. `portal closed` closes it, and
  forgets that the host accepted.

The probe names, and `dns.msftncsi.com` with the addresses NCSI expects, are answered
whatever `--internet` says, so that the OS's check works even on an isolated network. A
`dns` rule still overrides them. The page's Accept button is a form POST, so a test can open
the portal the way a user does, through the OS's sign-in window or a browser.

`network/portal.rs` holds the checks: each OS's host, path and expected answer. The
responder asks it first, by the request's Host header, so a check is answered even when it
reaches the gateway by address.

### Link conditions

Conditions apply on the far side, in both directions, before frames are queued for the
host:

- `latency=<ms>` and `jitter=<ms>`;
- `loss=<percent>`;
- `rate=<bits/s>`, such as `rate=1mbit`. It also sets the link speed that the adapter
  reports;
- `down`, which is the cable pulled. Frames already queued are dropped, as they are on a real
  cable;
- `ready`, which clears them all, as on the printer and scanner.

Delay and loss are computed per frame. Loss uses a random source seeded from the serial, so
a run can be repeated: `--seed` makes the losses the same every run.

### Recording

`record <id>` starts a pcapng capture of every frame across the cable, in both directions.
`record <id> --stop --out <file>.pcapng` saves it. This is the `record` verb that speakers
and displays already use. The capture is bounded, as other buffers in the daemon are. Past
its limit, it keeps the newest frames, and the stop reports how many it dropped.

## Routing and the host's own traffic

This is the part that can hurt the user. A new adapter that offers a default gateway or a
DNS server can take over the host's traffic. That includes the agent's own connection to its
model's API. If the far side is isolated, the agent then cuts itself off.

So the routing mode is explicit, and its default does the least:

| `--route` | DHCP offers | what the host does |
|---|---|---|
| `link` (default) | an address, with no router, no DNS server and no domain | It reaches the subnet only, so the fake hosts by address. Its traffic and its DNS stay where they were. |
| `domain` | the above, plus the DNS server, with the domain `<id>.test` (options 6 and 119) | Names under `<id>.test` resolve on this adapter. systemd-resolved routes them there by the domain. Windows sends every query to every adapter's server at once, and takes the answer that names an address, so its own names still resolve; the far side answers names outside `<id>.test` with REFUSED, so no NXDOMAIN of ours is cached for them. The far side's query log then shows every name the computer looks up. |
| `default` | a router, the DNS server, and the domain | The adapter becomes the host's way to the network, in full. |

On the host, `--route default` is refused with DISRUPTIVE, the same code as a battery at the
critical level. It goes ahead only with `--allow-default-route`. In a VM guest, it is
allowed, and it is the default, because the guest is what is being tested.

With `--route default` and `--internet nat` on the host, the NAT's own sockets must not
route back into the adapter. So the daemon notes which interface held the default route
before the plug, and binds every NAT socket to it:

- `SO_BINDTODEVICE` on Linux, which needs no privilege since Linux 5.7 (the IPv4 route
  table's lowest-metric default, or else IPv6's);
- `IP_UNICAST_IF` and `IPV6_UNICAST_IF` on Windows (the interfaces `GetBestInterfaceEx`
  picks for an internet address);
- `IP_BOUND_IF` and `IPV6_BOUND_IF` on macOS (the interface `route get default` names).

In a guest nothing is pinned: the daemon's computer keeps its own route.

If the host's default is a VPN, the NAT goes through the VPN, as the user's traffic did.

Nothing sets the adapter's route metric: DHCP has no option for it, and changing it would be
a host setting. So on the host the adapter's default route competes with the computer's own.
Windows 11 gives both the same metric and sends traffic both ways (see phase 3).

### `--internet`

- `none` (the default) means the far side is a closed world. Only fake hosts, rules and the
  portal answer.
- `nat` relays allowed flows out through the daemon's own TCP and UDP sockets, as slirp and
  passt do. ICMP echo to outside addresses is answered by the far side itself, because
  unprivileged ICMP sockets are not available everywhere. Conditions and rules still apply.

The NAT lives in the daemon crate (`nat.rs`), not in core or `agent-hardware-usb`. It needs
tokio's `net`, which AGENTS.md keeps out of the USB crate, and sockets, which wasm does not
have. `Lan` asks for an outbound flow through a trait, `Uplink`, whose calls all return at
once:

- A TCP connection's SYN is held until the uplink has connected, and only then goes to
  smoltcp, so the host sees the far end's own answer: a connection, a reset (refused), ICMP
  unreachable, or nothing (a timeout, after 20 seconds).
- Flow control is a pull. The uplink takes only what its 256 KiB buffer has room for, so
  smoltcp's window closes on the host when the far end is slow. It gives only what the
  host's window has room for, so its socket stops reading when the host is slow.
- A UDP flow is a connected socket per host address, port and far end, which ends after 60
  seconds with nothing either way, as a home router's NAT does. A datagram back that would
  need fragmenting is lost.
- A socket whose own address is on the adapter's network went into the adapter in spite of
  the pin. It is closed, as unreachable, and counted in `observed.uplink.looped`.

## Commands

```
plug network [--via usb|tap|dext|tunnel|vm] [--route link|domain|default] [--allow-default-route]
             [--internet none|nat] [--subnet <cidr>] [--ip v4|v6|dual] [--portal]
             [--metered] [--mac <addr>] [--seed <n>]
network <id> down | up | latency=<ms> | jitter=<ms> | loss=<pct> | rate=<bits/s> | ready
network <id> host <name> [<ip>...]          # a fake host; no ip: the next free one
network <id> dns <name> <address...|nxdomain|servfail|timeout>
network <id> dns <name> cname <name> | txt <text>... | mx <pref> <name>... | srv <prio> <weight> <port> <name>...
network <id> flow <host|cidr>[:<port>] allow|refuse|drop|reset-after=<bytes>
network <id> http <http://host[:port]/path> [--status <n>] [--body <text> | --body-file <file>] [--type <mime>] [--header k:v] [--delay <ms>]
network <id> portal open|closed
network <id> clear [hosts|dns|flows|http]   # remove rules; nothing given: all of them
record <id> [--stop [--out <file>.pcapng]]
expect <id> <pattern> [--regex] [--timeout-ms <n>]
```

A `dns` rule gives a name addresses, or records of one other kind, and replaces only that
kind's earlier records; a CNAME stands alone (RFC 1034 §3.6.2). A query gets the records of
its type, or the name's CNAME, followed by its target's records when the target is a name
of this network's.

`expect` waits for an event: each DNS answer, new flow and HTTP request is one line, such as
`dns A api.net1.test -> 198.18.0.10`, `flow tcp 198.18.0.10:443 (api) refused` or `http GET
http://api/x -> 200`. It matches as for MIDI, ignoring case or with `--regex`, and consumes
through the match. The far side keeps the last 1024 events not consumed. Unlike
`observed`'s logs, a repeat is an event of its own.

The `network` verb takes words in the way `printer`, `scanner` and `battery` do. Its first
word says which part it sets. Conditions can be combined in one command:
`network net1 latency=300 loss=2`.

`expect` waits for the host to look up a name or open a connection. For example, it can
check that an app tried the backup server after the first was refused. It reuses serial's
`expect` semantics: it consumes up to the match, and fails with TIMEOUT having consumed
nothing.

Device ids are `net1`, `net2` and so on. The default name is "agent-hardware Ethernet".

### What `get` reports

- `state`: the link, the conditions, the routing and internet modes, the subnet, and the
  rules.
- `details`: the OS's name for the interface, found by MAC address:
  - `enx…` or `usb0` on Linux;
  - the adapter's alias and `InterfaceIndex` on Windows;
  - `enN` on macOS under `dext`, found by MAC address in the I/O Registry;
  - `utunN` on macOS under `tunnel`, found by the tunnel's address, with the tunnel's
    settings.
- `observed`, which `timeline` then follows over time:
  - the link as the host has it: alternate setting, packet filter, NTB input size;
  - the DHCP lease and what the request said;
  - the IPv6 addresses the host used;
  - the multicast groups it joined (IGMP and MLD);
  - the last DNS queries and flows, each with the rule that decided it;
  - the portal probes the far side saw;
  - frame and byte counters both ways.

No new error code is needed:

- A flag that a backend cannot honour is UNSUPPORTED, with the reason. Examples are
  `--metered` or IPv6 on a backend without them, or link conditions below layer 3 on the
  tunnel.
- A default route on the host without `--allow-default-route` is DISRUPTIVE.
- A clashing `--subnet` is INVALID_ARGS.

## Backends

| | Linux | Windows | macOS |
|---|---|---|---|
| tier 2 | `usb`: CDC-NCM over vhci-hcd, bound by `cdc_ncm` | `usb`: CDC-NCM over usbip-win2, bound by `UsbNcm` | none: no USB/IP client |
| tier 1 | `tap`: a TAP interface (`/dev/net/tun`, `IFF_TAP`), later | none in the first version. Wintun (layer 3) and TAP-Windows6 (layer 2) are drivers the user would install, as com0com is. | `dext`: a DriverKit Ethernet driver, in `AgentHardware.app` (built; development builds only). `tunnel`: a NetworkExtension packet tunnel, in `AgentHardware.app` (built) |
| tier 3 | `vm` | `vm` | `vm`, wherever QEMU runs |

### Linux `usb`

Linux uses the existing USB backend with the new function. NetworkManager or
systemd-networkd sees the new interface and runs DHCP on it. That is exactly what a real USB
adapter gets.

`requirements()` gains `cdc_ncm`. It is built into most distribution kernels. WSL's kernel
has it as a module: it binds the adapter and makes `usb0` (WSL has no udev naming). Bringing
the interface up needs root, though, so the end-to-end checks run in a guest, which is root
through its agent.

### Linux `tap`

`tap` is for hosts without vhci-hcd. Opening a TAP device needs `CAP_NET_ADMIN`, unless the
device is created ahead of time and owned by the user. So `setup` would create a small pool
of owned, persistent TAP devices (`ah-tap0` to `ah-tap3`), and `plug` would take a free one.

Tried in an Ubuntu 24.04 guest: the user that owns a persistent TAP device attaches to it
without privilege, and its carrier comes up. NetworkManager leaves it unmanaged, as every
tun/tap device it did not create. With a configuration file that matches `ah-tap*` and
`managed=1`, and a restart, it manages it, but it makes no automatic connection for a tun
device, as it does for Ethernet, so it never runs DHCP there. `setup` would have to add a
connection profile, or `tap` configure the address itself. systemd-networkd would run DHCP
on it from a `.network` file, as it does for the USB adapter. So `tap` waits until a host
that lacks vhci-hcd asks for it.

### Windows `usb`

Windows uses the existing usbip-win2 path. Windows then does three things:

1. It asks for the network's location, public or private. A new unidentified network is
   public by default.
2. It probes it with NCSI.
3. It remembers it under `NetworkList\Profiles`.

`get` reports the adapter as IP Helper lists it, found by MAC address (`os.adapter`): its
alias, interface index, addresses, gateways, DNS servers and suffix, and link speed. It
reports the network too (`os.network`), from `INetworkListManager`, whose COM interface
needs no elevation while the registry keys behind it do: its name, id and category, when
Windows first saw it, and `remembered`, whether that was before this plug.

### macOS `tunnel`

Verified on macOS 27.2 (Apple silicon), from a build signed with development profiles (see
[Verification](#verification)). A Developer ID build is not yet tried.

An `NEPacketTunnelProvider` system extension (`drivers/macos-network`) ships in
`AgentHardware.app` beside the camera extension. `setup` activates it the way it activates the
camera extension (`sysext.rs`), and the user approves it once in System Settings. Its
entitlement, `com.apple.developer.networking.networkextension` with
`packet-tunnel-provider-systemextension`, is available to Developer ID builds, unlike
`iohid`'s. But it is restricted, so the extension needs a provisioning profile of its own, for
the app's id + `.tunnel`, and the app needs the entitlement too, to start the tunnel.
`build-app.sh --tunnel-profile` builds it in.

The daemon starts the tunnel through `NETunnelProviderManager`, with one option, `config`:
JSON with a loopback port the daemon listens on, a token, and the tunnel's settings. The
first plug saves the configuration ("agent-hardware network"), and macOS asks the user once
to allow it ("would like to add VPN configurations"). `plug` waits up to 120 seconds for the
answer. The extension connects to the port and sends `AHT1` and the token. Then packets
cross the connection both ways, each as its length (u16, big-endian) and its bytes. When the
connection ends, the extension cancels the tunnel, so the interface goes with the daemon.

The tunnel is layer 3, so `Lan` runs in IP mode:

- The far side adds and strips an Ethernet header internally (`from_host_packet`,
  `poll_packets`). The host's MAC address on it is `02:41:48:00:00:01`. A recording shows
  those headers.
- DHCP, ARP and the router advertisement are skipped. The tunnel's settings
  (`Lan::tunnel_settings`) give the addresses instead: the first lease's, `.100`, and
  `::100` in the /64.
- `--route` maps onto the tunnel's settings: `includedRoutes` for the subnet and /64 under
  `link`; those and the DNS server with `matchDomains` of `<id>.test` under `domain`; and the
  default routes and the DNS server for every name under `default`. As in the router
  advertisement, there is no IPv6 default route under NAT when the way out has no IPv6.

These are its honest limits. `plug` gives them as its warning:

- macOS shows a VPN, not an Ethernet adapter. Captive-portal detection does not run on it.
- `--metered` and `--mac` are UNSUPPORTED.
- `down` stops the tunnel, which apps see as the VPN going away, not a cable. `up` starts it
  again.
- The configuration is one per app, so one tunnel runs at a time on the Mac, whichever
  session plugged it. A second plug is BACKEND_UNAVAILABLE, and says so.
- Its configuration sits beside another VPN's: Tailscale's, disconnected, did not get in its
  way. Two tunnels connected at once are **unverified**.
- Under `link`, macOS still adds a default route on the `utunN`, scoped to it (flag `I`).
  The computer's own traffic does not take it: `route get` still gives the real interface.
- Under `domain`, macOS also adds `<id>.test` to the search domains of its main resolver, so
  a bare `api` resolves as `api.<id>.test`, as it does on Linux and Windows.

### macOS `dext`

Verified on macOS 27.2 (Apple silicon), from a build signed with development profiles (see
[Verification](#verification)).

A DriverKit driver (`drivers/macos-ethernet`) ships in `AgentHardware.app` beside the
system extensions, as `<app id>.ethernet.dext`, and `setup` activates it as it activates them.
It gives what the other OSes get: an Ethernet interface, `enN`, which macOS configures as it
would a USB adapter's, with DHCP and the router advertisement, so `Lan` runs in its Ethernet
mode, as it does over USB. So `--mac` and `--metered` work, and any number of adapters can be
plugged at once.

The driver has three classes:

- `AgentHardwareEthernetDriver`, matched on `IOUserResources`, as a driver for no hardware
  is. It is the service the daemon opens.
- `AgentHardwareEthernetUserClient`, one per `IOServiceOpen`: one adapter. It shares a
  memory with the daemon (`AgentHardwareEthernetShared.h`): two rings of 256 slots of 2,048
  bytes, one for each direction, with each index in a cache line of its own.
- `AgentHardwareEthernetNIC`, an `IOUserNetworkEthernet` that the user client creates as its
  child, when the daemon asks, with the MAC address it gives. Its provider is the user
  client, so when the daemon closes the connection, or dies, the interface goes with it.

The packet path is NetworkingDriverKit's: the stack's Tx submission queue rings the driver,
which copies each frame into the tx ring and completes the packet; every millisecond the
daemon takes the tx ring, drives `Lan`, fills the rx ring, and calls the driver, which fills
the buffers the stack lent it on the Rx submission queue and hands them back on the Rx
completion queue. `down` reports the link inactive, and `rate=` the medium nearest below it
(100baseTX, 1000baseT or 10GbaseT).

What it needs, and its honest limits:

- Its entitlements are development-only: DriverKit, DriverKit Family Networking, and
  `allow-any-userclient-access`, which the kernel checks on the driver
  (`IOUserServer.cpp`, `serviceNewUserClient`); without it, an app opens the driver only with
  `com.apple.developer.driverkit.userclient-access` naming it, which Apple grants on request.
  A Developer ID build carries no Ethernet driver, so a release has `tunnel` only.
- The driver opens only for an app whose signature claims
  `com.apple.developer.system-extension.install` (its `IOServiceDEXTEntitlements`), which
  only a provisioning profile grants. Another team's app with System Extensions could open
  it; nothing short of `userclient-access` names the apps a driver serves.
- A driver's `CFBundleVersion` must be a kext version (kernelmanagerd refuses the activation
  otherwise), so `build-app.sh` stamps it as `YYMM.D.HdN`.
- macOS cannot stop a driver that is in use, so a new build of it replaces the old one at the
  next restart ("terminating for upgrade via delegate"). Until then `status` says so.
- macOS gives an ordinary process `02:00:00:00:00:00` for every link-layer address in
  `getifaddrs`, so the daemon finds the interface in the I/O Registry, by the driver's
  `IOMACAddress` and its `IOInterfaceName`.
- macOS adds a network service, "Ethernet Adapter (enN)", first in the service order, as for
  a USB adapter it has not seen, and keeps it after unplug. The same id gives the same MAC
  address, and so the same service.
- Under `link` the network gives no router, so the adapter is not the Mac's primary network,
  first in the order or not. Under `domain`, DHCP gives the DNS server and the search domain,
  and macOS keeps them in the service's state but makes no resolver of them, not even a
  scoped one: it does so only for a network with a router. So names resolve only when asked
  of the gateway itself (`dig @198.18.0.1`). The `tunnel` does split DNS with match domains.

## Shape in code

| crate | what it gets |
|---|---|
| `agent-hardware-core` | `DeviceKind::Network`; `State::Network`; the conditions, rules and modes as enums with exhaustive matches; `network::Lan`, the far side (smoltcp, DHCP, DNS, RA, rules, portal, conditions, pcapng writer); the `Uplink` trait for the NAT; a `Network` device trait for the commands, as `Printer` and `Scanner` have. |
| `agent-hardware-usb` | `ncm.rs`: descriptors, NTB16 in both directions, class requests, notifications. It owns a `Lan`, and calls `poll` from `tick`. |
| `agent-hardware` (daemon) | the `network` verb and the extended `record` and `expect`; the NAT (`Uplink` over tokio sockets, pinned to an interface); choosing a subnet from the host's routes. |
| OS crates | the backends above; reading routes and the interface's OS name; `requirements()` entries. |

smoltcp is a new dependency. It needs a `cargo deny` check, and it must build for
`wasm32-unknown-unknown` with the features chosen.

## Verification

### On each OS

Each check is made through the OS, not just through the envelope, as AGENTS.md asks:

- **Linux:**
  - `ip -j addr` shows the lease;
  - `resolvectl query x.net1.test` resolves through the adapter under `--route domain`;
  - `curl` reaches a fake host;
  - `nmcli -g GENERAL.STATE` follows `down` and `up`;
  - `nmcli networking connectivity check` reports `portal` under `--portal`, and `full`
    after `portal open`.
- **Windows:**
  - `Get-NetAdapter` shows the adapter and its link speed, and `Get-NetIPAddress` shows the
    lease;
  - `Get-NetConnectionProfile` shows the network's category and connectivity;
  - NCSI reports the portal.
- **macOS** (done on macOS 27.2, from a development-signed build):
  - `status` lists `tunnel` as available once the extension is allowed;
  - `scutil --nc list` shows the tunnel connected, and `get` names its `utunN`;
  - `ifconfig utunN` shows `.100` and `::100`, and the gateway answers ping on both;
  - `dscacheutil -q host` resolves a name under the tunnel's match domain (`--route domain`),
    `scutil --dns` shows a supplemental resolver for `<id>.test` on the `utunN`, and other
    names still resolve as before;
  - `curl` reaches a fake host's route over IPv4 and IPv6, and is refused, dropped and reset
    as the rules say, through the link's latency;
  - `down` takes the tunnel away and `up` brings it back;
  - stopping the daemon, or killing it, takes the tunnel away within half a second;
  - a second plug is refused while one tunnel runs.

  Not tried there: `--route default` and `--internet nat`, which would take the Mac's own
  traffic, and a Developer ID build.
- **macOS `dext`** (done on macOS 27.2, from a development-signed build):
  - `status` lists `dext` as available once the driver is allowed, and says so when an
    earlier build of it runs until a restart;
  - `ifconfig enN` shows the adapter's MAC address, the lease, an address on the /64 from
    the router advertisement, `media: autoselect (1000baseT <full-duplex>)` and `status:
    active`; `netstat -rn` shows the gateway's MAC address, learned by ARP;
  - the gateway answers ping on IPv4 and IPv6, and `curl` reaches a fake host's route over
    both, and is refused, dropped and reset as the rules say, through the link's latency;
    `rate=1mbit` makes the medium 100baseTX;
  - `down` makes the link inactive, and macOS lets the IPv4 address go; `up` brings the lease
    back;
  - two adapters run at once, each on a subnet of its own, and `record` captures one;
  - `--metered` puts option 43 in the lease (`ipconfig getpacket`); whether macOS rates the
    network expensive is **unverified**;
  - under `--route domain`, `dig @<gateway>` resolves a fake host, and macOS uses the server
    for nothing else (above);
  - unplug, stopping the daemon, or killing it, takes the interface away within half a
    second, and the Mac's own traffic stays on its own network throughout.
- **VM guest** (Ubuntu 24.04): the adapter is the guest's only network, with
  `--route default --internet nat`. `apt update` works through it. `loss=100` makes it
  fail, and `ready` makes it work again.

### In the probe

`agent-hardware-probe` gets a `network` scenario:

- The browser page follows `navigator.onLine` and the `online` and `offline` events across
  `down` and `up`. This runs in a VM, or with `--allow-default-route` on a CI runner, since
  only a default route changes what the browser thinks.
- The browser page fetches a fake host and a refused host, and reports the status and the
  error.
- A native step checks the lease and the interface on each OS.

The scenario changes the host's networking. So it is tagged, and AGENTS.md's list of
scenarios to mention before running gains it.

### OS-independent tests

`cargo test -p agent-hardware-core -p agent-hardware-usb` covers:

- the far side with recorded frames: a DHCP exchange from dhcpcd's and from Windows'
  requests, DNS, the rules and the portal;
- NTB16 packing against frames captured from `cdc_ncm`;
- the descriptors, checked by `test:unkernel` for byte-for-byte enumeration.

## Risks

- **Cutting off the agent.** This is covered by the `--route` default, DISRUPTIVE, and the
  NAT's pinned sockets. A mistake in the pinning would show as the NAT looping into itself.
  So the NAT closes any socket whose own address is on the adapter's network, and counts
  it.
- **Remembered networks.** Windows keeps a profile per network, and NetworkManager may keep
  a connection per adapter. A stable gateway MAC and subnet keep this to one entry per
  subnet, not one per plug. Removing them at unplug would be a host setting in the sense of
  [Host settings](DESIGN.md#host-settings). It is left out of the first version. On
  Windows, `get` names the network Windows took the adapter's to be (`os.network`), and
  whether Windows knew it from an earlier plug. Windows identifies a network by its default
  gateway's MAC, so under `--route link` and `domain`, where DHCP gives no router, every
  plug is the one shared "Unidentified network" and nothing new is remembered. Under
  `--route default` on Windows 11, a first plug made "Network 4", and a second plug with the
  same subnet got the same network back, with the same id and first-seen time.
  NetworkManager's connections are not reported.
- **Firewall prompts.** A Windows app that listens may raise a firewall prompt for the new
  public network. That is the app's behaviour on a real network too, so it is reported, not
  suppressed.
- **Misuse.** A NIC that answers DNS and HTTP is a small network in a box. Without
  `--internet nat` it reaches only the host it is plugged into, it is never bridged, and it
  never answers HTTPS as another site. So it gives no more than a captive portal on a café
  network does. With `nat`, what is on the network reaches what the daemon's computer
  reaches, its LAN included, as a guest behind slirp or a home router does, but never that
  computer's own loopback, nor a link-local, multicast or broadcast address of its links.

## Phases

1. Built. Core `Lan` (DHCP, ARP, ICMP, DNS, fake hosts, flow rules, conditions, pcapng),
   `ncm.rs`, Linux `usb` and `vm`, the `network` verb, `record`, and `get`. `--route` takes
   all three modes already, `default` behind `--allow-default-route` on the host. Verified
   in an Ubuntu 24.04 guest: systemd-networkd takes the lease, the router advertisement's
   prefix and DNS, resolved answers fake hosts and overrides through the adapter, and `curl`
   is refused, dropped and told unreachable as the rules say. Latency, rate, loss and `down`
   change what the guest sees. In WSL, `cdc_ncm` binds the adapter.
2. Built. Windows `usb`, and the probe scenario. Verified on Windows 11: `UsbNcm` binds it,
   Windows takes the lease and the IPv6 prefix, `Get-NetAdapter` follows `down` and `up`,
   and the probe's network scenario passes (getaddrinfo, TCP, and fetch in Chrome). It
   passes on CI's Linux runner too, where systemd-networkd is given a file through `sudo -n`.
3. Built. The HTTP responder, the captive portal, `--internet nat`, `--route default`, and
   the socket pinning: smoltcp ending TCP, the HTTP responder, `reset-after`, the captive
   portal, the NAT with pinned sockets, and DNS over TCP.
   On Windows 11, curl gets each route's status, headers, delay and body, a 300 KB body
   arrives intact under 40 ms of latency and 2% loss, and `reset-after=50000` gives curl
   exactly 50,000 bytes and a reset. The probe's scenario has Chrome read a route over CORS.
   Its `network-portal` scenario walks the portal through on Windows: the redirect, the API,
   the page's Accept, then NCSI's expected answer. Windows asks DHCP for option 114.
   Under `--route default` on Windows 11, with `--internet nat` and the computer's own
   Ethernet still up, NCSI probes `connecttest.txt` through the adapter, is redirected, logs
   "Hotspot detected" (NCSI event 4038), rates the adapter LocalNetwork, and opens the default
   browser at `http://www.msftconnecttest.com/redirect`: its sign-in window. Chrome did not
   reach the portal from there, for two reasons that a computer with no other network would
   not have. Its "always use secure connections" setting stopped at a warning first, and past
   it, it resolved the name through the Ethernet's DNS and landed on msn.com, where the real
   redirect sends a computer that has the internet. `portal open` then makes NCSI rate the
   adapter Internet. Whether Windows uses option 114's API is not seen: a lookup of
   `portal.<id>.test` may come from the redirect as well.
   `--internet nat` is verified in an Ubuntu 24.04 guest whose own QEMU network is taken
   down, so the adapter is its only way out. resolved resolves through it, curl fetches over
   HTTP and HTTPS, `apt-get update` fetches 6.9 MB at 3.7 MB/s, and a 30 MB download over
   HTTPS runs at 15 MB/s. `drop`, `refuse`, `reset-after` and `latency` apply to the internet
   as to fake hosts. The pinned sockets connect over TCP and UDP on Windows 11 (`Ethernet`, by
   index) and in WSL (`eth0`, by name, unprivileged).
   `--route default --internet nat` on Windows 11 itself: Windows keeps both default routes at
   the same metric and sends traffic both ways, so DNS lookups, `curl` and Claude's own API
   calls went through the NAT, which stayed pinned to `Ethernet` with nothing looped. That
   check found a bug: the Ethernet had no IPv6 route, and IPv6 sockets were left unpinned, so
   they went back into the adapter until the far side refused them as too many. Now a socket
   for an IP version the pinned interface lacks fails as unreachable, and the far side offers
   no IPv6 default router when its way out has no IPv6 (Windows waits out a TCP connection
   that ICMPv6 calls unreachable, so a default route there would only make apps wait).
4. Done. The macOS `tunnel`: the network extension, `Lan`'s IP mode and the tunnel's
   settings, the `tunnel` backend, `setup` activating it, and `build-app.sh
   --tunnel-profile`. The daemon's end is also tested without macOS: a loopback connection
   with the token gets the far side's answers as bare packets, and one without it is
   refused. On a Mac, from a development-signed build, it did all that "macOS" lists under
   [Verification](#verification). That run found one bug: `down` answered before macOS had
   taken the tunnel down, so its envelope still said connected. It now waits, as `unplug`
   does.
5. Linux `tap`, `--metered` across the OSes, and DNS beyond A and AAAA. Built: `--metered`,
   which NetworkManager reads and Windows ignores. DNS beyond A and AAAA needs no resolver
   crate: the NAT relays a query as it came, so MX, TXT and SRV records resolve in the
   guest through it. `tap` is left for later, for the reason under [Linux `tap`](#linux-tap).
6. Done. The macOS `dext`: the DriverKit driver, the `dext` backend, `setup` activating it,
   and `build-app.sh --ethernet-profile`. On a Mac, from a development-signed build, it did
   all that "macOS `dext`" lists under [Verification](#verification). Getting there took the
   kernel's own rules: a kext version for the driver, `allow-any-userclient-access` on the
   driver rather than the app, a restart to replace a running driver, and the I/O Registry
   for the interface's name.

## Open questions

Each one is settled by trying it, as the earlier devices were:

- Does macOS read DHCP option 43 `ANDROID_METERED` on wired networks (`NWPath.isExpensive`)?
  The `dext` adapter's lease carries it. Windows 11 does not: it rates the network
  Unrestricted.
- Can the `dext` adapter give split DNS under `--route domain`, as the tunnel does? macOS
  makes no resolver of a routerless network's DNS server.
- Does Windows use the RFC 8910 API that option 114 gives? It asks for the option.
- Does Windows' sign-in window reach the portal on a computer whose only network is the
  adapter? On one that also has its Ethernet, Chrome resolves through the Ethernet and does
  not (see phase 3).
- Does the packet tunnel coexist with another VPN connected at the same time? Beside
  Tailscale's configuration, disconnected, it works.
- Does the tunnel behave the same from a Developer ID build, and under `--route default`
  with `--internet nat`?

