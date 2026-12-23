# Development builds on macOS

Some macOS backends need entitlements that Apple grants only to development builds, or has
not granted yet. Releases leave them out: their `status` does not list them, and `plug` does
not use them. A development build of `AgentHardware.app` has them. CONTRIBUTING.md, under
"macOS", says how to build one. It runs only on the Macs its provisioning profile lists.

| `--via` | Kinds | Needs |
|---|---|---|
| `dext` | network | DriverKit, DriverKit Family Networking and Allow Any UserClient on the Ethernet driver's own profile, development only (`build-app.sh --ethernet-profile`) |
| `usb` | gamepad, storage | USB Host Controller Interface, which Apple has not granted yet. Untested |

Without them, a release has network adapters as a packet tunnel (`tunnel`), and no `xbox360` or
`switch2-pro` gamepad outside a VM.

## `dext`

Network adapters as an Ethernet interface (`enN`) of agent-hardware's DriverKit driver,
configured by macOS as a USB adapter is: DHCP and the router advertisement. The network
behind it is the same as over USB. `auto` picks it over `tunnel`.

It works only once the driver is active:

1. A development build of `AgentHardware.app`, with `--ethernet-profile`.
2. Its `sudo ... setup` run, which activates the driver and reports it as `ethernet_driver`.
3. The driver allowed in System Settings > General > Login Items & Extensions > Driver
   Extensions.

`status` says which is missing. A new build of the driver replaces a running one only at the
next restart, and `status` says so until then.

- `os.interface` is the `enN`, `os.mac` its MAC address, and `os.addresses` what macOS
  gave it. `observed.lease` is the DHCP lease, as over USB.
- `observed.driver` counts frames the driver dropped (`tx_dropped`, `rx_dropped`) and those
  waiting for the stack (`rx_waiting`).
- `down` makes the link inactive, as a cable pulled out does; macOS lets the lease go.
- Several adapters can run at once, each on a subnet of its own. `--mac` and `--metered`
  work.
- Without `--mac`, an adapter takes the first free one of a few MAC addresses
  (`02:41:48:ee:00:NN`), whatever its id or session. macOS lists each in System Settings >
  Network ("Ethernet Adapter (enN)") and keeps it after unplug, for the next adapter in that
  slot. `teardown` forgets them, or alone, `sudo agent-hardware __forget-ethernet`, for
  adapters not plugged now.
- While the screen is locked, macOS names no interface it has not seen before: a new
  `--mac`, or a slot never used, is PERMISSION_DENIED then.
- Under `--route domain`, macOS keeps the network's DNS server but uses it for no lookup:
  names resolve only when asked of the gateway itself. Use `tunnel` for that.
- When the daemon exits, even when killed, the adapter goes.

## `usb`

Gamepads and USB sticks as the USB devices Linux and Windows get, on a USB host controller of
agent-hardware's own. It waits on Apple, and no Mac has run it yet. `auto` takes it only
where `iohid` and `diskimage` can't, and `plug` warns that it is untested. A stick's `get`
has `block_nodes` and `mount_points`, and `unplug` ejects it first. If macOS takes the
controller down, `send` fails with DEVICE_GONE and `get` says why, as `lost`.
