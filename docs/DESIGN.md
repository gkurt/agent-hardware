# agent-hardware design

agent-hardware lets an AI agent plug virtual peripherals into a computer and drive them in
real time. It sits beside two sibling tools:

| | acts through | good for |
|---|---|---|
| agent-browser | Chrome DevTools Protocol | web pages |
| agent-desktop | OS accessibility trees | native app UI |
| **agent-hardware** | **virtual devices the OS treats as hardware** | anything that reads a device: games, camera and mic apps, device hotplug, serial tools, raw input |

agent-desktop and agent-browser can *inject* input wherever an injection API exists.
agent-hardware fills in where none does (a camera, a microphone, a USB drive, a serial
port) and where injection is detectably different from a device (raw input, device
enumeration, hotplug events, anti-automation checks in test builds).

## Principles

Taken from agent-desktop and kept on purpose:

1. **One JSON envelope per command**: `{version, ok, command, data | error}`. Errors carry
   a stable `code`, a `disposition.retry` of `safe`/`unsafe`, an optional `fix` (what to
   run), and `details`. Agents branch on codes, never on messages.
2. **No model inside.** The agent's loop decides; this tool does exactly what it is told.
3. **Observe, act, re-observe.** `get` reports what a device sent and what the OS told it
   (keyboard LEDs, rumble later); the agent checks the app with its other tools.
4. **Secrets stay out of argv**: `type --stdin`.
5. **Platform adapters behind one trait** (`Backend`, the equivalent of agent-desktop's
   `PlatformAdapter`), one crate per OS, chosen at compile time.
6. **Self-documenting for agents**: `skills get` serves the guide; `status` says what
   works here and what to run for what doesn't.

What agent-hardware adds:

7. **A daemon per session.** A virtual device lives exactly as long as the process that
   holds it, so devices can't belong to a short-lived CLI process. The CLI is a thin client
   that starts the daemon on first use (as agent-browser does) and sends it one request per
   connection over a 0600 Unix socket. If the daemon dies, the OS removes its devices (the
   uinput fd and the USB/IP socket close), so devices never leak.
8. **State lives in core, not in backends.** The daemon applies every `InputEvent` to the
   device's `State` and only then hands both to the backend, committing the new state only
   if the backend succeeded. `get` reports the same state whichever backend renders it.
9. **Holding is first class.** agent-desktop refuses `key-down` without a daemon; here
   `hold`/`release` just work, because the daemon holds.
10. **Honest by default.** Product names start with "agent-hardware", serial numbers start
    with `AH`, and uinput devices report `BUS_VIRTUAL`. Overriding these is possible
    (`--name`, `--vendor-id`/`--product-id`) for testing apps that filter on them, but it is
    never the default. Virtual cameras and USB emulation can be misused (KYC bypass,
    BadUSB); this project is for testing and sandboxes.

## Fidelity tiers

Each device kind can come from more than one backend. Higher tiers look more like real
hardware and work for more OSes, but need more setup.

| tier | `--via` | what the OS sees | where |
|---|---|---|---|
| 1. native virtual device | `uinput`, `pty`, `pulse` (Linux); `dshow`, `mf`, `cable`, `com0com`, `idd`, `sendinput`, `pointer` (Windows) | a kernel or OS-API virtual device, or injected input | the OS itself |
| 2. **standard USB device** | `usb` | a USB device on a (virtual) host controller, bound to the OS's own class driver | any OS with a USB/IP client |
| 3. VM | `vm` (`--vm <name>`) | our USB device on the guest's xHCI controller, through QEMU's USB redirection | QEMU guests: Linux (verified), Windows (untested) |

### Tier 2: standard USB over USB/IP

`agent-hardware-usb` emulates USB devices in userspace, byte for byte: device and
configuration descriptors, standard and class control requests, and interrupt, bulk and
isochronous endpoints. It speaks the USB/IP protocol, so any USB/IP *client* can attach it:

- **Linux**: `vhci-hcd`. No `usbip` tool and no network. The daemon makes a socket pair,
  hands one end to the kernel by writing `"<port> <fd> <devid> <speed>"` to
  `/sys/devices/platform/vhci_hcd.0/attach`, and serves the other. The kernel enumerates the
  device and binds `usbhid`, `uvcvideo`, `snd-usb-audio`, `usb-storage` or `cdc_acm`.
- **Windows**: usbip-win2's client, or a VM's USB redirection. Same engine, so the same
  devices. usbip-win2 has no way to take a socket, so the daemon listens on a loopback port
  of its own per device, answers the client's OP_REQ_IMPORT as a USB/IP host would
  (`usbip_net`), and runs `usbip attach` against it; see [Windows](#windows).
- **macOS**: no USB/IP client, so its devices are the OS's own virtual ones; see
  [macOS](#macos).

Only the class implementations are new work per device kind; the transport, enumeration
and URB plumbing are shared. A USB/IP host controller does not time isochronous transfers
(nothing on a socket has a bus clock), so the server does: each isochronous endpoint has a
clock, and a transfer of `n` packets completes `n` packet times after the one before it,
which keeps an audio stream at exactly its nominal rate.

Standard classes need no driver on any OS: HID, UVC (camera),
UAC (audio), CDC-ACM (serial), MSC (storage), CCID (smartcards), plus FIDO (HID). Displays
are the exception: USB has no display class, and GUD (Generic USB Display, a vendor
protocol with a driver in Linux since 5.13) is the one any stock kernel binds.

### Tier 3: VMs

`agent-hardware vm start <image>` boots a QEMU guest: q35, KVM when `/dev/kvm` is usable
(TCG otherwise, with a warning), an xHCI controller, a virtio-serial channel for the guest
agent, a QMP control socket, and the console logged to a file. The daemon is QEMU's parent,
and on Linux QEMU gets `PR_SET_PDEATHSIG`, so a guest never outlives its session. The image
stays unchanged unless `--persist` (QEMU's `snapshot=on` overlay). By default a small FAT
volume labelled `CIDATA` is attached: cloud-init's NoCloud seed, which makes a stock cloud
image create an `agent` user and install `qemu-guest-agent` on first boot.

`plug <kind> --vm <name>` builds the same class function as `--via usb` (`UsbFunction`) and
serves it with usbredir, the protocol of QEMU's `usb-redir` device (spice's
`usbredirproto.h`): the daemon listens on a socket, adds a QMP `chardev-add` that connects
to it and a `device_add usb-redir` on the guest's xHCI bus. The guest enumerates the device
on its own USB stack and binds its in-box driver, so a Windows guest should get
real-looking hardware with no driver signing on our side (not yet tried). Unlike USB/IP, usbredir carries configuration
and alternate-setting changes as their own packets, and interrupt and isochronous IN data
is pushed by the device once the guest starts an endpoint; the server paces isochronous IN
packets by the device's packet time, as the USB/IP server does. QEMU's xHCI support needs
64-bit packet ids, 32-bit bulk lengths and endpoint max-packet info, all offered. The
controller gets 15 USB 2 root ports (`p2=15`; QEMU's default is 4): past the root ports
QEMU adds a full-speed hub by itself, and a high-speed camera behind it is too slow to
stream.

`vm exec` is the guest agent's `guest-exec`; `vm screenshot` is QMP `screendump` (PNG);
`vm wait` polls `guest-sync-delimited` until the agent answers. Verified with an Ubuntu
24.04 guest, all fourteen devices at once: keyboard (key events in the guest's input layer), USB
stick (mounted and written by the guest), serial port (a conversation with a program in the
guest), camera (`v4l2-ctl` captures 30 frames at 15 fps in the fed color), microphone
(`arecord` hears the fed tone at its pitch and level, in real time), touchscreen
(hid-multitouch switches it to multi-touch and tracks each contact), pen (pressure and tool
through hid-generic), security key (getInfo over the guest's hidraw), speaker (`aplay`'s
tone recorded sample-exact, the guest's mixer volume applied), GPS receiver (NMEA read from
the guest's tty), sensors (IIO accelerometer and light values through hid-sensor-hub),
battery (the charge through hiddev, as UPower reads a UPS) and smart card reader (pcscd,
libccid and OpenSC make a PKCS#11 signature that verifies against the card's certificate)
and display (gud's framebuffer console, then pixels written to its fbdev and modetest's
pattern at a mode it set, each read back exactly in a screenshot, and a recording through
that mode change decoded back to both pictures at the native size, then weston's desktop
with a terminal running what the USB keyboard typed, then a second display and mutter
laying the two out, one turned and offset, which the USB mouse's pointer crossing between
them shows in their screenshots), and every character of the six keyboard layouts `type`
knows, read back through the guest's XKB with its Compose rules. One difference from the host:
a recording ends with about 120 ms of silence after the sound, the URBs snd-usb-audio had
queued, which QEMU's xHCI sends where vhci-hcd drops them. Next: QEMU's own
emulated devices (swtpm, multiple displays) as more `--vm` kinds, and a Windows guest in CI.

### In a web page: unkernel

[unkernel](https://github.com/pithings/unkernel) is a Linux kernel compiled to WebAssembly,
booted in a browser tab. The website's `/unkernel` page (`site/src/unkernel/`) plugs
agent-hardware's devices into it, the same `UsbFunction`s, compiled to wasm by
`agent-hardware-wasm`. unkernel's USB host controller (kwusb) takes any object with WebUSB's
`USBDevice` methods, so each control and bulk transfer goes to the class function and the guest
enumerates the device from its descriptors; `hiddenClasses: []` lets through the HID, audio,
video, mass storage and smart card interfaces kwusb hides by default, as WebUSB does. The root
hub has 8 ports, so at most 8 devices at once. Each is attached at its own speed: kwusb would
derive it from the descriptors, and takes a USB 2.0 device with only small interrupt endpoints
(a keyboard) for high speed. `site/test/unkernel.ts` plugs every kind into the guest from Node
and checks that Linux read its descriptors byte for byte (sysfs `descriptors`), configured it
and logged no error: enumeration by a real USB stack on any OS, with no root, driver or VM.

The guest kernel has no USB class drivers (no usbhid, uvcvideo, snd-usb-audio, usb-storage or
cdc-acm), so what a device does also goes to unkernel's paravirtual device for it, computed by
the same code: `State::apply` and the keymap give kwinput's key codes and pointer motion
(`/dev/input`), `Pattern::render` the camera's frames (kwcam, `/dev/video0`), `Player` the
microphone's samples (kwsnd's capture, `/dev/dsp`), `gps::sentences` the receiver's epochs
(kwserial, `/dev/ttyACM1`), and the stick's `MemStore` is also the guest's kwblk disk
(`/dev/wda`). The speaker is measured from kwsnd's playback; the serial port is kwserial's
`/dev/ttyACM0`. The gamepad, security key, sensors, battery, smart card reader and display have
no unkernel device and are enumerated only. In the guest, `agent-hardware` is a host command
(a JavaScript function unkernel runs as a guest program) that takes a subset of the CLI's
commands and prints envelopes with core's error codes.

A page has no threads and std has no clock on `wasm32-unknown-unknown`: the USB crate reads
time through `web-time` (std's on every other target), and the GPS receiver and sensor hub
spawn no thread there, the page calling their `epoch` and `tick` on a timer instead.

## Devices

| kind | Linux | Windows | macOS | status |
|---|---|---|---|---|
| keyboard | usb, uinput | usb (usbip-win2), sendinput (injected input, no device) | cgevent (posted input, no device); iohid (a device; entitled builds only) | **done** |
| mouse | usb, uinput (relative, or absolute with `--absolute`) | usb, sendinput | cgevent; iohid (entitled) | **done** |
| gamepad | usb (HID, or Xbox 360 with `--xinput`), uinput | usb: HID for DirectInput, Xbox 360 for XInput (xusb22) | iohid (HID, entitled builds only; not `--xinput`) | **done** |
| touchscreen | usb (HID digitizer), uinput | usb (Microsoft's touchscreen report layout), pointer (a synthetic pointer device, no HID device; 10 1809+) | iohid (entitled) | **done** |
| pen | usb (HID digitizer), uinput | usb, pointer | iohid (entitled) | **done** |
| camera | usb (UVC) | usb, mf (Win11 `MFCreateVirtualCamera`), dshow (a per-user DirectShow filter) | cmio (agent-hardware's camera extension; activated from a signed app only) | **done** |
| microphone | usb (UAC 1.0), pulse (a virtual source in PipeWire or PulseAudio) | usb, cable (an installed virtual audio cable) | hal (agent-hardware's Audio Server Plug-in) | **done** |
| speaker | usb (UAC 1.0), pulse (a virtual sink) | usb, cable | hal | **done** |
| storage | usb (MSC, Bulk-Only + SCSI) | usb | diskimage (a raw disk image attached as a removable disk) | **done** |
| serial | usb (CDC-ACM), pty | usb, com0com | pty | **done** |
| security key | usb (FIDO HID, CTAP 2.0) | usb | iohid (entitled) | **done** |
| GPS | usb (CDC-ACM, NMEA 0183), pty | usb, com0com (a COM port; the Windows location service wants a sensor driver) | pty | **done** |
| sensors | usb (HID sensor hub) | usb (the in-box HID sensor driver: WinRT's Accelerometer, Gyrometer, LightSensor, Compass and OrientationSensor read it; its Magnetometer does not) | iohid (entitled) | **done** |
| battery | usb (HID Power Device, a UPS) | usb (shown as the system battery) | iohid (entitled) | **done** |
| smartcard | usb (CCID reader, PIV card) | usb (in-box CCID and PIV drivers; CNG takes the RSA card) | ifd (a reader of agent-hardware's reader driver; pivtoken takes the card) | **done** |
| display | usb (GUD, where the kernel has `gud`) | idd (agent-hardware's IddCx driver, test-signed) | cgvirtual (a CoreGraphics virtual display) | **done** |

Cameras add *streams* to the model: `feed <id> <source>` points a camera at a pattern, an
image or a looping video. The camera streams at its own frame rate, repeating the newest
frame, as a real camera pointed at a still scene does. The UVC camera is uncompressed YUY2 at
one size and rate chosen at plug time, over a bulk endpoint (UVC allows bulk or isochronous;
bulk carries no per-packet descriptors over USB/IP). Files are decoded by `ffmpeg` into
frames, so no codec lives in the binary.

Microphones take `feed` too: a generated sound (`silence`, `tone[:hz]`, `noise`) or an audio
file, decoded once to 48 kHz mono and played once (`--loop` to repeat). Unlike video, sound
is *pulled*: the microphone produces samples only as the host reads them, so a clip starts
when an app starts recording and never plays to nobody; `get` reports how far it has
played. The UAC 1.0 microphone is 48 kHz mono 16-bit at full speed, one 96-byte
isochronous packet a millisecond, with a feature unit (mute, volume) whose settings it
applies and reports, as a keyboard reports its LEDs.

Speakers are the reverse: the OS plays into them, and `record <id>` captures what it plays
until `record <id> --stop`, which reports the length and level and can save a WAV. The
recording holds only what the host sent, so silence between sounds the host stopped the
stream for is not in it. The UAC 1.0 speaker is 48 kHz stereo 16-bit at full speed, one
192-byte packet a millisecond on an adaptive isochronous OUT endpoint, which the server
consumes on its packet clock, so a player runs in real time. Its feature unit carries the
OS's playback volume and mute, which it applies to the recording.

`--via pulse` makes both in the desktop's sound server instead, with no sound card:
PipeWire (through pipewire-pulse) or PulseAudio, over the PulseAudio protocol both speak,
with `pactl`, `pacat` and `parec`. Audio crosses the server's socket, not a shared file,
because the server may run elsewhere (WSLg's runs in its own distro). A microphone is a null
sink the daemon plays into, whose monitor `module-remap-source` turns into a source apps
record from; a speaker is a null sink whose monitor the daemon records. `pactl subscribe`
tells when an app starts or stops recording from the microphone or playing to the speaker,
so a clip still waits for a listener and a recording still holds only what apps played.
Volume and mute are the server's, which it applies before the daemon hears the speaker and
after it feeds the microphone. Modules are named after the daemon's pid, and a plug unloads
any a dead daemon left. Verified on WSLg's PulseAudio and on PipeWire 1.0 with WirePlumber.

Storage is a USB stick: mass storage class, Bulk-Only Transport carrying SCSI (SPC-2,
SBC-2), which every OS's in-box driver takes. Its medium is an image file: a new sparse
FAT image, blank or holding a copy of `--from <dir>`, deleted at unplug, or an `--image`
served in place. `files <id> [--out <dir>]` reads the image's filesystem as the host left
it. The disk is removable, so the host's eject leaves the device present with no medium, as
a card reader would, and `get` reports it. There is no agent-side eject: unplugging is
pulling the stick, which is what agents test against.

A serial port is CDC-ACM (CDC 1.2, PSTN subclass) behind an interface association, so
Linux, Windows 10+ and macOS bind their in-box drivers. The agent plays the device: `send`
queues bytes for the host, and what the host writes collects (up to 1 MiB) until `read`
or `expect <pattern> [--regex]` consumes it. A timed-out `expect` consumes nothing and
fails with `TIMEOUT`, showing what did arrive. Bytes move at bus speed, as on any native
USB serial device; the host's line settings, DTR/RTS and breaks are reported in `get`, not
enforced. The other way, `signal` sets the modem status the device reports in SERIAL_STATE
notifications on its interrupt endpoint (PSTN 1.2 §6.5.4): carrier, DSR and ring as levels,
and break, framing, parity and overrun errors as one-notification pulses, which the host's
driver counts (Linux: TIOCGICOUNT; a break also reaches the reader as a 0 byte). Up to 64
notifications wait for a host that is not polling.

`--via pty` serves hosts without vhci-hcd (containers, kernels without USB/IP): the daemon
holds a pseudo-terminal's master and programs open `/dev/pts/N`. A GPS receiver on one writes
the USB receiver's NMEA epochs each second, as macOS's pty does, so gpsd reads either. It is set raw, as a serial
port carries bytes, and opened and closed once at plug, so the master reports a hangup
until a program opens it, which is how `open` is known. A pty has no modem lines or breaks,
so `signal` on one is `UNSUPPORTED` rather than ignored, and Linux's pty driver forces 8
data bits and no parity (`pty_set_termios`), which `line` reports as it is. What the agent
sends while no program has the port open waits for the next one.

Touchscreens and pens are HID digitizers (HID Usage Tables, Digitizers page 0x0D) in
Microsoft's documented layouts, which Windows and Linux both read. The touchscreen reports
ten contacts in parallel (tip, confidence, contact id, x, y each), a scan time and a contact
count, and carries the Contact Count Maximum and Input Mode feature reports: Linux's
hid-multitouch and Windows switch it into multi-touch mode, and `get` shows the mode they
set. A lifted contact is reported once with its tip up, then dropped. The pen reports tip,
barrel, invert, eraser and in range, x, y, pressure (0..4095) and tilt (±90°). Both have a
physical size (a 15.6" 16:9 panel, 344 x 194 mm) so the OS treats them as direct (screen)
devices, and coordinates 0..32767 the OS maps onto a display. uinput builds the same with
multi-touch protocol B (one slot per finger, tracking ids) and `INPUT_PROP_DIRECT`. Without
hid-multitouch (WSL's kernel) the USB touchscreen falls to hid-generic, which reads one
pointer; a backend can name such a `caveat` for a kind, and `plug` without `--via` then
prefers a backend that has none. Agents give points as fractions of the screen, never
pixels, so the same command lands in the same place at any resolution. Gestures are paths
the daemon plays at 125 Hz, a frame every 8 ms.

A security key is a FIDO2 authenticator (CTAP 2.0) behind CTAPHID, the HID framing every OS
and browser uses for USB keys: a HID interface in the FIDO usage page (0xF1D0) with 64-byte
interrupt IN and OUT endpoints. It makes and uses ES256 credentials, discoverable or not,
with "packed" self-attestation (the credential key signs; no certificate claims a vendor),
implements PIN protocol 1 (set, change, token, retries, the three-strikes lockout) and
reset, and offers no U2F (INIT says NMSG). A fixed AAGUID names it as agent-hardware's. The
touch is the agent's: `auto` grants user presence at once; `manual` parks the request,
sending keepalives (UPNEEDED) every 100 ms, until `approve`, `approve --deny`, the host's
CANCEL or 30 s. A request is answered on its own thread, so the USB transport keeps serving
keepalives meanwhile. Credentials and the PIN live in the daemon's memory: a key is new
each time it is plugged. Keeping one across sessions (`--state <file>`) is the obvious
next step, and needs the private keys on disk.

A GPS receiver is a CDC-ACM serial port, as most USB receivers are, writing an NMEA 0183
epoch (RMC, GGA, GSA, GSV, VTG; talker GP) at the top of each second. What the host has not
read of the last epoch is dropped first, as a receiver's small buffer overflows: a program
that opens the port late reads the newest position, not a backlog. A route is interpolated
along great circles (haversine distance, initial bearing) at its speed, from the time it was
given. No standard USB class carries location to an OS's location service (Windows wants a
sensor driver, Linux's GeoClue reads gpsd or ModemManager), so a serial receiver is what
reaches the most programs.

Sensors are a HID sensor hub (HID Sensor Usage Tables, usage page 0x20): one application
collection holding an accelerometer, gyroscope, compass, ambient light sensor and device
orientation, each a physical collection with its own report ID, an input report (sensor state, event, values)
and a feature report (connection type, reporting state, power state, sensor state, minimum
and current report interval, sensitivity) in the layout Windows' in-box driver and Linux's
hid-sensor-hub read. Values are fixed-point with a unit exponent: milli-g, milli-degrees a
second, milligauss and centilux, and the orientation a quaternion in ten-thousandths.
Windows holds the descriptor to Microsoft's "HID Sensors Usages" paper, dropping a sensor
that strays: a compass must report its heading (here from the field, for a device lying
flat) and per-field properties must sit on the usages the paper lists. Windows makes the
compass a raw Compass 3D sensor, which WinRT does not read; WinRT's Compass and
OrientationSensor read the aggregated device orientation (HID 0x8A), which the hub computes
from the accelerometer and magnetometer readings, as a tablet's sensor hub does from its own.
No HID sensor reaches WinRT's Magnetometer, which reads a type only sensor class extension
drivers create. A sensor reports on change, and periodically at the
host's interval while its reporting state is "all events" and its power state D0; a
GET_REPORT for input answers with the current value, which is how Linux reads a raw IIO
value. Named arrays (reporting and power state) count from 1, as Linux's driver assumes.

A battery is a HID Power Device (USB Power Device Class 1.0): a UPS application collection
with a PowerSummary, the layout Windows maps to the system battery and UPower, NUT and
apcupsd read through hiddev. Report 1 (feature) holds the constants; report 2 (input and
feature) the charge in percent, the seconds left and the status bits (charging,
discharging, AC present, battery present, below the low limit, time expired, needs
replacement, shutdown imminent); reports 3 and 4 (feature) the two limits the host may set,
warning and low capacity. Windows' hidbatt shapes two of these choices: it polls only
feature fields marked Volatile and ignores the input report, so report 2's features carry
the bit; and it moves the low limit to the level it next wants to hear about, writing a
report with only that field filled, so each limit has a report of its own. Capacities are
percent (capacity mode 2), so Windows has a charge and AC state but no mWh figures.

A battery plugged into this computer is its battery, so the OS acts on it: on battery power
at its critical level Windows sleeps, hibernates or shuts down, as the power plan says, and
UPower takes its critical action. The daemon reads that policy (the active plan's
BATLEVELCRIT and BATACTIONCRIT; UPower.conf) and refuses a state that trips it with
`DISRUPTIVE`, unless the request says `allow_critical`; in a VM it is the guest that goes
down, which is the point, so nothing is refused there. An agent testing low batteries on its
own host once hibernated it: the guard is the honest default.

A smart card reader is CCID 1.1 (one slot, short APDU exchange, T=1), the class every OS
has a driver for, with a PIV card (NIST SP 800-73-4) behind it: SELECT, GET DATA (CHUID,
the authentication certificate, discovery and key history objects), VERIFY, CHANGE
REFERENCE DATA and GENERAL AUTHENTICATE (ECDSA P-256 over a digest the host gives, or the
RSA-2048 private-key operation on a block the host padded), with command chaining for
long commands and 61xx/GET RESPONSE for long answers. Insertion and removal are NotifySlotChange messages on
its interrupt endpoint; removing the card forgets a verified PIN. Card management (PUT DATA,
key generation) is left to plug time, where `--cert` and `--key` put an identity on it.
Windows' in-box PIV minidriver (msclmd.dll) binds the reader and card and reads the
certificate, but it decodes a certificate's public key only as RSA (RSA_CSP_PUBLICKEYBLOB),
so it maps no key container for a P-256 card: certutil says "Missing stored keyset" and
CNG lists no key. Hence `--algorithm rsa2048`: Windows files that key as a key-exchange
key, signs and decrypts with it, and the certificate's key usage says both.
On Linux, pcscd's libccid drives only readers its Info.plist lists by vendor and product
id, class driver included, so `setup` adds 1209:000f there, as libccid documents for a new
reader. pcsc-lite's polkit policy serves only active local sessions; `setup --pcsc` adds a
rule for the group, opt-in because it opens every reader, not just this one.

`--absolute` makes a mouse report where it is, as QEMU's usb-tablet does: the boot mouse's
report with X and Y as absolute 16-bit items (Logical 0..32767, Input Data,Var,Abs, HID 1.11
§6.2.2.5), so the host needs no other driver. Windows' mouhid maps it onto the primary
display (`MOUSE_MOVE_ABSOLUTE`), Linux's hid-input gives ABS_X/ABS_Y with mouse buttons, which
libinput takes for a tablet-like pointer, and macOS moves its cursor on the main display. Every
report carries the position (core keeps it in `State::Mouse::at`), so a click lands where the
mouse is; the id is 0x0010, since hosts keep quirks by id. uinput builds the same axes,
`sendinput` sends `MOUSEEVENTF_ABSOLUTE` over the primary display, and `cgevent` posts the
point of the main display.

`--xinput` makes a gamepad an Xbox 360 controller, because most Windows games read
gamepads only through XInput, which serves only devices that Microsoft's xusb22 driver
binds. The controller is a vendor-specific interface (class FF, subclass 5D, protocol 01)
with a 20-byte input report on an interrupt IN endpoint and rumble and LED commands on an
interrupt OUT endpoint. Windows binds xusb22 by the compatible id XUSB10, which the device
gives through Microsoft OS 1.0 descriptors (string 0xEE, then the extended compat ID
request), so it needs no Microsoft vendor id. Linux's xpad takes the same interface by
class for any vendor, 0x1209 included, and reports it as "Generic X-Box pad". In a Linux
guest, xpad reads the buttons, sticks and triggers, lights the player LED and passes a
game's force-feedback rumble back to the device, which `get` shows. Windows binding is
untested.

A display is a GUD device (include/drm/gud.h): vendor requests on endpoint 0 describe it
(descriptor, formats, connectors, modes, EDID) and carry the host's state (mode check and
commit, controller and display enable), and each update is a SET_BUFFER naming a rectangle,
followed by its pixels on a bulk endpoint. It offers XRGB8888 only (the format compositors
draw in; offering RGB565 would make the host pick 16 bits), no compression, one HDMI
connector always connected, and CVT reduced-blanking modes: the native one, preferred,
then standard smaller sizes. The EDID (1.4) gives a physical size at 96 dpi so desktops
choose no scaling. A failed request stalls, and GET_STATUS says why. Transfers are capped at
256 KiB (the descriptor's max_buffer_size): with whole frames (4 MB at 1280x800) QEMU 8.2's
xHCI never delivered gud's scatter-gather transfers on four boots of four, and capped they
went through every time. The device keeps the picture; `screenshot` encodes it as a PNG.
`record` samples it on a frame clock, as a capture card on the monitor's input would, and
pipes the frames to ffmpeg: H.264 (ultrafast, so a 4K screen keeps up on one core) into a
temporary Matroska file that `--stop` copies into mp4, mkv or mov without encoding again,
or encodes as webm or gif. Frames are the panel's native size, a smaller mode scaled to fit
and letterboxed and a blank screen black, so a recording survives mode changes and its time
is wall-clock time; the picture the OS last sent is held between updates, as a panel does.
Windows has no GUD driver; there a display is a monitor on agent-hardware's own IddCx driver
(`--via idd`, see [Windows](#windows)).

## Host settings

Status: default audio devices are **done** on Linux (`pulse`) and Windows
(`policy-config`): `plug --default`, `configure --default|--reset` and `host audio`. Verified
on WSLg's PulseAudio (setting, stacking two microphones and putting back past the first,
`--reset`, and a daemon killed with SIGKILL whose successor put the default back) and on
Windows 11 with VB-CABLE (a cable microphone the default for all three roles and the
previous one back for all three, on unplug and after `taskkill /F`). Finding a USB device's
endpoint is not yet run on either OS. On macOS the defaults go through CoreAudio
(`coreaudio`), with the `hal` backend's devices as the endpoints; verified on macOS 27 (a
`hal` microphone and speaker the default input, output and alert device, the built-in ones
back on unplug, and after SIGKILL, when the plug-in removed the devices). Display layout and `host
displays` are **done on macOS** (`coregraphics`), verified on macOS 27 with a 4K monitor and
the built-in display: placing beside the primary and beside another of ours, a mode and with
it the size placed with, the primary (the user's displays move with it and come back on
unplug), refusing an overlap, a mode not offered and a rotation, the user's own move winning
over the put-back, and after SIGKILL. **Windows** (`displayconfig`) is done, verified on
Windows 11 26300 with an `idd` display beside two 4K monitors: beside the primary, below
another display, a mode, a rotation, the primary and its put-back on unplug, and refusing an
overlap, and a rotation with a mode (the source mode keeps the monitor's unrotated size).
Windows gives each set of monitors the layout its persistence database holds for that set
whenever the set changes, as macOS does: plugging an `idd` display turned on a monitor the
user had off, and unplugging it turned off one they had on, as the database's entries
differed from the live layout. So `idd` notes the user's displays before a plug and before an
unplug, and once Windows has settled puts them back as they were (which are on, where, in
which mode), unsaved, ours right of theirs (`displays::keep_others`); the plug side is
verified, the unplug side runs the same code. **Linux** is done: X11 (`randr`) verified against Xvfb, and Mutter 46, KWin 5.27 and sway
1.9 (`wlr-output-management`) against their headless sessions in WSL (beside and below
another output, a rotation and back, the primary where there is one, scale 2 on KWin and sway,
`--compositor` choosing the family found and refusing one absent, and everything put back).
Their headless outputs offer one mode each, so a mode change is verified on Xvfb only.

A plugged device is often only half useful until the OS is told about it. Many apps record
only from the default microphone, and a new display lands wherever the OS puts it, while an
agent usually wants it at a known position and mode. Host settings close that gap. They
cover the settings that belong to a device agent-hardware plugged, and no others.

### Scope

- **Only our own devices.** `configure` takes a device id this daemon plugged. The user's
  real monitors and sound cards are never changed. They may move as a side effect of
  placing ours (a layout is one whole), and only as far as that placement needs.
- **Undone with the device.** Principle 7 says devices never outlive the daemon, and a
  setting must not either. Before the first change to a setting, the daemon saves the OS's
  value beside the device's state (`get` shows it under `host.defaults`). It puts the value
  back on `unplug`, on `stop`, and at the next daemon start after a crash: the saved values
  are also written to `host-<session>.json` in the state directory
  (`$XDG_STATE_HOME/agent-hardware`, `%LOCALAPPDATA%\agent-hardware\state`), with the
  daemon's pid and start time, as the vcam registrations are. The state directory, not the
  runtime one, because the settings themselves outlive a reboot.
- **The user wins.** A setting is restored only while it still holds what we set. If the
  user, or another daemon, changed it since, it stays as they left it, and `unplug`
  reports `restored: false` with the reason. If the value we saved is another device of
  ours that is gone, the daemon looks past it to what that one replaced (core's
  `plan_restore`, over every change the daemon made); if it is someone else's device that
  is gone, the OS's own choice stands.
- **Reading the host is free.** `host displays` and `host audio` report the OS's whole
  layout and defaults, ours and the user's, and change nothing, so an agent can check the
  result as principle 3 asks.

### Commands

The same words on every OS:

```
plug display [--mode WxH[@Hz]] [--position <where>] [--scale <s>] [--rotate 0|90|180|270] [--primary]
plug microphone|speaker [--via …] [--default [--role <role>]]
configure <id> --mode WxH[@Hz] | --position <where> | --scale <s> | --rotate <deg> | --primary
configure <id> --default [--role all|console|multimedia|communications|alerts]
configure <id> --reset            # put back what this daemon changed, now
host displays | host audio        # read-only
```

`<where>` is `right-of|left-of|above|below:<id|primary>` or `x,y` in the desktop's
coordinates. A mode must be one the display offers (its EDID's list); any other mode is
INVALID_ARGS, and `details` lists the modes it does offer. A flag the platform or
compositor cannot honour is UNSUPPORTED, with the platform and the reason in `details`.
It is never silently skipped. So the flags stay the same everywhere and only the answers
differ, which `status` lists in advance under `host_settings`. No new error code is needed.

`--default` works on any microphone or speaker the OS's sound system sees, whatever its
`--via`: a `usb` microphone is set through the same call as a `pulse` or `cable` one. A
backend that makes the endpoint itself names it (`Device::audio_endpoint`: the pulse node,
the cable's capture or render half); a USB device's endpoint is the OS's to name, so
`HostSettings::endpoint_of_usb` finds it by the device's serial: PulseAudio and PipeWire
name a card after udev's `ID_SERIAL` (`device.serial`), and Windows puts the endpoint's
`SWD\MMDEVAPI\<id>` devnode under the USB device's instance, `USB\VID_…&PID_…\<serial>`.
`plug --default` waits up to 10 s for that endpoint, then plugs nothing if it is not there.
`--role` is Windows' three endpoint roles (default `all`, which sets all three) plus
macOS's alert sound device (`alerts`). Linux has one default per direction, so any role
other than `all` is UNSUPPORTED there.

### Shape in code

Host settings are not a device backend. One setting call serves every backend of a kind:
a USB display and an IddCx display are both placed through the OS's display API. So each
OS crate gets a `HostSettings` implementation beside its device backends, chosen at
daemon start by probing (below). Core gets the vocabulary: `DisplayPlacement` (position,
mode, scale, rotation, primary) and `AudioDefault` (direction, roles), both in `State`
with their saved values. Backends map those enums with exhaustive `match`es, as they map
keys. A display is found in the OS's list by its EDID serial (an `AH` serial,
principle 10), never by connector name or index, which change from run to run.

### Platforms

| | default audio | display layout |
|---|---|---|
| Windows | `IPolicyConfig::SetDefaultEndpoint`, per role. Undocumented COM, but unchanged since Vista and what every tool that switches endpoints calls. | `SetDisplayConfig` with `SDC_APPLY` and without `SDC_SAVE_TO_DATABASE`, so nothing is persisted. The primary is the display at 0,0. A path's source mode keeps the monitor's unrotated size and its target the rotation; a new mode clears the target mode (`SDC_ALLOW_CHANGES`) with the refresh on the path. Modes offered come from `EnumDisplaySettingsW`. Scale needs undocumented `DisplayConfigSetDeviceInfo` types, so it is UNSUPPORTED. |
| macOS | CoreAudio's `kAudioHardwarePropertyDefaultInputDevice`, `…DefaultOutputDevice` and `…DefaultSystemOutputDevice` (documented). | `CGBeginDisplayConfiguration`, `CGConfigureDisplayOrigin` and `CGConfigureDisplayWithDisplayMode`, completed with `kCGConfigureForSession` in a helper process (below), so it lasts the login session and the daemon records it for putting back. Main display is the one at 0,0; scale is choosing a HiDPI mode. Rotation has no public API, so it is UNSUPPORTED. |
| Linux | `pactl set-default-sink` / `set-default-source`, as the `pulse` backend already runs `pactl`. WirePlumber takes these as the user's choice, so PipeWire works as PulseAudio does. | One implementation per compositor family; see below. |

On macOS both are implemented, with these findings from macOS 27:

- The core plans every change ([`plan_arrangement`] in `placement.rs`: the whole
  arrangement, every display's origin, the mode of ours and the primary), so an OS crate only
  applies one; it is unit-tested without a desktop. A position beside another display is
  computed from that display's bounds and ours' size in the new mode; a new size alone
  keeps the edge that touches a neighbour; an overlap is refused, as macOS would otherwise
  shove displays apart. `--scale` is choosing a mode with that many pixels a point: `--mode`
  counts pixels, so `--scale 2` at 1920x1080 is 960x540 points. The virtual display is made
  with HiDPI on, and macOS adds 2x modes for its largest sizes (1920x1080 and 1600x1200 for
  the default display); a size without one is INVALID_ARGS listing the modes there are.
  CoreGraphics lists 2x modes only when asked with `kCGDisplayShowDuplicateLowResolutionModes`,
  a key whose value is `kCGDisplayResolution`, so the symbol is linked, not the name spelled.
- The configuration is made by a helper process (`agent-hardware __cg-apply`), for the
  login session (`kCGConfigureForSession`), not by the daemon with `kCGConfigureForAppOnly`
  as first planned: a process that makes a display configuration while it has a
  CGVirtualDisplay stops hearing of display changes (the WindowServer begins a
  reconfiguration of its virtual display and never ends it), so it went on listing removed
  displays and never listed new ones. An app-only configuration would end with the helper,
  so the session's is used, and the daemon records the change in `host-<session>.json`: the
  next daemon puts the user's displays back after a crash. A display's modes are asked of a
  helper too (`__cg-modes`), as a process knows the modes of only the virtual displays that
  existed when it first asked; and the daemon makes and releases its virtual displays on the
  main thread, with the main run loop running, or its display list stops changing.
- macOS gives each set of displays the arrangement it remembers for it: plugging a display
  moved the others back to where an earlier set had them, and brought it up in a mode set
  then. So `cgvirtual` puts every display back where it was before the plug, and ours in its
  native mode, beside them. The same memory restores the user's arrangement once our
  displays are gone, so the put-back on unplug and after a crash often finds them already
  back, which counts as restored.

### Linux compositors

| desktop | interface | notes |
|---|---|---|
| X11, any window manager | RandR 1.5 through x11rb | Position, mode, rotation and primary. RandR has no per-output scale, so scale is UNSUPPORTED. |
| GNOME (Mutter) | `org.gnome.Mutter.DisplayConfig` on the session bus: `GetCurrentState`, then `ApplyMonitorsConfig` | Applied with method 1 (temporary), so nothing is written to `monitors.xml`. Full set. |
| KDE Plasma (KWin) | `kde_output_device_v2` and `kde_output_management_v2` (the protocol `kscreen-doctor` speaks) | Full set; primary is the output's priority. |
| wlroots and others: Sway, river, labwc, Hyprland, niri, COSMIC | `wlr-output-management-unstable-v1` | One implementation for all of them. The protocol has no primary, so `--primary` is UNSUPPORTED. |
| Weston (and WSLg, which is Weston) | none at run time | UNSUPPORTED, saying so. |

Mutter, KWin and wlr-output-management each apply a whole layout, not one output, so each
implementation reads the current layout, changes our display's part of it, and applies all
of it. X11, Mutter and KWin want the layout's top-left corner at 0,0, so the core's planner
moves every display with one placed left of or above them (`top_left_at_origin`). Mutter is
called through `busctl --user --json=short` rather than a D-Bus crate (zbus would add some 85
crates and a newer rustc). RandR connects to X's abstract socket first, as libxcb does: under
WSLg the socket file is missing and x11rb's TCP fallback hangs. Our USB display is found by the
serial in its EDID (`HostSettings::display_of_usb`). `--compositor` is checked against the
session (the family's globals or bus name) and then kept for the daemon, so the put-back on
unplug goes the same way; on Windows and macOS it is UNSUPPORTED, as they have one API.

The probe asks the compositor which Wayland globals it advertises, rather than trusting
`XDG_CURRENT_DESKTOP`; Mutter is the D-Bus name being owned. Under Wayland RandR is never
used, because Xwayland's RandR shows the layout but cannot change it. With no Wayland
display and a `DISPLAY`, it is X11. `status` reports the choice, and `--compositor
x11|mutter|kwin|wlr` on `plug` and `configure` overrides a wrong guess.

### Verification

Each Linux implementation is tested in WSL against a headless session of its compositor:
`mutter --headless --virtual-monitor`, `kwin_wayland --virtual`, Sway with
`WLR_BACKENDS=headless`, and Xvfb with RandR. Where the kernel has `gud` (not WSL's), the
test plugs a GUD display and places it. Elsewhere it places the compositor's own headless
outputs, which the same code path drives: `live_arrangements_take` in the Linux crate, run with
`cargo test -p agent-hardware-linux -- --ignored live_` inside each (`WLR_HEADLESS_OUTPUTS=2`,
two `--virtual-monitor`s, `--output-count 2`; each in its own `XDG_RUNTIME_DIR` and, for Mutter
and KWin, `dbus-run-session`). Audio defaults are tested on WSLg's PulseAudio
and on PipeWire with WirePlumber, then read back with `pactl get-default-sink`. On
Windows, the tests set and restore a `cable` endpoint and an `idd` display, and check that
the user's other displays are where they were. Each test also kills the daemon midway and
checks that the next start restores everything.

### Risks

- `IPolicyConfig` and the Windows DPI calls are undocumented and could change in a
  Windows update. A failure there is BACKEND_UNAVAILABLE, never a crash.
- `wlr-output-management` is still marked unstable, though it has rarely changed.
- A layout the user cannot see is the worst failure: making our display primary moves the
  taskbar or panel onto a screen nobody watches. `--primary` is never implied by any
  other flag, and `unplug` puts the primary back first.

## Platform plan

1. **Linux** (now). Developed and tested in WSL2, whose kernel ships `vhci-hcd`, `uinput`,
   `uvcvideo`, `snd-usb-audio`, `usb-storage`, `cdc-acm` and `/dev/kvm`. Gaps: no `uhid`,
   no `dummy_hcd`/gadget, no VKMS, no `gud`, so those paths need a full Linux VM or CI runner.
2. **VM tier** on Linux/WSL2 (done; KVM when available).
3. **Windows** (done; see [Windows](#windows)): named-pipe daemon; usbip-win2 for tier 2;
   a DirectShow filter and Win11's virtual camera for cameras; virtual audio cables; com0com;
   an IddCx display driver; QEMU under WHPX.
4. **macOS** (started; see [macOS](#macos)): pseudo-terminals, disk images, CoreGraphics
   virtual displays and an Audio Server Plug-in. Cameras need a CMIO system extension signed
   with a provisioning profile; HID needs Apple's virtual HID entitlement, so it is last.

## Windows

The daemon, the envelope and every device's state are the same code as on Linux; only the
transport and the backends differ.

**Daemon.** The session's endpoint is the named pipe `\\.\pipe\agent-hardware-<user>-<session>`,
created with the first-instance flag (a second daemon for the session fails instead of
sharing it), remote clients refused, and a DACL granting only the current user's SID: the
same "only you" a 0600 Unix socket gives. The CLI starts the daemon with no console, in its
own process group, and out of the terminal's job object where the job allows it, so closing
the agent's terminal does not take the daemon down; it marks its own standard handles
uninheritable first, since CreateProcess would otherwise hand the daemon the agent's stdout
pipe and a reader of the CLI's output would never see EOF. State, logs and disk images live
under `%LOCALAPPDATA%\agent-hardware`. The binary links with an 8 MiB main-thread stack
(build.rs), Windows' 1 MiB default being too small for the CLI's parser in debug builds.

**`usb`.** usbip-win2 (a signed UDE driver and `usbip.exe`) attaches only by connecting to a
USB/IP host, so each plugged device gets a TCP listener on 127.0.0.1 and an ephemeral port.
The daemon answers the client's OP_REQ_DEVLIST and OP_REQ_IMPORT with a description built
from the device's own descriptors (`agent_hardware_usb::usbip_net`), then serves URBs on the
same connection as the Linux backend serves vhci-hcd's socket. `plug` runs `usbip --tcp-port
<p> attach --remote 127.0.0.1 --bus-id 1-2 --once`, waits for the import, then for the PnP
node `USB\VID_xxxx&PID_yyyy\<serial>` to start with the driver the kind expects (HidUsb,
xusb22, usbvideo, usbaudio, disk, usbser, WUDFRd for CCID); `get` reports the node tree, the
COM port and the disk number with its drive letters. `unplug` detaches the port before closing
the socket, because usbip-win2 retries a dropped connection. Attaching needs an administrator,
so an unelevated daemon has the broker attach and detach for it.

**`sendinput` and `pointer`.** Where usbip-win2 is missing, or the daemon can neither elevate
nor reach the broker, input comes without a driver, as `uinput` and `cgevent` give it on Linux
and macOS; `usb` stays first in `backends()`, so `auto` takes it whenever it can. `sendinput`
injects a keyboard's keys and a mouse's motion, buttons and wheels with `SendInput`. Keys go as
set 1 scan codes (`KEYEVENTF_SCANCODE`, E0 keys flagged extended), which Windows maps through
the foreground window's layout as it does a real keyboard's, so `type` and AltGr (the right
Alt) work as over USB; Pause, whose E1 prefix `SendInput` cannot say, goes as `VK_PAUSE`.
Motion is relative, so the user's pointer speed applies and Raw Input readers get the counts;
an `--absolute` mouse's goes as `MOUSEEVENTF_ABSOLUTE`, 0..65535 over the primary display, as
Windows maps a USB absolute mouse.
`pointer` is a synthetic pointer device (`CreateSyntheticPointerDevice`, Windows 10 1809+,
looked up at run time so older Windows still starts the program): `PT_TOUCH` with ten contacts,
or `PT_PEN`, fed `InjectSyntheticPointerInput` frames that follow core's touch and pen state
(down, update, up per finger; hover, contact, pressure 0..1024, tilt, barrel as the second
button, the eraser end as `PEN_FLAG_INVERTED`) on the primary display in physical pixels. A
contact held still needs no repeating: Windows 11 kept one down for 10 s. What both give up, which `plug`'s warning says: no
device appears (Raw Input's `hDevice` is NULL, hooks see `LLKHF_INJECTED`), UIPI keeps the
input from elevated windows unless the daemon is elevated, nothing reaches the secure desktop
or a locked session (`status` lists them unavailable then), and several plugged keyboards or
mice are one input stream. `unplug` releases what the device held. Gamepads stay USB-only:
no driver-free API feeds XInput or the browser's Gamepad API.

**`com0com`.** A serial port or GPS receiver is the B end (CNCB<n>) of a com0com pair; apps
open the A end, which has the COM name. com0com's default wiring ties DCD and DSR to the
other end's DTR, so the daemon could not raise DCD alone; `setup` rewires the pair it creates
so the A end's DCD follows the B end's OUT1, DSR its DTR and RI its OUT2, and the B end's DCD
says whether an app has the A end open. The daemon sets those lines through
IOCTL_SERIAL_SET_MODEM_CONTROL and reads the app's DTR/RTS back as the CDC-ACM device does;
a pair with other wiring gets the lines its wiring allows, and `signal` refuses the rest with
UNSUPPORTED. Framing, parity and overrun errors have no com0com equivalent; a break does.
Output is held while no app has the port open, as a USB serial device's is.

**`cable`.**
A microphone or speaker is a virtual audio cable the user installed (VB-CABLE and
its A–D and Hi-Fi siblings, or Virtual Audio Cable), recognized by the endpoint names its
driver gives Windows; nothing of ours is installed or signed. A cable is a render endpoint wired
to a capture endpoint. A microphone is a shared-mode WASAPI stream the daemon plays into the
render half while apps record the capture half; a speaker is the reverse. Each endpoint's audio
sessions say when an app starts or stops recording or playing (the daemon's own stream is always
on the other half), so a clip still waits for a listener and a recording still holds only what
apps played. The cable delays sound by tens of milliseconds and an idle cable flickers in its
last bit, so a recording runs from the first frame above −60 dBFS after an app starts playing
to the last one before the cable falls quiet after it stops. Volume and mute are the endpoints',
which Windows applies on the way through; the daemon reports them and changes neither them nor
the default devices. One cable carries one device, claimed with a `Global\` named mutex so two
daemons cannot share it; with no free cable `plug` fails with BACKEND_UNAVAILABLE. VB-CABLE
resynchronizes its two halves' clocks by dropping or padding a few milliseconds, so a recording
can be a few tens of milliseconds shorter than what was played. Verified with VB-CABLE on
Windows 11 (ffmpeg hears the fed tone at its pitch and level; a WASAPI client's tone is recorded
with no idle time around it).

**`dshow`.**
A camera is a DirectShow capture source registered for the current user, with no
driver, signature or administrator: `agent-hardware-vcam`'s filter DLL is a COM server under
`HKCU\Software\Classes`, listed in the video-input category with a hand-built `FilterData`
(Chrome and Zoom skip cameras without one). Each camera has its own CLSID (a fixed agent-hardware
prefix over a hash of its serial) and its own `Local\` section; the filter finds the section,
size, rate and name in its own registry key. The daemon publishes YUY2 frames into three
seqlocked slots at the camera's frame rate, repeating the newest, and that steady publishing
tells the filter the daemon is alive (it shows black once the frames stop). The filter offers
YUY2 unchanged and RGB32/RGB24 converted bottom-up, and writes back into the section who is
pulling frames, in which format, and how many it delivered, which `get` reports. Registrations
record the daemon's pid and start time, so the next backend start removes those left by a daemon
that died. COM loads a copy of the DLL in `%LOCALAPPDATA%\agent-hardware\vcam` named after its
contents, so an app holding it loaded never blocks an upgrade; a release ships
`agent_hardware_vcam.dll` beside `agent-hardware.exe`. Media Foundation-only apps (the Camera
app) do not enumerate DirectShow sources; that is `mf`. Verified with ffmpeg: two cameras at
once, all three formats in colour and the right way up, gone from the device list after unplug.

**`mf`.**
A camera is a Windows 11 (build 22000+) Media Foundation virtual camera: the daemon
calls `MFCreateVirtualCamera(SoftwareCameraSource, Session, CurrentUser)` and the Frame Server
publishes it to every app, the Camera app and Store apps included, which never see a DirectShow
filter. Frames come from `agent-hardware-mfcam`'s media source, a COM DLL the Frame Server loads
in its own process (LocalService, session 0). That costs one elevated step per machine:
`crates/agent-hardware-mfcam/register.ps1` copies the DLL under Program Files and registers eight
slot CLSIDs under HKLM, since the service sees neither HKCU nor the user's profile. Per-camera
settings cannot travel through the API without an administrator, so each camera claims a slot:
the CLSID COM passes the DLL names the slot, and the slot names a frame file. Frames cross
sessions in a file-backed section the daemon creates, because a `Local\` name never reaches
session 0 and a standard user may not create `Global\` sections: the file in
`%ProgramData%\agent-hardware\mfcam` is opened `CREATE_NEW` (the claim) and `DELETE_ON_CLOSE` (it
goes with the daemon), with a DACL for its owner and LocalService only. The source offers NV12,
then YUY2, converted from the daemon's YUY2, answers on its own frame clock, shows black once
the daemon stops publishing, and writes back whether an app is streaming, in which format, and
how many frames it delivered, which `get` reports. The two camera DLLs export their COM entry
points under crate-unique symbol names (mfcam's build.rs maps them to `DllGetClassObject` and
friends in its own link only), so both can be linked into one test binary or CLI. Tested
in-process through Media Foundation's source reader, and through the Frame Server by Chrome
(agent-hardware-probe: getUserMedia shows the fed colours at 640x480). Another user on the same machine could create a virtual camera on your
slot's CLSID; closing that needs `IMFActivate` to learn the client.

**`idd`.**
A display is a monitor on agent-hardware's own Indirect Display driver (`drivers/idd`,
IddCx 1.2, user-mode, test-signed). Test signing stays off: the kernel's code-signing policy,
which it relaxes, does not cover a UMDF driver, whose package only has to chain to the test
certificate setup trusts (seen on Windows 11 build 26300 with Secure Boot off; Secure Boot
on is untested). `plug` creates a software
device (SwDeviceCreate, which needs an administrator) whose properties carry the whole monitor:
the GUD display's EDID and mode list (pixel clocks rounded up so Windows reports 60 Hz, not 59),
the name of a frame section, and the daemon user's SID. One device is one adapter with one
monitor, and it lives as long as the daemon's handle, so a dead daemon takes its monitors with
it. The driver takes no IOCTLs and validates every property. It creates the section itself as
`Global\agent-hardware-idd-<serial>-<nonce>`, refuses a name that already exists, and grants
SYSTEM and LOCAL SERVICE full access and only the plugging user read access. It copies each
changed swapchain frame through a staging texture into one of two BGRA slots under a per-slot
seqlock, with the mode the OS committed, whether a swapchain is assigned, and update counters.
The daemon maps the section read-only and pulls pictures from it as from the GUD display's
framebuffer, so `screenshot`, `record` and `get` behave the same on both. No hardware cursor is
set up, so the pointer is in the picture as a monitor would show it. An unelevated daemon has
the broker create the device, with itself as the reader. Verified on Windows 11 build 26300
(test signing and Secure Boot off): the desktop extends onto the display, and screenshots match
its pixels exactly.

**The broker.** Two plugs need an administrator on every call, `usbip attach` and
SwDeviceCreate, and the daemon holds every device, so without help the whole daemon would run
elevated. The broker is a Windows service (`agent-hardware-broker`, LocalSystem) that does just
those two things for the daemons of the users `setup` named, as the `agent-hardware` group does
on Linux: one elevated step, then nothing elevated. Setup copies `agent-hardware.exe` under
Program Files, since anyone who could replace the service's executable would run code as
SYSTEM, registers it to run `agent-hardware broker`, and lists the user who ran setup in the
service's `Parameters\Users` (HKLM). The daemon talks to it over `\\.\pipe\agent-hardware-broker`,
a JSON line each way, one connection for the daemon's life. The service trusts nothing the
request does not prove: the pipe admits only the listed users (and SYSTEM and Administrators),
without the right to create another instance of the pipe, and each connection's user is checked
against the list again from its process's token. An attach must point at `127.0.0.1:<port>`
where the connecting process itself listens (the TCP table's owning PID), so a user attaches
only devices their own daemon serves, never a remote host's; a detach must name a port the same
connection attached. A display's EDID, modes and section name are made in the service from the
serial and mode (the mode within `plug`'s own bounds), and its reader is the connecting user, so
nobody can read another user's display or feed the driver bytes a plug could not. What a
connection made goes when it ends, however the daemon ended, as devices go with the daemon
itself. The daemon in turn requires the pipe's server to be the service's process (the SCM's
PID), so a process that took the name first gets nothing, and connects at identification level,
so the service can read its token but not act as it. The service keeps the next pipe instance
ready before handing one off, so the name never lapses for someone else to take. Setup installs
it only once usbip-win2 or the display driver is there for it to serve. `status` reports
`broker` under `platform`; `usb` and `idd` are unavailable when neither elevation nor the broker
can plug them. The protocol and its checks are tested over a real pipe with stand-in actions;
the service itself, which needs the elevated setup, is not yet run on a test machine.

**VMs.** QEMU's QMP, guest-agent and usbredir endpoints are loopback TCP ports instead of Unix
sockets; QEMU is found on PATH or in `Program Files\qemu`, `--accel auto` picks WHPX when the
Windows Hypervisor Platform is enabled (WinHvPlatform.dll loads), and every QEMU process is
in a job object that kills it when the daemon exits. Untested on Windows.

**`install` and `setup`.** Two commands, because they change different things. `install`
fetches other people's software with the OS's package manager, and only what the user names
(`all` is every missing one): winget for usbip-win2, ffmpeg and QEMU, dism for the Windows
Hypervisor Platform, and on Linux apt-get, dnf or pacman for ffmpeg, QEMU, pcscd and the
pulse tools. Each requirement (`agent_hardware_core::Requirement`) says what it is for,
whether it is installed, and how. com0com has no package, so it is an `Install::Download`: the
zip at its SourceForge project's address, its SHA-256 and its installer's pinned in the code,
fetched (System32's curl, HTTPS only, redirects too) into
`Program Files\agent-hardware\downloads`, where only an administrator can write, so nothing
can swap the installer between its check and its elevated run; a file that is not the pinned one is refused, and a new
release means a new pin. `uninstall` runs the vendor's own uninstaller, found where its
installer put it. VB-CABLE's licence forbids integrating it in another program's install, so it
stays named with its vendor's page. A failing package manager is
`INSTALL_FAILED`, with its output. `setup` makes agent-hardware's own machine-wide changes,
elevated, as steps that each run only when due and possible: a com0com pair wired for
`signal`, the `mf` source DLL copied under Program Files and registered, the display driver
test-signed and added to the driver store, and the broker service. The scripts for the mf and
driver steps are built
into the binary (`include_str!`), so a release needs no source tree. Setup leaves test
signing off, since the user-mode display driver loads without it; the script's output is
captured, so stdout still carries one envelope.

**`uninstall` and `teardown`.** Each takes back one of the two, and only what agent-hardware
put there. `install` asks the package manager about each package before and after it runs
(dpkg-query, rpm, `pacman -Q`, `winget list`; for dism the requirement's own check) and
records in a ledger only those that were missing and then present. `uninstall` removes those
and refuses every other name: a package the user already had is theirs. The ledger holds
names, never commands; each command comes from core's `Manager` templates, and only for a
package that is still one of the requirement's own. On Linux the removal is dpkg, rpm or
`pacman -R`, which refuse to remove a package something depends on, where `apt-get remove`
and `dnf remove` would quietly remove the dependents too. The ledger is
`/var/lib/agent-hardware/ledger.json` on Linux, where install runs as root,
`~/Library/Application Support/agent-hardware/ledger.json` on macOS, where Homebrew refuses
to run as root (and setup records nothing: teardown finds the plug-in by its path), and
`%LOCALAPPDATA%\agent-hardware\ledger.json` on Windows, where winget runs unelevated and
setup runs as the same user elevated: a file under ProgramData would be one other users can
create first. `teardown` finds agent-hardware's own parts by name (its files, its group, its
reader's libccid entry, its CLSIDs, its driver package and test certificate, the broker
service, which goes first so the devices it holds go before their drivers) and needs the
ledger only for which com0com pairs setup added; without a record it takes every pair wired
as setup wires them. It leaves test signing as it is, as setup does, and the kernel modules
loaded until the next boot.

## macOS

macOS has no USB/IP client and no way for an unentitled process to make a HID device, so
every macOS device is one of the OS's own virtual devices, made as the user except for one
step of `setup`.

- **`pty`**: serial ports and GPS receivers as pseudo-terminals (`/dev/ttysNNN` in
  `os.tty_nodes`), as on Linux. A macOS pty refuses `tcgetattr` on the agent's end until
  an app has opened the other end, and resets its settings on every fresh open, as a real
  port's driver does; `observed.open` comes from `POLLHUP`, which a pty reports while no app
  holds it.
- **`diskimage`**: a USB stick as the raw disk image `plug storage` makes or is given,
  attached with `diskutil image attach` (`hdiutil attach` where that verb is missing) as a
  removable disk, which Finder and apps see and mount as they would a stick. `get` reads IOKit's block statistics for bytes read and written. The image is named
  after the daemon's pid, so the next daemon detaches and deletes what a dead one left.
- **`cgvirtual`**: a monitor as a `CGVirtualDisplay`, the private but stable class Apple's
  own Sidecar and screen-sharing use: no entitlement, no driver. It is placed to the right of
  the others in its native mode, never made main or mirrored, and the others stay where they
  were (macOS would otherwise apply what it remembers for the new set of displays); `--mode`,
  `--position` and `--primary` place it elsewhere (Host settings). `screenshot` and `record` read the WindowServer's picture of it
  (`CGDisplayCreateImage`, which needs the Screen Recording permission; `status` warns
  without it).
- **`cgevent`**: a keyboard or mouse as input posted into the WindowServer's HID event
  stream (`CGEventPost` at `kCGHIDEventTap`), which needs the Accessibility permission for
  the app that runs agent-hardware. Every app gets the input as a real device's, with
  side-specific modifier flags, drags while a button is held, click counts, and motion
  deltas for a locked pointer; but no device appears, and apps that read devices directly
  see nothing: Chrome's raw (`unadjustedMovement`) pointer lock, games through
  GameController. `plug` says so in a warning. `type` reads the host layout from the current
  input source; Apple's national layouts differ from the PC ones the tables describe, so
  only the US layouts and Apple's `-PC` variants are typed through without `--layout`.
- **`hal`**: microphones and speakers from agent-hardware's Audio Server Plug-in
  (`drivers/macos-audio`), which `setup` installs into `/Library/Audio/Plug-Ins/HAL` and
  restarts coreaudiod for. The plug-in starts with no devices; the daemon adds and removes
  them through custom properties (`kAudioObjectPropertyCustomPropertyInfoList`, whose
  CFPropertyList values the HAL carries between processes), and passes sound the same way: a
  microphone's samples queued about 60 ms ahead of the reader, made only while an app reads
  it; a speaker's drained every 20 ms. Each device is owned by the daemon that made it, and
  removed when that daemon stops calling for five seconds, so a crashed daemon's devices
  do not outlive it (principle 7). The device UID names the daemon and the device's serial,
  and is the endpoint id `host audio` and the default-device settings use. A coreaudiod
  restart empties the plug-in, and coreaudiod picks other defaults; the daemon adds its
  devices again under the same UIDs and makes each the default it was (it looks once a
  second), so `unplug` still puts back what the defaults were before.
- **`ifd`**: a smart card in a reader of agent-hardware's reader driver
  (`drivers/macos-smartcard`), an IFD handler, pcsc-lite's reader driver interface. macOS has
  no API for a process to make a reader, and a CryptoTokenKit extension would be a token,
  not a card, and need an app signed with a provisioning profile; but macOS's reader service
  (`com.apple.ifdreader`) still loads drivers for the readers `/etc/reader.conf` lists, as
  pcscd did, and loads them in `com.apple.ifdbundle`, which has library validation off, so a
  driver signed ad hoc loads. `setup` installs the bundle into
  `/usr/local/libexec/SmartCardServices/drivers` and adds two readers to reader.conf,
  between markers teardown removes them by. Found on macOS 27: LIBPATH must be the bundle,
  not its executable (pcsc-lite took the library; macOS logs "Failed to create IFD bundle
  for static reader"); launchd keeps the reader service running while reader.conf exists,
  and setup restarts it with SIGKILL, as SIP refuses `launchctl kickstart` for it and it
  lets a SIGTERM wait. Each reader listens on a localhost port; a daemon's card is a
  connection to it, so the reader holds a card exactly while the daemon lives
  (principle 7), and `card remove` closes the connection. The daemon answers with the same
  PIV card as the USB reader, and macOS's own pivtoken makes a token of it: verified with
  the identity in the keychain, a signature (`SecKeyCreateSignature`, the PIN typed into
  macOS's dialog) that verifies against the card's certificate, two cards at once, remove
  and insert, and
  a daemon killed with SIGKILL emptying both readers.
- **`iohid`**: the HID kinds (a keyboard or mouse that is a device, gamepad, touchscreen,
  pen, security key, sensors, battery) as `IOHIDUserDevice`s, which IOKit lists as any other
  HID device. The device is the same USB class function the usb backends serve, carried by
  `agent-hardware-usb`'s `HidBridge` instead of USB: the bridge enumerates the function as a
  host does (configuration, endpoints, report descriptor), and the backend hands IOKit the
  report descriptor, each input report the function makes, and IOKit's set and get report
  calls back as an OUT endpoint write (a security key's CTAPHID packets) or a SET_REPORT /
  GET_REPORT, so reports are byte for byte what they are over USB. The Xbox 360 pad is not
  HID and is refused. macOS makes the device only for a process signed with
  `com.apple.developer.hid.virtual.device`, a restricted entitlement Apple grants per app in
  a provisioning profile, so the binary must be in an app bundle signed with one
  (`packaging/macos/build-app.sh --identity … --profile …` builds `AgentHardware.app`, whose
  `Contents/MacOS/agent-hardware` is the CLI). Without it `IOHIDUserDeviceCreateWithProperties`
  returns NULL (verified unsigned): `status` lists `iohid` unavailable with that reason, the
  keyboard and mouse fall back to `cgevent`, and the other kinds are refused with it.
  Verified entitled (a development profile grants the entitlement with no request to Apple):
  the probe's keyboard-text, keyboard-modifiers, mouse, gamepad and security-key scenarios
  pass in Chrome, and battery-native reads the battery where macOS lists it, as a UPS
  (`pmset -g ps`). What macOS does not do with the rest, which `plug` says (`caveat`) and the
  probe skips: it has no touchscreen support (a HID touchscreen moves nothing), no API apps
  read a sensor hub through (Chrome connects to none of its sensors), and Chrome's Battery
  Status API does not follow a UPS. An unplugged UPS is the computer's power source to macOS: it
  alerts, applies its UPS Power settings (sleep after a minute idle, here) and any UPS
  shutdown setting (all off here). The pen passes the probe's pen
  scenario on the main display (hover, touch down, draw, lift, as `pointerType` pen where
  aimed), with three things macOS's HID event driver does that the backend works around: it
  takes a stylus as touching from its pressure, at 75% of the range or more (the event
  service's `DigitizerTipThreshold`), ignoring the tip switch, so a touching pen's pressure
  is moved into that top quarter (`pen_report_tip_by_pressure`); it drops a report whose
  touch changes where the pen already was, so such a report moves X by one unit of 32767
  (`pen_report_nudge_if_still`); and input sent before its event system opens a new device
  reaches no app, so `plug` waits (up to 3 s, about 0.5 s seen) for the event service's
  `DeviceOpenedByEventSystem`, for every kind that goes through it. It passes on neither a
  pen's pressure nor its tilt (apps read 0), and the *Digitizer* application in place of
  *Pen* gets no events at all. Found with a throwaway entitled tool that made HID devices
  from any descriptor, and an NSEvent monitor.
- **Distributing `AgentHardware.app`**: a development profile grants both entitlements
  but runs only on the Macs it lists. For any Mac: Developer ID profiles (the app's and the
  extension's), signed with the Developer ID Application identity, and
  `build-app.sh --notarize KEYCHAIN_PROFILE`, which submits the app to Apple's notary
  service, staples the ticket, checks Gatekeeper's verdict and writes
  `AgentHardware-VERSION.zip`. HID Virtual Device is a development-only capability unless
  Apple grants it, so a Developer ID profile grants System Extensions only: the build has
  cameras, and `status` lists `iohid` unavailable, saying why (keyboards and mice fall back to
  `cgevent`). Verified: notarized and stapled, and a quarantined copy unpacked from the zip
  is "accepted, source=Notarized Developer ID". Its extension is not yet activated on a Mac
  without the development build. Releases build it in `release.yml`, the only place it is
  signed and notarized, from repository secrets (the profiles, the identity's .p12, an App
  Store Connect API key for notarytool, in a keychain of the job's own); see
  [RELEASING.md](RELEASING.md).
- **`cmio`**: cameras of agent-hardware's camera extension (`drivers/macos-camera`), a
  CoreMediaIO camera extension, which every app that lists cameras sees. macOS has no API for
  a process to make a camera, and has loaded no DAL plug-ins since macOS 14; a camera
  extension is a system extension, which runs sandboxed as `_cmiodalassistants` and so
  shares no file or memory with the daemon. It vends two cameras ("agent-hardware Camera 1"
  and "2") from activation on, black while unfed, each with a source stream apps read and a
  sink stream a client writes sample buffers into (`CMIOStreamCopyBufferQueue`),
  CoreMediaIO's own path between processes (IOSurfaces). A plugged camera is a helper process
  (`agent-hardware __cmio feed`) that claims a free slot by starting its sink stream (the
  extension refuses a second feeder) and enqueues the frames the daemon pipes to it. A helper,
  as the device list CoreMediaIO gives a process is the one it saw first, and a daemon has no
  run loop for the notifications that update it; a wedged CoreMediaIO stalls the helper, not
  the daemon. The helper reads its frames from stdin, so a daemon's camera ends with the
  daemon, and the extension shows black when its feeder's connection ends (principle 7).
  Frames stay YUYV (`'yuvs'`); apps pick 640x480, 1280x720 or 1920x1080 at 30 fps, and the
  helper fits each frame to that size, aspect kept with black bars. The extension's names
  are fixed, so `--name` does not name it (`plug` says so; `os.name` is the name apps list).
  Activation: macOS activates a system extension only at the request of the app that carries
  it, signed with a provisioning profile granting `com.apple.developer.system-extension.install`,
  from /Applications. `packaging/macos/build-app.sh` builds `AgentHardware.app` with the
  extension inside, and its `setup` copies the app to /Applications (with ditto, swapped in by
  rename over an earlier copy) and asks from that copy, as the user who ran sudo (`__sysext activate`,
  through `OSSystemExtensionRequest`); the user allows it in System Settings. `teardown`
  deactivates from the copy and removes it. Replacing an earlier version, macOS can activate the
  new extension and not start it: launchd refuses its job while the old one's is still
  stopping ("Submit job failed ... 37: Operation already in progress"), and nothing retries
  until a restart. So `setup` looks for the cameras after activating and, without them, says
  to restart or to run setup from a newer build: upgrading an extension that is not running
  has no old job to wait for, and starts it (verified) (`camera_extension.cameras`). Verified
  activated, signed with a development profile: `setup` copied the app to /Applications and
  activated the extension (after the user allowed it), `status` lists `cmio` available, macOS
  lists both cameras, and the probe's camera scenario passes in Chrome (the camera found by
  name, 640x480, red then blue as fed). Two things macOS requires that it does not say: the
  extension's Mach service name must start with one of its app groups' names (activation
  fails with OSSystemExtensionErrorDomain 9 otherwise), and `CMIOStreamCopyBufferQueue`
  answers noErr with no queue unless given a callback.

## Layout

```
crates/
  agent-hardware-core    device kinds, input vocabulary, State, Backend/Device traits,
                         envelope, error codes, daemon protocol. No OS code, no async.
  agent-hardware-usb     USB descriptors, HID (input, digitizers, FIDO, sensors, power
                         devices), UVC, UAC (microphone, speaker), mass storage, CDC-ACM
                         (serial, GPS) and CCID (PIV) class functions, USB/IP and usbredir
                         servers.
                         OS-independent, unit-tested on every OS.
  agent-hardware-linux   backends: usb (vhci-hcd), uinput, pty, pulse; `setup` script; platform probe.
  agent-hardware-windows backends: usb (usbip-win2), dshow, mf, cable, com0com, idd, sendinput,
                         pointer; setup
                         requirements; platform probe.
  agent-hardware-macos   backends: pty, diskimage, cgvirtual, hal, cgevent, ifd, iohid, cmio; host settings (CoreAudio
                         default devices, CoreGraphics display layout);
                         setup (the audio plug-in and the reader driver, compiled in by build.rs);
                         platform probe.
  agent-hardware-vcam    the DirectShow camera filter (a COM DLL) and its shared-memory
                         contract with the dshow backend.
  agent-hardware-mfcam   the Media Foundation camera source (a COM DLL) for the mf backend.
  agent-hardware         the CLI and the daemon (one binary; `daemon` is a hidden command);
                         QEMU guests (vm.rs).
  agent-hardware-wasm    the USB class functions, typing, camera patterns, sounds and NMEA for
                         a web page (wasm-bindgen), driving unkernel's guest on the site.
  agent-hardware-probe   end-to-end checks from an app's side: a web page reports what a
                         browser sees, native steps check what an app sees through the OS
                         (serial, PC/SC, files, display modes), a runner drives the CLI
                         through scenarios (JSON).
drivers/idd/          the IddCx display driver (C++, UMDF), its INF and build/install scripts.
drivers/macos-audio/  the Audio Server Plug-in (C) for macOS microphones and speakers.
skills/agent-hardware/   the agent guide (SKILL.md) and its references/ (devices, backends,
                         commands), served by `skills get [topic]`.
```

## CLI grammar

Verb-first, device id first after the verb, kebab-case, like agent-desktop:

```
status | plug <kind> [--via] | unplug <id>|--all | list | get <id>
press <id> <combo> | hold <id> <combo> | release <id> [<combo>] | type <id> <text>|--stdin
move <id> <dx> <dy> | click <id> [button] | scroll <id> <dy> [--dx]
stick <id> <left|right> <x> <y> | trigger <id> <left|right> <0..1>
feed <id> <bars|color:<c>|silence|tone[:hz]|noise|file> [--loop]
record <id> [--fps] | record <id> --stop [--out <file.wav|.mp4|.mkv|.mov|.webm|.gif>]
files <id> [--out <dir>]
send <id> <text>|--hex <hex> | read <id> [--wait-ms] [--max] | expect <id> <pattern> [--regex] [--timeout-ms]
position <id> [<lat,lon>...] [--alt] [--speed] [--heading] [--satellites] [--hdop] | position <id> --lost
sensor <id> <accel|gyro|magnet|light> <values...> | battery <id> [<percent>] [--plugged|--unplugged] [--charging true|false] [--minutes <n>] [--allow-critical]
card <id> <insert|remove> | approve <id> [--deny]
screenshot <id> --out <file.png> [--settle-ms] [--timeout-ms]
vm start <image> [--name] [--memory] [--cpus] [--persist] [--user-data|--no-seed] [--cdrom] [--accel]
vm stop <name>|--all | vm list | vm get <name> | vm wait <name> | vm exec <name> -- <argv...>
vm screenshot <name> --out <file.png> | plug <kind> --vm <name>
stop | setup [--print] | install [<name>...|all] [--print] | skills get
wait <ms> | wait <id> --until <path>[=|!=value] [--timeout-ms] | batch [<json>] [--bail] | mcp
timeline [<id>] [--since <seq>]
```

`timeline` is `get`'s `observed` over time. The daemon samples every device's `observed`
every 20 ms and logs each leaf that changed, so it covers every device and backend with no
code of their own, at the cost of missing a change shorter than a sample (hooking each
host-side request would catch those, at a hook per device). Counters are left out by key, as
progress rather than events. Agent commands are logged as they start, not as they end, so
an LED the OS sets in answer to a press always comes after the press. A ring of 10,000
entries keeps memory bounded however long the session runs. PulseAudio devices cache their
volume for 250 ms, since each read is two `pactl` runs.

Device ids are plain words (`kbd1`), not `@`-prefixed: they are long-lived and chosen by
the daemon, and PowerShell treats a bare `@` as splatting.

`wait`, `batch` and `mcp` run in the CLI, not the daemon: `wait` polls `get`, `batch` runs
each command as the CLI would, and `mcp` builds its tools from the CLI's own definitions (a
tool per subcommand, a property per argument) and turns each call back into the command's
words, so the two cannot drift apart.

## Open questions

- **USB ids.** Defaults use 0x1209 (pid.codes) with test product ids 0x0001-0x000F. A
  release needs product ids allocated by pid.codes; [release-ids.md](release-ids.md) has
  the request and what it unblocks. A display uses 1d50:614d, the id gud binds (OpenMoko's,
  for the protocol's reference device).
- **XInput on a Windows guest.** The Xbox 360 controller is verified with Linux's xpad, and on
  a Windows host over usbip-win2: xusb22 binds it, XInputGetState reads it and Chrome maps it
  as a standard gamepad. A Windows guest is still unconfirmed.
