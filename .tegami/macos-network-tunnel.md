---
packages:
  agent-hardware: minor
---

### Network adapters on macOS, as a packet tunnel

`plug network --via tunnel` makes the network adapter on macOS a packet tunnel of agent-hardware's new network extension, a NetworkExtension system extension: a VPN, "agent-hardware network", on a `utunN` interface. The network behind it is the same as on Linux and Windows, run by the daemon. The tunnel carries IP packets, so the tunnel's settings give the host its addresses (`.100` and `::100`), and `--route` becomes routes and DNS: the subnet only, `<id>.test` names too, or the default routes and every name. `get` names the interface and the settings. `down` disconnects the VPN and `up` connects it again, and the tunnel goes when the daemon does. `--metered` and `--mac` are UNSUPPORTED there, macOS runs no captive-portal check on a VPN, and one tunnel runs at a time. It needs an `AgentHardware.app` built with `build-app.sh --tunnel-profile`, signed with provisioning profiles that grant Network Extensions, and its `setup`, which now activates the network extension beside the camera extension. It is verified on macOS 27.2 from a development-signed build: addresses, ping, fake hosts and the rules over IPv4 and IPv6, DNS under `--route domain`, `down` and `up`, and the tunnel going with the daemon. `plug` on macOS now also picks a subnet clear of the Mac's own routes.

`plug network --via tunnel` waits for a tunnel that is still disconnecting, such as that of a daemon that just stopped, instead of refusing it as busy. The probe's network scenarios now run on macOS, on `dext` and `tunnel`.
