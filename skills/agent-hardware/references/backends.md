# Backends

A backend is the way a device is made. `--via <backend>` on `plug` picks one. Without it, you
get the best one that works on the host. `status` lists each backend and whether it works. For
each one that doesn't, it gives a `fix`.

## Every OS

### `usb`

The default, where it works. The device is an emulated USB device on a virtual USB
controller. The OS finds it and loads its own driver for it, so apps can't tell it from real
hardware. On Linux this uses the kernel's vhci-hcd. On Windows it uses usbip-win2, which an
administrator has to install. On macOS it is a USB host controller of agent-hardware's own
(`IOUSBHostControllerInterface`), for gamepads and USB sticks only. It works only from an
`AgentHardware.app` signed with a profile that grants
`com.apple.developer.usb.host-controller-interface`, which Apple grants on request. Without
it, `status` says why `usb` is unavailable. It is untested there, so `auto` prefers `iohid` and
`diskimage`, takes `usb` only where they can't (`--model xbox360` and `switch2-pro`), and `plug` warns (`caveat`) when `--via usb` chooses it. There, a stick's `get`
has `block_nodes` and `mount_points`, and `unplug` ejects it first. If macOS takes the
controller down, `send` fails with `DEVICE_GONE` and `get` says why, as `lost`.

- On Linux, `os.missing_module` names a kernel module the device needs but the kernel lacks,
  such as xpad for an Xbox model or `hid-playstation` for a DualSense. Without it, no driver
  takes the device.
- On Windows, `get` shows:
  - `os.instance_id`: the device's PnP instance id.
  - `os.pnp`: the device tree, with each node's driver.
  - `os.com_ports`: a serial port's or GPS receiver's `COMx` name.
  - `os.disks`: a stick's `\\.\PhysicalDriveN` and its drive letters.
- On Linux and Windows a headset is USB only, because it is one device: no other backend can
  give apps a speaker, a microphone and call buttons that belong together. On Windows,
  usbaudio and HidUsb take it under usbccgp, and Windows names its endpoints "Headset
  Earphone" and "Headset Microphone". On macOS `hal` makes its sound half.
- A network adapter is USB on Linux and Windows. Linux's `cdc_ncm` and Windows' `UsbNcm`
  bind it. On macOS it is `dext` or `tunnel`, below.
- A Bluetooth adapter is USB only. Linux's `btusb` and Windows' BthUSB bind it. On Windows it
  is refused while the computer has a radio of its own, since Windows uses one at a time.
- A BLE peripheral has no backend. Its `via` is `bluetooth`: it is in range of an adapter, on
  whatever backend that adapter is.
- On Linux and Windows, a MIDI device is USB only. Linux's snd-usb-audio and Windows'
  usbaudio.sys bind it. macOS uses `coremidi` instead.
- Windows has no driver for USB displays. `plug display --via usb` warns, and nothing draws on
  the display. Use `--via idd` instead.

### `vm`

The same USB device, plugged into a QEMU guest with `--vm <name>`. The guest's own drivers
take it. This is verified with Linux guests. A Windows guest needs `vm start --os windows`, for
hardware that Windows has drivers for. API.md says how to install one.

On Windows hosts, QEMU uses WHPX when the Windows Hypervisor Platform is on (`--accel whpx`).
Otherwise the guest is emulated, and `vm start` gives a `warning`. Under WHPX the guest's CPU
has no VMX or SVM, because WHPX offers guests no nested virtualization.

## Linux

### `pty`

A serial port or GPS receiver as a pseudo-terminal, the same kind socat makes. Its path,
`/dev/pts/N`, is in `os.tty_nodes`. A GPS receiver on it sends NMEA once a second.

- It needs no setup and no kernel module, so it works in containers.
- It has no modem lines, so `signal` fails with `UNSUPPORTED`.
- The kernel forces 8N1 on it. So `observed.line` shows `8N1` whatever the app set.
- `open` and the baud rate are reported the same way as over USB.

### `pulse`

A microphone or speaker in PipeWire (with pipewire-pulse) or PulseAudio. It uses `pactl`,
`pacat` and `parec`, from pulseaudio-utils. It needs no setup and no sound card.

- Apps see a microphone as "agent-hardware Microphone" among inputs. Its feed also shows
  among outputs, as "agent-hardware Microphone (feed)".
- Apps see a speaker as "agent-hardware Speaker" among outputs.
- `os.pulse_source` and `os.pulse_sink` name the device, for `parec --device` or
  `paplay --device`.
- It works where `usb` can't, because there is no vhci-hcd. It also works under WSLg, whose
  sound server is PulseAudio.

### `uinput`

A kernel input device. It is lighter than `usb`, but it reports itself as virtual. It makes
input devices only.

- A touchscreen uses `uinput` by default when the kernel lacks `hid-multitouch`, as WSL's
  kernel does. Over USB, such a kernel would read it as a single pointer, and
  `plug --via usb` warns about that.
- Without `hid-sensor-hub`, as in WSL's kernel, sensors get only a raw HID node, and `plug`
  warns. Plug them with `--vm` into a guest that has IIO sensor drivers.
- A gamepad with `--battery` is refused, because evdev has no battery events. Over `usb`,
  WSL's kernel has no HID battery support either: plug it with `--vm` into a guest.
- A gamepad `--model` is a USB device, so uinput refuses it. WSL's kernel has none of the
  models' drivers (xpad, `hid-playstation`, `hid-nintendo`, `hid-steam`): plug them with
  `--vm` into a guest whose kernel has them.
- A display needs the `gud` driver (Linux 5.13 or later, in Ubuntu's `linux-modules-extra`).
  WSL's kernel has none. The display is found, but nothing draws on it, and `plug` warns. Plug
  it with `--vm` instead.

## Windows

### `sendinput`

A keyboard or mouse as input sent with Windows' `SendInput`. It needs no driver and no
administrator. `plug keyboard` and `plug mouse` fall back to it when usbip-win2 is missing,
or when the daemon can't attach USB devices (it is not elevated and the broker isn't set up).

It is not a device, and `plug` warns about what that means:

- Windows marks the input as injected. Raw Input shows no device behind it.
- Windows of elevated apps ignore it, unless agent-hardware runs elevated too.
- Several plugged keyboards or mice share one input stream. If one holds Shift, they all do.
- It doesn't work while the session is locked or the secure desktop is showing. Commands then
  fail with `PERMISSION_DENIED`.

`type` uses the layout of the window in front, AltGr included. `observed.injected` counts the
inputs sent. A keyboard's `observed.leds` are the system's lock key states. A mouse's
`observed.cursor` is the pointer position, in physical pixels.

### `pointer`

A touchscreen or pen as a synthetic pointer device, on Windows 10 1809 or later. It is the
fallback without a driver for those two kinds.

- It has ten fingers, and pen pressure, tilt, hover, barrel button and eraser.
- It maps onto the primary display.
- It has the same warning and limits as `sendinput`.
- `observed.screen` is the primary display's size, in physical pixels.

### `com0com`

A serial port or GPS receiver as one end of a com0com null-modem pair. Apps open the other
end, which `os.com_ports` names.

- Bytes and breaks go through. So do the app's DTR and RTS, shown in `observed.dtr` and
  `observed.rts`.
- The app's baud rate and framing don't go through.
- Framing, parity and overrun errors can't be sent, so they fail with `UNSUPPORTED`.
- On a pair that com0com's own installer made, `dcd` and `dsr` move together, `ri` stays off,
  and `observed.open` is null.
- On a pair that `setup` made, each line has its own wire, and `open` is reported.

### `dshow`

A camera as a DirectShow source, registered for the current user only. It needs no driver and
no administrator.

- Apps that list DirectShow cameras see it: browsers, Zoom, Teams, OBS, and ffmpeg with
  `-f dshow`.
- The Camera app and other apps that use only Media Foundation don't see it. Use `mf` for
  those.
- An app that is already running may need a restart to see the camera.
- It has one size and frame rate. It offers YUY2, RGB32 and RGB24.
- `observed.streaming`, `observed.viewers` and `observed.frames_delivered` show who is
  watching. `viewers` lists each app's pid and format.
- `os.clsid` and `os.friendly_name` identify the camera.
- On Windows on Arm, it reaches only Arm64 apps.

### `mf`

A Media Foundation virtual camera, on Windows 11. Every app sees it, the Camera app included.

- It needs a one-time registration as administrator. `setup` does it, and `status` says when
  it is missing. After that, the daemon needs no administrator.
- Apps list it as "<name> Windows Virtual Camera". It offers NV12 and YUY2, at the plugged size
  and frame rate.
- Windows asks the user for permission under Settings > Privacy > Camera. If the user says
  no, commands fail with `PERMISSION_DENIED`.
- `observed.streaming`, `format` and `frames_delivered` show an app using it.
- At most eight can be plugged at once.

### `cable`

A microphone or speaker on a virtual audio cable you installed, such as VB-CABLE, its A–D
versions, or Virtual Audio Cable.

- Apps pick the endpoint that `os.select` names. For a microphone it is the cable's recording
  half ("CABLE Output"). For a speaker it is the playback half ("CABLE Input").
- A clip plays only while an app records.
- A recording holds only what apps played. It can be a few tens of milliseconds short, where
  the cable resynchronizes.
- Each cable carries one device. When every cable is in use, `plug` fails with
  `BACKEND_UNAVAILABLE`.
- Volume, mute and the default devices are left to Windows.
- Windows adds no effects to a cable's sound, unlike a USB microphone's (see devices.md).

### `idd`

A display as a monitor on agent-hardware's Indirect Display driver.

- `setup` installs the driver. Test signing stays off.
- Plugging needs an elevated daemon, or the broker.
- `os.display` gives its `\\.\DISPLAYn` name, position and size.
- `screenshot`, `record` and `observed` work as for a USB display.
- The mouse pointer is drawn into its picture.

## macOS

### `pty`

The only backend for serial ports and GPS receivers. It works as on Linux, except that
`observed.line` shows what the app set. `signal` fails with `UNSUPPORTED`.

### `diskimage`

A USB stick as a raw disk image, attached as a removable disk. Finder mounts it.

- `os.block_nodes` (`/dev/diskN`), `os.mount_points` and `os.image` say where it is.
- `observed` has `mounted`, `ejected`, and the bytes read and written.
- `unplug` detaches it, by force if an app holds it open.
- If a daemon dies, the next one detaches its images.

### `cgvirtual`

A display as a CoreGraphics virtual display. It is placed to the right of the other displays.
It never becomes the main display unless you ask.

- `os.display_id` and `os.bounds` say where it is.
- `screenshot`, `record` and `observed` work as for a USB display. `observed` has the mode,
  `on`, `main`, `mirrors` and update counts.
- These need the Screen Recording permission for the terminal or app that runs
  agent-hardware. `status` warns if it is missing.

### `cgevent`

A keyboard or mouse as events posted into the system's event stream. It needs the
Accessibility permission, and `status` says where to grant it.

- It is not a device. `plug` warns that apps reading devices directly see nothing. That
  includes Chrome's raw pointer lock (`unadjustedMovement`).
- `type` follows the host's input source for the US layouts and Apple's `-PC` layouts. For
  other layouts it refuses, unless you pass `--layout`.
- `observed.posted` counts the events. A mouse's `observed.cursor` is the pointer position.

### `hal`

A microphone or speaker from agent-hardware's audio plug-in. `sudo agent-hardware setup`
installs the plug-in. That restarts coreaudiod, so sound stops for a moment.

A headset is a microphone and a speaker of the plug-in, of one name. It has no call buttons
and no battery: `plug` warns, and `press` fails with `UNSUPPORTED`.

- Apps list the device by the name it was plugged with.
- `os.uid` is its CoreAudio UID. `host audio` and `--default` use it as the endpoint id.
- A clip plays only while an app records. `observed.ms_starved` counts the time the reader got
  nothing.
- A recording holds only what apps played.
- If the daemon is killed, its devices go away within five seconds.
- If coreaudiod restarts, the daemon adds its devices again and makes them the defaults they
  were. `observed.readded` counts this.

### `iohid`

Keyboards, mice, gamepads, touchscreens, pens, security keys, sensors and batteries as HID
devices. They send the same reports as over USB. A gamepad `--model` of a PlayStation or
Switch pad works (devices.md says how far). The Xbox Series and Elite 2 are as they are over
Bluetooth, since their wired protocol is not HID. `xbox360` and `switch2-pro` are refused.

It works only from an `AgentHardware.app` (built by `packaging/macos/build-app.sh`) signed with
a profile that grants `com.apple.developer.hid.virtual.device`. Apple grants that only to
development builds, so released apps don't have it. Then `status` says why `iohid` is
unavailable. Keyboards and mice use `cgevent` instead, and the other kinds fail with
`BACKEND_UNAVAILABLE`.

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

### `cmio`

A camera from agent-hardware's camera extension. Apps list it as "agent-hardware Camera 1" or
"2", which `os.name` shows. `--name` can't rename it.

It works only once the extension is active. That needs three things:

1. An `AgentHardware.app` signed with a profile that grants System Extensions.
2. Its `sudo ... setup` run, which copies the app to /Applications.
3. The extension allowed in System Settings.

`status` says which is missing. When `setup` replaced an earlier version, the new extension
starts at the next restart, and `status` says to restart the Mac.

- Apps pick 640x480, 1280x720 or 1920x1080, at 30 fps. Frames are fitted to that size.
- `observed.format` and `observed.viewers` show what apps chose.
- Two cameras can be plugged at once. A third fails with `BACKEND_UNAVAILABLE`.

### `ifd`

A smart card in one of two readers, "agent-hardware Reader 1" and "2". They come from
agent-hardware's reader driver. `sudo agent-hardware setup` installs the driver and lists the
readers in /etc/reader.conf. The readers stay there, empty, while no card is plugged.

- The card is the same PIV card as over USB.
- macOS makes a token of it. `security list-smartcards` lists it, and its identity appears in
  the keychain. So apps can sign with it as with a YubiKey, and macOS asks for the PIN.
- `card insert` and `card remove` work.
- When the daemon exits, it takes its cards out.
- A third card fails with `BACKEND_UNAVAILABLE`.

### `network`

The only backend for printers and scanners on macOS. They are the same IPP Everywhere printer
and eSCL scanner as over USB, on a localhost port, announced with Bonjour on this Mac only:
`_ipp._tcp` with AirPrint's `_universal` for a printer, `_uscan._tcp` for a scanner. Nothing
off the Mac can reach them. Image Capture and Preview scan from the scanner.

- `os.port` and `os.uri` say where it listens. `os.bonjour` is the name it is announced by,
  and `os.queue` the CUPS queue `plug` added for it with `lpadmin`.
- Adding the queue takes the `_lpadmin` group, which every admin has. Without it,
  `os.queue_note` says so. The printer is still announced, and `lp -d <queue>` still prints.
- `jobs`, `printer`, `load`, `scans`, `scanner` and `observed` work as over USB, without
  the raw interface and the USB port status. `observed.connections` counts the HTTP
  connections. A scanner's `os.escl` is its eSCL address.
- When the daemon exits, the announcement and the port go at once. A killed daemon's queue
  stays until the next `plug printer` deletes it.

### `dext`

The first backend for network adapters on macOS. The adapter is an Ethernet interface
(`enN`) of agent-hardware's DriverKit driver, configured by macOS as a USB adapter is: DHCP
and the router advertisement. The network behind it is the same as over USB.

It works only once the driver is active:

1. A development build of `AgentHardware.app`, with `--ethernet-profile`: the driver's
   entitlements are development-only, so release builds have none.
2. Its `sudo ... setup` run, which activates the driver.
3. The driver allowed in System Settings > General > Login Items & Extensions > Driver
   Extensions.

`status` says which is missing, and says so when an earlier build of the driver still runs
until the Mac restarts.

- `os.interface` is the `enN`, `os.mac` its MAC address, and `os.addresses` what macOS
  gave it. `observed.lease` is the DHCP lease, as over USB.
- `observed.driver` counts frames the driver dropped (`tx_dropped`, `rx_dropped`) and those
  waiting for the stack (`rx_waiting`).
- `down` makes the link inactive, as a cable pulled out does; macOS lets the lease go.
- Several adapters can run at once, each on a subnet of its own.
- Without `--mac`, an adapter takes the first free one of a few MAC addresses
  (`02:41:48:ee:00:NN`), whatever its id or session. macOS lists each in System Settings >
  Network ("Ethernet Adapter (enN)") and keeps it after unplug, for the next adapter in that
  slot. `teardown` forgets them.
- While the screen is locked, macOS names no interface it has not seen before: a new
  `--mac`, or a slot never used, is PERMISSION_DENIED then.
- Under `--route domain`, macOS keeps the network's DNS server but uses it for no lookup:
  names resolve only when asked of the gateway itself. Use `tunnel` for that.
- When the daemon exits, even when killed, the adapter goes.

### `tunnel`

The other backend for network adapters on macOS, in any signed build. The adapter is
a packet tunnel of agent-hardware's network extension: a VPN, "agent-hardware network", on a
`utunN` interface. The network behind it is the same as over USB.

It works only once the extension is active, as for `cmio`:

1. An `AgentHardware.app` built with `--tunnel-profile`, signed with profiles that grant
   System Extensions and Network Extensions.
2. Its `sudo ... setup` run, which activates the extension.
3. The extension allowed in System Settings, and on the first plug, the VPN configuration.
   `plug` waits up to 120 seconds for that answer, so someone must be at the Mac.

`status` says which is missing.

- `os.interface` is the `utunN`, and `os.settings` the addresses, routes and DNS the tunnel
  gives the host (`.100` and `::100`; there is no DHCP).
- `observed.tunnel.status` is the VPN's state, and `extension_connected` whether the
  extension is connected to the daemon. `observed.lease` is null.
- `down` disconnects the VPN, and `up` connects it again. Apps see a VPN go away, not a cable.
- One tunnel runs at a time on the Mac, from any session. A second plug is
  `BACKEND_UNAVAILABLE`.
- macOS lets only the build that saved the VPN configuration start it. After switching
  between a development build and a release, `plug` replaces the configuration, and macOS
  asks again to allow it.
- When the daemon exits, even when killed, the tunnel goes.

### `coremidi`

The only backend for MIDI devices. Each port is a CoreMIDI virtual source and destination,
which apps list as an instrument's ports. It needs no setup.

- `os.endpoints` gives each port's source and destination with the name apps list
  (`name`, or `name Port N` with more than one port) and the `unique_id` they remember it
  by. The id stays the same from session to session.
- `observed.sent` counts the messages handed to CoreMIDI. It has no `pending` or
  `delivered`: a message goes to the apps that have the port open at that moment, and is
  lost when none has. Open the port in the app before you send.
- When the daemon exits, even when killed, its ports go away.

## Preparing a machine

These four commands change the host. Run them only when the user asks. Add `--print` to any of
them to see what it would do without changing anything.

### `install`

`install` lists the tools that backends and commands use, such as ffmpeg, QEMU, usbip-win2,
pcscd and ipp-usb. For each, it says whether it is installed and how to install it.

`install <name>...`, or `install all`, installs them with the OS's package manager:

- Linux: apt-get, dnf or pacman, as root.
- Windows: winget. An installer may show a UAC prompt.
- macOS: Homebrew, as you. Never with sudo.

Some tools are special:

- com0com has no package. `install com0com`, run as administrator, downloads its signed build.
  It runs the installer only if the zip and the installer match SHA-256 hashes pinned in
  agent-hardware. `details.results[].stages` shows each step.
- VB-CABLE's licence leaves installing it to the user. It is listed in `details.by_hand`, and
  the command fails with `UNSUPPORTED`.

If a package manager fails, the command fails with `INSTALL_FAILED`. The last lines of its
output are in `details.results`.

Afterwards, open a new shell, so PATH is updated. Then run `stop`, so the daemon sees the new
tools.

### `setup`

`setup` makes agent-hardware's own changes to the host. Run it with `sudo` on Linux and macOS,
and as administrator on Windows.

- Linux: `usb` and `uinput` need it once. `pty` and `pulse` don't. A kernel that can't load
  modules (a Firecracker microVM's, for example) has only its built-in drivers. Without
  `uinput` and `vhci-hcd` there, setup refuses with `BACKEND_UNAVAILABLE`, and the `fix`
  points to a QEMU guest (`vm start`, then `plug --vm`).
  In a cloud sandbox, `pty` and `pulse` work almost everywhere, and `uinput` and `usb` often
  don't. API.md's "Cloud sandboxes" section has a matrix by provider.
- macOS: it installs the audio plug-in and the reader driver. From an `AgentHardware.app`, it
  also activates the camera extension, and the network extension and the Ethernet driver
  where the app has them.
- Windows: its `steps` are to wire a com0com pair for `signal`, register the `mf` camera,
  install the `idd` display driver, and install the `agent-hardware-broker` service.

Each step runs only when it is needed and possible. `skipped` says why a step didn't run, and
`fix` says what to do. Setup never turns on test signing.

On Windows, the broker attaches `usb` devices and creates `idd` displays for the user who ran
setup. So that user's daemons need no administrator. `status` shows it as `platform.broker`.
Without the broker, those two backends need the daemon to run elevated: run `stop`, then run
agent-hardware from an elevated shell.

### `uninstall`

`uninstall` lists the packages that `install` added. `install` records only packages that
were missing before it ran. The record is a ledger file:

- Linux: `/var/lib/agent-hardware/ledger.json`
- Windows: `%LOCALAPPDATA%\agent-hardware\ledger.json`
- macOS: `~/Library/Application Support/agent-hardware/ledger.json`

`uninstall <name>...`, or `uninstall all`, removes them. A name that isn't recorded is
refused with `INVALID_ARGS`, because that package is the user's.

On Linux, the removal uses dpkg, rpm or `pacman -R`. These refuse to remove packages that
others depend on. The command then fails with `INSTALL_FAILED`, and the package stays
recorded.

### `teardown`

`teardown` undoes `setup`. Run it with sudo, or as administrator on Windows.

- On Linux it removes the udev rules, the modules list, the polkit rule, the `agent-hardware`
  group and the libccid entry.
- On Windows it removes the broker, the com0com pairs setup added, the `mf` registration, and
  the display driver with its test certificate.
- On macOS it removes the audio plug-in and the reader driver, deactivates the app's
  extensions and Ethernet driver, and forgets the network services macOS kept for the
  Ethernet adapters (`ethernet_services`).
- Packages stay installed, and test signing stays as it is.

Run `stop` first, so no device is plugged while its backend is removed.
