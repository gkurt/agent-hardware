---
packages:
  agent-hardware: minor
---

### Network adapters on macOS, as Ethernet adapters of a DriverKit driver

`plug network --via dext` makes the network adapter on macOS what Linux and Windows get: an Ethernet interface, `enN`, of agent-hardware's new DriverKit driver, an `IOUserNetworkEthernet`, which macOS configures as it would a USB adapter's, with DHCP and the router advertisement. `auto` picks it before `tunnel`. `--mac` and `--metered` work, several adapters run at once, `down` makes the link inactive as a pulled cable does, `rate=` sets the medium macOS reports, and the adapter goes when the daemon does, even when killed. `get` names the interface and its addresses, and counts what the driver dropped. macOS lists each adapter in System Settings > Network as a new Ethernet service and keeps it after unplug; under `--route domain` it keeps the network's DNS server but uses it for no lookup, since the network has no router. The driver's entitlements are development-only, so it is in development builds of `AgentHardware.app` only: `build-app.sh --ethernet-profile` builds it in (it needs Xcode's DriverKit SDK), and `setup` activates it beside the extensions and reports it as `ethernet_driver`. A new build of the driver takes over from a running one at the next restart, and `status` says so until then. Verified on macOS 27.2 from a development-signed build: the lease, ping, fake hosts and the rules over IPv4 and IPv6, `down` and `up`, two adapters at once, `record`, and the adapter going with the daemon.
