# Development builds on macOS

Some macOS backends need entitlements that Apple grants only to development builds, or has
not granted yet. Releases leave them out: their `status` does not list them, and `plug` does
not use them. A development build of `AgentHardware.app` has them. CONTRIBUTING.md, under
"macOS", says how to build one. It runs only on the Macs its provisioning profile lists.

| `--via` | Kinds | Needs |
|---|---|---|
| `iohid` | keyboard, mouse, gamepad, touchscreen, pen, security-key, sensors, battery | HID Virtual Device, which Apple grants to development profiles |
| `dext` | network | DriverKit, DriverKit Family Networking and Allow Any UserClient on the Ethernet driver's own profile, development only (`build-app.sh --ethernet-profile`) |
| `usb` | gamepad, storage | USB Host Controller Interface, which Apple has not granted yet. Untested |

Without them, a release has these on macOS:

- keyboards and mice as posted input (`cgevent`), not as devices;
- the headset's sound only (`hal`), without call buttons or battery;
- no gamepad, touchscreen, pen, security key, sensors or battery;
- network adapters as a packet tunnel (`tunnel`).

## `iohid`

Keyboards, mice, gamepads, touchscreens, pens, security keys, sensors and batteries as HID
devices. They send the same reports as over USB. `auto` picks it over `cgevent` for keyboards
and mice.

- `observed.reports_sent` counts the reports IOKit accepted.
- macOS has no touchscreen support and no sensor API. A touchscreen or sensor hub reaches only
  apps that read HID devices directly.
- macOS treats a battery as a UPS (see `pmset -g ps`). Chrome's Battery Status API ignores
  it.
- An unplugged UPS becomes the Mac's power source. macOS alerts that it runs on UPS power and
  applies its UPS settings. These often include sleeping after a minute idle (see
  `pmset -g ups`).
- A pen points, hovers and draws on the main display. But apps read its pressure and tilt as
  0.

Gamepad models:

- `auto` picks `iohid` for a `--model` with a HID form. `xbox360` and `switch2-pro` have
  none, so they need a VM (or `usb`, below).
- The PlayStation and Switch pads: the GameController framework, which Chrome and games use,
  takes each for the real controller (`GCDualSenseGamepad`, `GCDualShockGamepad`, a Switch
  Pro Controller). It names buttons by place, so `b` on the Switch pad is its "A Button".
  macOS sets the lightbar and player LEDs when the pad connects, and `get` shows them. The
  Switch pad's sticks have a real one's dead zone: half a push reads about 0.44. The
  DualSense Edge and the Steam Controller are untested.
- The Xbox Series and Elite 2 pads are what they are over Bluetooth, since their wired
  protocol is not HID: 045e:0b13 and 045e:0b05, unless `--vendor-id` and `--product-id` say
  otherwise, and `get` shows `protocol` `xbox-bluetooth-hid`. GameController takes each for
  the real controller, with every control (the Series' `share` and the Elite's paddles too),
  and drives the rumble of both grips and both triggers, which `get` shows. Their sticks have
  a dead zone: half a push reads about 0.44. The Xbox button opens the Games app, as a real
  one's does, and apps do not see it.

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
