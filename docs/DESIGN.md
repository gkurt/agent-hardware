# agent-hardware design

agent-hardware lets an AI agent plug virtual peripherals into a computer and drive them in
real time. It acts through virtual devices that the OS treats as hardware. So it is good for
anything that reads a device: games, camera and microphone apps, device hotplug, serial tools
and raw input.

Tools that drive a browser or an app's UI can *inject* input wherever an injection API
exists. agent-hardware covers the cases where no such API exists, such as a camera, a
microphone, a USB drive or a serial port. It also covers the cases where injected input can
be told apart from a device: raw input, device enumeration, hotplug events, and
anti-automation checks in test builds.

## Principles

These principles are common to command-line tools for agents, and are kept on purpose:

1. **One JSON envelope per command**: `{version, ok, command, data | error}`. An error
   carries a stable `code` and a `disposition.retry` of `safe` or `unsafe`. It can also
   carry a `fix`, which says what to run, and it carries `details`. Agents branch on codes,
   never on messages.
2. **No model inside.** The agent's loop makes the decisions. This tool does exactly what
   it is told.
3. **Observe, act, re-observe.** `get` reports what a device sent and what the OS told it,
   such as keyboard LEDs, rumble, or a display's mode. The agent checks the app with its
   other tools.
4. **Secrets stay out of argv**: `type --stdin`.
5. **Platform adapters behind one trait.** The trait is `Backend`. There is one crate per
   OS, chosen at compile time.
6. **Self-documenting for agents**: `skills get` serves the guide. `status` says what works
   on the host, and what to run for what doesn't.

These principles are agent-hardware's own:

7. **A daemon per session.** A virtual device lives exactly as long as the process that
   holds it. So devices can't belong to a short-lived CLI process. The CLI is a thin
   client. It starts the daemon on first use. It sends the daemon one request per
   connection, over a 0600 Unix socket. If the daemon dies, the OS removes its devices,
   because the uinput fd and the USB/IP socket close. So devices never leak.
   Devices answer the OS on threads of their own, apart from the requests'. A request may
   wait for the OS, which may be waiting for a device: Windows tells a USB stick's drive
   letter only once its disk has answered. On shared threads, the two once waited for each
   other.
8. **State lives in core, not in backends.** The daemon applies every `InputEvent` to the
   device's `State`. Only then does it hand both to the backend. It commits the new state
   only if the backend succeeded. So `get` reports the same state whichever backend renders
   it.
9. **Holding is first class.** `hold` in one command and `release` in a later one just
   work, because the daemon holds the key in between.
10. **Honest by default.** Product names start with "agent-hardware". Serial numbers start
    with `AH`. uinput devices report `BUS_VIRTUAL`. These can be overridden, with `--name`
    and `--vendor-id`/`--product-id`, to test apps that filter on them. But that is never
    the default. Virtual cameras and USB emulation can be misused, for example to bypass
    KYC checks or as BadUSB. This project is for testing and sandboxes.

## Fidelity tiers

Each device kind can come from more than one backend. Higher tiers look more like real
hardware and work on more OSes, but they need more setup.

| tier | `--via` | what the OS sees | where |
|---|---|---|---|
| 1. native virtual device | `uinput`, `pty`, `pulse` (Linux); `dshow`, `mf`, `cable`, `com0com`, `idd`, `sendinput`, `pointer` (Windows) | a kernel or OS-API virtual device, or injected input | the OS itself |
| 2. **standard USB device** | `usb` | a USB device on a (virtual) host controller, bound to the OS's own class driver | any OS with a USB/IP client |
| 3. VM | `vm` (`--vm <name>`) | our USB device on the guest's xHCI controller, through QEMU's USB redirection | QEMU guests: Linux and Windows 11 |

### Tier 2: standard USB over USB/IP

`agent-hardware-usb` emulates USB devices in userspace, byte for byte. It covers device and
configuration descriptors, standard and class control requests, and interrupt, bulk and
isochronous endpoints. It speaks the USB/IP protocol, so any USB/IP *client* can attach it:

- **Linux**: `vhci-hcd`. This needs no `usbip` tool and no network. The daemon makes a
  socket pair. It hands one end to the kernel by writing `"<port> <fd> <devid> <speed>"` to
  `/sys/devices/platform/vhci_hcd.0/attach`, and serves the other end. The kernel
  enumerates the device and binds `usbhid`, `uvcvideo`, `snd-usb-audio`, `usb-storage` or
  `cdc_acm`.
- **Windows**: usbip-win2's client, or a VM's USB redirection. It is the same engine, so
  the devices are the same. usbip-win2 cannot take a socket. So the daemon listens on a
  loopback port of its own for each device. It answers the client's OP_REQ_IMPORT as a
  USB/IP host would (`usbip_net`), and runs `usbip attach` against that port. See
  [Windows](#windows).
- **macOS**: there is no USB/IP client, but there is a host controller a process can be:
  `IOUSBHostControllerInterface` (IOUSBHost.framework, macOS 10.15+). The daemon is the
  controller, and macOS's USB stack enumerates the device on it and binds its own class
  drivers, as with vhci. It needs `com.apple.developer.usb.host-controller-interface`, an
  entitlement Apple grants on request, so most macOS devices are still the OS's own virtual
  devices. See [macOS](#macos).

Only the class implementations are new work for each device kind. The transport,
enumeration and URB plumbing are shared.

A USB/IP host controller does not time isochronous transfers, because nothing on a socket
has a bus clock. So the server does the timing. Each isochronous endpoint has a clock. A
transfer of `n` packets completes `n` packet times after the one before it. This keeps an
audio stream at exactly its nominal rate.

Standard classes need no driver on any OS. These are HID, UVC (camera), UAC (audio),
CDC-ACM (serial), CDC-NCM (Ethernet), MSC (storage), CCID (smartcards), Printer, MIDI and
Bluetooth (HCI),
plus FIDO (over HID) and
IPP over USB (over Printer), with eSCL over IPP-USB for scanners. Displays are
the exception, because USB has no display class. GUD (Generic USB Display) is a vendor
protocol with a driver in Linux since 5.13. It is the one display protocol any stock kernel
binds.

### Tier 3: VMs

`agent-hardware vm start <image>` boots a QEMU guest. The guest has:

- the q35 machine type;
- KVM when `/dev/kvm` is usable, and TCG otherwise, with a warning;
- an xHCI controller;
- a virtio-serial channel for the guest agent;
- a QMP control socket;
- its console logged to a file.

The daemon is QEMU's parent. On Linux, QEMU also gets `PR_SET_PDEATHSIG`. So a guest never
outlives its session. The image stays unchanged unless `--persist` is given; otherwise QEMU
writes to a `snapshot=on` overlay. By default, a small FAT volume labelled `CIDATA` is
attached. It is cloud-init's NoCloud seed. It makes a stock cloud image create an `agent`
user and install `qemu-guest-agent` on first boot.

Windows has no virtio drivers in the box, so `--os windows` changes the hardware: a SATA disk,
an e1000e network card, and COM1 as the guest agent's channel, which `qemu-ga` can use in place
of virtio-serial. So the guest needs no driver from outside. The seed is then a removable USB
disk, because Windows Setup looks for `Autounattend.xml` on removable drives
(`windows-answers.xml`). The console log is COM2, which Windows leaves empty. Windows 11
IoT Enterprise LTSC 2024 installs to the desktop this way in under ten minutes under KVM,
asking nothing. With `--guest-agent` it installs `qemu-ga` too, which answers on COM1 and runs
`vm exec` as SYSTEM. That serial port drops the top bit of each byte, so commands go to it as
ASCII JSON.

`plug <kind> --vm <name>` builds the same class function as `--via usb` (`UsbFunction`). It
serves it over usbredir, the protocol of QEMU's `usb-redir` device (defined in spice's
`usbredirproto.h`). The daemon listens on a socket. It then adds a QMP `chardev-add` that
connects to that socket, and a `device_add usb-redir` on the guest's xHCI bus. The guest
enumerates the device on its own USB stack and binds its in-box driver. So a Windows guest
gets real-looking hardware, with no driver signing on our side. The probe's scenarios pass in a
Windows 11 guest for every kind but the display: Windows has no driver for a USB one. A display
plugged by agent-hardware inside the guest, with its own driver (`idd`), passes there. The
probe's README has the details.

usbredir differs from USB/IP in two ways. It carries configuration and alternate-setting
changes as their own packets. And the device pushes interrupt and isochronous IN data once
the guest starts an endpoint. The server paces isochronous IN packets by the device's packet
time, as the USB/IP server does. QEMU's xHCI support needs 64-bit packet ids, 32-bit bulk
lengths and endpoint max-packet info. The server offers all three.

The controller gets 15 USB 2 root ports (`p2=15`). QEMU's default is 4. Past the root
ports, QEMU adds a full-speed hub by itself, and a high-speed camera behind that hub is too
slow to stream.

`vm exec` is the guest agent's `guest-exec`. `vm screenshot` is QMP `screendump`, as a PNG.
`vm wait` polls `guest-sync-delimited` until the agent answers.

This was verified with an Ubuntu 24.04 guest holding fourteen kinds at once. Each was
checked from inside the guest, through its own driver:

- key events;
- a stick, mounted and written;
- `v4l2-ctl` frames;
- `arecord` hearing the fed tone;
- hid-multitouch contacts;
- a PKCS#11 signature through pcscd;
- IIO sensor values;
- a UPS charge;
- NMEA on a tty;
- the display, from gud's console through weston, and two displays laid out by mutter;
- every character of the six keyboard layouts `type` knows, read back through the guest's
  XKB.

One thing differs from the host. A recording ends with about 120 ms of silence after the
sound. This silence is the URBs that snd-usb-audio had queued. QEMU's xHCI sends them, where
vhci-hcd drops them.

Next steps: QEMU's own emulated devices (swtpm, multiple displays) as more `--vm` kinds, and
a Windows guest in CI.

### In a web page: unkernel

[unkernel](https://github.com/pithings/unkernel) is a Linux kernel compiled to WebAssembly,
booted in a browser tab. The website's `/unkernel` page (`site/src/unkernel/`) plugs
agent-hardware's devices into it. They are the same `UsbFunction`s, compiled to wasm by
`agent-hardware-wasm`.

unkernel's USB host controller (kwusb) takes any object that has WebUSB's `USBDevice`
methods. So each control and bulk transfer goes to the class function, and the guest
enumerates the device from its descriptors. By default kwusb hides the HID, audio, video,
mass storage and smart card interfaces, as WebUSB does. `hiddenClasses: []` lets them
through. The root hub has 8 ports, so at most 8 devices can be plugged at once. Each device
is attached at its own speed. Otherwise kwusb would derive the speed from the descriptors,
and it takes a USB 2.0 device with only small interrupt endpoints (a keyboard) for high
speed.

`site/test/unkernel.ts` plugs every kind into the guest from Node. It checks three things:
that Linux read the device's descriptors byte for byte (sysfs `descriptors`), that Linux
configured it, and that Linux logged no error. This is enumeration by a real USB stack, on
any OS, with no root, driver or VM.

The guest kernel has no USB class drivers: no usbhid, uvcvideo, snd-usb-audio, usb-storage
or cdc-acm. So what a device does also goes to unkernel's paravirtual device for it. The
same code computes it:

- `State::apply` and the keymap give kwinput's key codes and pointer motion (`/dev/input`).
- `Pattern::render` gives the camera's frames (kwcam, `/dev/video0`).
- `Player` gives the microphone's samples (kwsnd's capture, `/dev/dsp`).
- `gps::sentences` gives the receiver's epochs (kwserial, `/dev/ttyACM1`).
- The stick's `MemStore` is also the guest's kwblk disk (`/dev/wda`).
- The speaker is measured from kwsnd's playback.
- The serial port is kwserial's `/dev/ttyACM0`.

The gamepad, headset, security key, sensors, battery, smart card reader and display have no
unkernel device. They are only enumerated.

In the guest, `agent-hardware` is a host command: a JavaScript function that unkernel runs
as a guest program. It takes a subset of the CLI's commands and prints envelopes with
core's error codes.

On `wasm32-unknown-unknown`, a page has no threads, and std has no clock. So the USB crate
reads time through `web-time`, which is std's clock on every other target. The GPS receiver
and sensor hub spawn no thread there. Instead, the page calls their `epoch` and `tick` on a
timer.

## Devices

| kind | Linux | Windows | macOS |
|---|---|---|---|
| keyboard | usb, uinput | usb (usbip-win2), sendinput (injected input, no device) | iohid (a device); cgevent (posted input, no device), for a build without the HID entitlement |
| mouse | usb, uinput (relative, or absolute with `--absolute`) | usb, sendinput | iohid; cgevent |
| gamepad | usb (HID, or a controller `--model`: Xbox 360, Xbox Series and Elite 2 over GIP, DualSense, DualSense Edge, DualShock 4, Switch Pro, Switch 2 Pro, Steam; `--battery` adds the HID pad its own battery), uinput (HID-like only) | usb: HID for DirectInput, Xbox 360 (xusb22), Xbox Series and Elite 2 (dc1-controller) for XInput; the HID models | iohid: the HID gamepad, and every `--model` but `xbox360` and `switch2-pro`; the Xbox Series and Elite 2 as they are over Bluetooth. usb (entitled builds only; untested): every model as it is over USB |
| touchscreen | usb (HID digitizer), uinput | usb (Microsoft's touchscreen report layout), pointer (a synthetic pointer device, no HID device; 10 1809+) | iohid |
| pen | usb (HID digitizer), uinput | usb, pointer | iohid |
| camera | usb (UVC) | usb, mf (Win11 `MFCreateVirtualCamera`), dshow (a per-user DirectShow filter) | cmio (agent-hardware's camera extension; activated from a signed app only) |
| microphone | usb (UAC 1.0), pulse (a virtual source in PipeWire or PulseAudio) | usb, cable (an installed virtual audio cable) | hal (agent-hardware's Audio Server Plug-in) |
| speaker | usb (UAC 1.0), pulse (a virtual sink) | usb, cable | hal |
| headset | usb (UAC 1.0 speaker and microphone with HID call controls; `--battery` adds its own battery) | usb | hal (a microphone and a speaker of one name, and a HID device with its call controls and battery) |
| storage | usb (MSC, Bulk-Only + SCSI) | usb | diskimage (a raw disk image attached as a removable disk); usb (entitled builds only; untested) |
| serial | usb (CDC-ACM), pty | usb, com0com | pty |
| security key | usb (FIDO HID, CTAP 2.0) | usb | iohid |
| GPS | usb (CDC-ACM, NMEA 0183), pty | usb, com0com (a COM port; the Windows location service wants a sensor driver) | pty |
| sensors | usb (HID sensor hub) | usb (the in-box HID sensor driver: WinRT's Accelerometer, Gyrometer, LightSensor, Compass and OrientationSensor read it; its Magnetometer does not) | iohid |
| battery | usb (HID Power Device, a UPS) | usb (shown as the system battery) | iohid |
| smartcard | usb (CCID reader, PIV card) | usb (in-box CCID and PIV drivers; CNG takes the RSA card) | ifd (a reader of agent-hardware's reader driver; pivtoken takes the card) |
| printer | usb (Printer Class, IPP over USB; usblp, ipp-usb and CUPS) | usb (usbprint and the Microsoft IPP Class Driver) | network (the same IPP printer on a localhost port, announced with Bonjour; CUPS) |
| scanner | usb (eSCL over IPP-USB; ipp-usb and sane-airscan) | usb (usbprint and Windows' eSCL-over-USB WIA driver) | network (the same eSCL scanner on a localhost port, announced with Bonjour; ImageCaptureCore) |
| 3D printer | usb (CDC-ACM, Marlin's protocol), pty, network (OctoPrint's REST API on a localhost port) | usb, com0com, network | pty, network |
| midi | usb (USB MIDI 1.0; snd-usb-audio's rawmidi) | usb (usbaudio.sys; WinMM and Web MIDI) | coremidi (a CoreMIDI virtual source and destination per port) |
| network | usb (CDC-NCM; cdc_ncm) | usb (UsbNcm.sys) | dext (an Ethernet adapter of agent-hardware's DriverKit driver; development builds only), tunnel (agent-hardware's network extension, a packet tunnel; activated from a signed app only) |
| display | usb (GUD, where the kernel has `gud`) | idd (agent-hardware's IddCx driver, test-signed) | cgvirtual (a CoreGraphics virtual display) |

Cameras add *streams* to the model. `feed <id> <source>` points a camera at a pattern, an
image or a looping video. The camera streams at its own frame rate and repeats the newest
frame, as a real camera pointed at a still scene does. The UVC camera sends uncompressed
YUY2, at one size and rate chosen at plug time. It uses a bulk endpoint. UVC allows bulk or
isochronous, and bulk carries no per-packet descriptors over USB/IP. `ffmpeg` decodes files
into frames, so no codec lives in the binary.

Microphones take `feed` too. The source is a generated sound (`silence`, `tone[:hz]`,
`noise`) or an audio file. A file is decoded once to 48 kHz mono and played once. `--loop`
repeats it. Unlike video, sound is *pulled*. The microphone produces samples only as the
host reads them. So a clip starts when an app starts recording, and never plays to nobody.
`get` reports how far it has played. The UAC 1.0 microphone is 48 kHz mono 16-bit at full
speed. It sends one 96-byte isochronous packet a millisecond. It has a feature unit (mute,
volume). It applies that unit's settings and reports them, as a keyboard reports its LEDs.

Speakers are the reverse: the OS plays into them. `record <id>` captures what the OS plays,
until `record <id> --stop`. The stop reports the length and level, and can save a WAV. The
recording holds only what the host sent. If the host stopped the stream between sounds, that
silence is not in the recording. The UAC 1.0 speaker is 48 kHz stereo 16-bit at full speed.
It takes one 192-byte packet a millisecond on an adaptive isochronous OUT endpoint. The
server consumes these packets on its packet clock, so a player runs in real time. The
speaker's feature unit carries the OS's playback volume and mute. The speaker applies them
to the recording.

`--via pulse` makes both in the desktop's sound server instead, with no sound card. The
server is PipeWire (through pipewire-pulse) or PulseAudio. Both speak the PulseAudio
protocol, and the backend uses `pactl`, `pacat` and `parec`. Audio crosses the server's
socket, not a shared file, because the server may run elsewhere. WSLg's server, for
example, runs in its own distro.

- A microphone is a null sink that the daemon plays into. `module-remap-source` turns the
  sink's monitor into a source that apps record from.
- A speaker is a null sink whose monitor the daemon records.

`pactl subscribe` tells when an app starts or stops recording from the microphone, or
playing to the speaker. So a clip still waits for a listener, and a recording still holds
only what apps played. Volume and mute belong to the server. It applies them before the
daemon hears the speaker, and after the daemon feeds the microphone. Modules are named
after the daemon's pid. A plug unloads any modules that a dead daemon left. This is
verified on WSLg's PulseAudio, and on PipeWire 1.0 with WirePlumber.

A headset is one USB device with both of these and a HID interface, as a wired USB headset
is. Apps such as Teams, Zoom and Meet pair its microphone with its speaker, and take its call
buttons, only when one device carries all three. It is a composite device of class 0 with
four interfaces and no IAD:

- Interface 0 is UAC 1.0 audio control. Its header lists interfaces 1 and 2. The speaker
  path is a USB streaming input terminal, a feature unit and an output terminal of type
  0x0402 Headset. The microphone path is an input terminal of type 0x0402, a feature unit
  and a USB streaming output terminal. The two 0x0402 terminals name each other in
  `bAssocTerminal`. That pair is how UAC 1.0 (Terminal Types 1.0, section 2.4) says one
  bidirectional headset, rather than separate headphones (0x0302) and a microphone.
- Interface 1 streams the speaker: 48 kHz stereo 16-bit on an adaptive isochronous OUT
  endpoint, as the speaker does.
- Interface 2 streams the microphone: 48 kHz mono 16-bit on an asynchronous isochronous IN
  endpoint, as the microphone does.
- Interface 3 is HID with an interrupt IN endpoint. Its LEDs come back as SET_REPORT on
  endpoint 0.

The audio paths reuse the speaker's and microphone's code. `uac` builds the descriptors of
all three devices from the same terminal, unit and interface builders. The capture side
(`uac::Capture`) and the playback side (`speaker::Playback`) are shared, so `feed`,
`record` and the feature units behave as they do on the separate devices.

The HID interface has two reports. Report 1 is a Telephony Headset collection (HID Usage
Tables, page 0x0B). It has Hook Switch (0x20) and Flash (0x21) as absolute bits, and Phone
Mute (0x2F) as a relative bit. A relative bit counts as a press in every report that sets
it, so only the report for mute going down sets it, and holding mute is one press. Its output report holds the LED page's Off-Hook (0x17),
Ring (0x18), Mute (0x09) and Hold (0x20). Report 2 is Consumer Control, with Volume
Increment, Volume Decrement and Play/Pause. These are the usages that headsets send, so each
OS treats them as call buttons rather than as a keyboard. The hook switch is a level: holding
`hook` means off hook, in a call, and releasing it hangs up. `press hs1 hook` is a short
off-and-on, which a softphone reads as answer then hang up. `release_all` puts the hook back
last, so a call ends after the other buttons are let go.

On Linux, hid-input maps Phone Mute to `KEY_MICMUTE` and the consumer usages to
`KEY_VOLUMEUP`, `KEY_VOLUMEDOWN` and `KEY_PLAYPAUSE`, on two event nodes. It leaves the hook
switch and Flash unmapped. Softphones read those from hidraw or WebHID, as they do on real
headsets. The kernel's `LED_MUTE` comes back as the output report. udev's
`78-sound-card.rules` sets `SOUND_FORM_FACTOR=headset` because the product name holds
"Headset", and WirePlumber shows the device with form factor headset and a "Headset
Microphone" input. This is verified on WSL's kernel 6.18 with PipeWire 1.0. On Windows 11
over usbip-win2, usbccgp splits it: usbaudio takes the audio, and HidUsb the call controls.
Windows' own HID telephony driver (UMDF) takes the Telephony collection as a "HID-compliant
headset". Its endpoints are "Headset Earphone" and "Headset Microphone", of form factor
Headset. Hook, flash and the battery report reach an app that opens the collection, and an
output report from it comes back as `observed.leds`. On macOS a
headset is three devices: two of the audio plug-in's, and a HID one (see [macOS](#macos)).

A headset is not a default sound device. `plug headset --default` is refused, because the
default role is one direction and a headset has two. A headset `--via bluetooth` is wireless
earbuds, a Classic device described with the other Bluetooth devices below.

Storage is a USB stick. It uses the mass storage class, with Bulk-Only Transport carrying
SCSI (SPC-2, SBC-2). Every OS's in-box driver takes it. Its medium is an image file. That is
either a new sparse FAT image, or an `--image` served in place. A new image is blank or
holds a copy of `--from <dir>`, and is deleted at unplug. `files <id> [--out <dir>]` reads
the image's filesystem as the host left it. The disk is removable. So when the host ejects
it, the device stays present with no medium, as a card reader would. `get` reports this.
There is no agent-side eject. Unplugging is pulling the stick, which is what agents test
against.

A serial port is CDC-ACM (CDC 1.2, PSTN subclass) behind an interface association. So
Linux, Windows 10+ and macOS bind their in-box drivers. The agent plays the device. `send`
queues bytes for the host. What the host writes collects, up to 1 MiB, until `read` or
`expect <pattern> [--regex]` consumes it. A timed-out `expect` consumes nothing. It fails
with `TIMEOUT` and shows what did arrive. Bytes move at bus speed, as on any native USB
serial device. The host's line settings, DTR/RTS and breaks are reported in `get`, but not
enforced.

In the other direction, `signal` sets the modem status that the device reports in
SERIAL_STATE notifications on its interrupt endpoint (PSTN 1.2 §6.5.4). Carrier, DSR and
ring are levels. Break, framing, parity and overrun errors are pulses of one notification
each. The host's driver counts them; on Linux, through TIOCGICOUNT. A break also reaches the
reader as a 0 byte. Up to 64 notifications wait for a host that is not polling.

`--via pty` serves hosts without vhci-hcd, such as containers and kernels without USB/IP.
The daemon holds a pseudo-terminal's master, and programs open `/dev/pts/N`. A GPS receiver
on a pty writes the USB receiver's NMEA epochs each second, as macOS's pty does. So gpsd
reads either one. The pty is set raw, since a serial port carries bytes. It is opened and
closed once at plug. After that, the master reports a hangup until a program opens the
port, and that is how `open` is known. A pty has no modem lines or breaks. So `signal` on a
pty is `UNSUPPORTED` rather than ignored. Linux's pty driver forces 8 data bits and no
parity (`pty_set_termios`), and `line` reports the settings as they are. What the agent
sends while no program has the port open waits for the next program that opens it.

Touchscreens and pens are HID digitizers (HID Usage Tables, Digitizers page 0x0D). They use
Microsoft's documented layouts, which Windows and Linux both read.

- The touchscreen reports ten contacts in parallel. Each contact has tip, confidence,
  contact id, x and y. The report also has a scan time and a contact count.
- The touchscreen carries the Contact Count Maximum and Input Mode feature reports. Linux's
  hid-multitouch and Windows switch it into multi-touch mode, and `get` shows the mode they
  set.
- A lifted contact is reported once with its tip up, and then dropped.
- The pen reports tip, barrel, invert, eraser and in range, x, y, pressure (0..4095) and
  tilt (±90°).
- Both have a physical size: a 15.6" 16:9 panel, 344 x 194 mm. So the OS treats them as
  direct (screen) devices. Their coordinates are 0..32767, which the OS maps onto a
  display.

uinput builds the same devices with multi-touch protocol B (one slot per finger, with
tracking ids) and `INPUT_PROP_DIRECT`. WSL's kernel has no hid-multitouch. There the USB
touchscreen falls to hid-generic, which reads only one pointer. A backend can name such a
limit as a `caveat` for a kind. `plug` without `--via` then prefers a backend that has no
caveat.

Agents give points as fractions of the screen, never as pixels. So the same command lands in
the same place at any resolution. Gestures are paths that the daemon plays at 125 Hz, one
frame every 8 ms.

A security key is a FIDO2 authenticator (CTAP 2.0) behind CTAPHID. CTAPHID is the HID
framing that every OS and browser uses for USB keys. The key is a HID interface in the FIDO
usage page (0xF1D0), with 64-byte interrupt IN and OUT endpoints. The key:

- makes and uses ES256 credentials, discoverable or not;
- uses "packed" self-attestation: the credential key signs, and no certificate claims a
  vendor;
- implements PIN protocol 1: set, change, token, retries, and the three-strikes lockout;
- implements reset;
- offers no U2F (INIT says NMSG).

A fixed AAGUID names it as agent-hardware's. The agent does the touch. With `auto`, the key
grants user presence at once. With `manual`, the key parks the request and sends keepalives
(UPNEEDED) every 100 ms. It waits until `approve`, `approve --deny`, the host's CANCEL, or
30 s. Each request is answered on its own thread, so the USB transport keeps sending
keepalives in the meantime. Credentials and the PIN live in the daemon's memory, so a key
is new each time it is plugged. The obvious next step is keeping a key across sessions
(`--state <file>`). That needs the private keys on disk.

A GPS receiver is a CDC-ACM serial port, as most USB receivers are. It writes an NMEA 0183
epoch at the top of each second: RMC, GGA, GSA, GSV and VTG, with talker GP. If the host has
not read all of the last epoch, the rest is dropped first, as when a receiver's small buffer
overflows. So a program that opens the port late reads the newest position, not a backlog.
A route is interpolated along great circles, using haversine distance and initial bearing.
It moves at the route's speed, starting from the time the route was given. No standard USB
class carries location to an OS's location service. Windows wants a sensor driver, and
Linux's GeoClue reads gpsd or ModemManager. So a serial receiver is what reaches the most
programs.

Sensors are a HID sensor hub (HID Sensor Usage Tables, usage page 0x20). The hub is one
application collection. It holds an accelerometer, gyroscope, compass, ambient light sensor
and device orientation. Each sensor is a physical collection with its own report ID. Each
has an input report and a feature report:

- The input report holds sensor state, event and values.
- The feature report holds connection type, reporting state, power state, sensor state,
  minimum and current report interval, and sensitivity.

This is the layout that Windows' in-box driver and Linux's hid-sensor-hub read. Values are
fixed-point with a unit exponent. The units are milli-g, milli-degrees a second, milligauss
and centilux. The orientation is a quaternion in ten-thousandths.

Windows holds the descriptor to Microsoft's "HID Sensors Usages" paper, and drops a sensor
that strays from it. A compass must report its heading. Here the heading comes from the
field, for a device lying flat. Per-field properties must sit on the usages the paper
lists. Windows makes the compass a raw Compass 3D sensor, which WinRT does not read.
WinRT's Compass and OrientationSensor read the aggregated device orientation (HID 0x8A)
instead. The hub computes it from the accelerometer and magnetometer readings, as a
tablet's sensor hub does from its own. No HID sensor reaches WinRT's Magnetometer. It reads
a type that only sensor class extension drivers create.

A sensor reports on change. It also reports periodically, at the host's interval, while its
reporting state is "all events" and its power state is D0. A GET_REPORT for input answers
with the current value. That is how Linux reads a raw IIO value. Named arrays (reporting
and power state) count from 1, as Linux's driver assumes.

A battery is a HID Power Device (USB Power Device Class 1.0). It is a UPS application
collection with a PowerSummary. Windows maps this layout to the system battery, and UPower,
NUT and apcupsd read it through hiddev. The reports are:

- Report 1 (feature) holds the constants.
- Report 2 (input and feature) holds the charge in percent, the seconds left, and the
  status bits. The bits are charging, discharging, AC present, battery present, below the
  low limit, time expired, needs replacement, and shutdown imminent.
- Reports 3 and 4 (feature) hold the two limits the host may set: warning and low
  capacity.

Windows' hidbatt shapes two of these choices. First, it polls only feature fields marked
Volatile, and ignores the input report. So report 2's features carry the Volatile bit.
Second, it moves the low limit to the level it next wants to hear about. It does this by
writing a report with only that field filled. So each limit has a report of its own.
Capacities are in percent (capacity mode 2). So Windows has a charge and an AC state, but no
mWh figures.

A battery plugged into the host is the host's battery, so the OS acts on it. On battery
power at its critical level, Windows sleeps, hibernates or shuts down, as the power plan
says. UPower takes its critical action. The daemon reads that policy: the active plan's
BATLEVELCRIT and BATACTIONCRIT on Windows, and UPower.conf. It refuses a state that would
trip the policy with `DISRUPTIVE`, unless the request says `allow_critical`. In a VM, the
guest is what goes down, which is the point, so nothing is refused there. An agent testing
low batteries on its own host once hibernated it. That is why the guard is the honest
default.

A peripheral can have a battery of its own (`plug gamepad --battery`, `plug headset
--battery`). That battery is not the
host's, so it is not a Power Device: a wireless controller or headset reports its charge with
HID Battery Strength (Generic Device Controls page 0x06, usage 0x20). Core keeps it in the
kind's `State` as a `PeripheralBattery` (level, plugged, charging), and
`DeviceKind::carries_battery` lists the kinds that may have one. `battery <id>` sets it, as it
sets a battery device, and the daemon hands the new state to `Device::report`.

`hid::with_battery` adds the battery to an unnumbered report descriptor. The device's own
reports become report 1, and report 11 holds Battery Strength (0..100) and Battery System
Charging (0x85:0x44, one bit). The battery has a report of its own because Linux reads the
charge with a GET_REPORT before any input report arrives, and takes the byte after the report
ID (`hidinput_query_battery_capacity`). hid-input registers a `power_supply` of scope Device,
`hid-<serial>-battery`, the kind of supply UPower lists as a device's battery (the guest below
had no UPower to check). It updates the charging state
only from input reports, which usbhid polls only while a program has the device open, as with
a real controller. It has no "full" state, so a full battery on its cable reads Discharging.
This is verified in an Ubuntu 24.04 guest (Linux 6.8): the charge followed each change at
once, and the charging state followed while a reader held the event node open. WSL's kernel
lacks `CONFIG_HID_BATTERY_STRENGTH`, so there it is only a HID report. uinput cannot carry a
battery (evdev has no battery events), and the wired Xbox 360 protocol has no battery field.
So both refuse `--battery`, and `plug` without `--via` picks a backend that can carry it.
The headset's report descriptor already has report ids, so it appends the same report 11
items (`hid::battery_items`) instead of going through `with_battery`.

A smart card reader is CCID 1.1, the class every OS has a driver for. It has one slot, short
APDU exchange, and T=1. Behind it is a PIV card (NIST SP 800-73-4). The card supports:

- SELECT;
- GET DATA, for the CHUID, the authentication certificate, and the discovery and key
  history objects;
- VERIFY;
- CHANGE REFERENCE DATA;
- GENERAL AUTHENTICATE: ECDSA P-256 over a digest the host gives, or the RSA-2048
  private-key operation on a block the host padded;
- command chaining for long commands, and 61xx/GET RESPONSE for long answers.

Insertion and removal are NotifySlotChange messages on the reader's interrupt endpoint.
Removing the card forgets a verified PIN. Card management (PUT DATA, key generation) is left
to plug time, where `--cert` and `--key` put an identity on the card.

Windows' in-box PIV minidriver (msclmd.dll) binds the reader and card, and reads the
certificate. But it decodes a certificate's public key only as RSA (RSA_CSP_PUBLICKEYBLOB).
So it maps no key container for a P-256 card: certutil says "Missing stored keyset", and CNG
lists no key. That is why `--algorithm rsa2048` exists. Windows files that key as a
key-exchange key, and signs and decrypts with it. The certificate's key usage says both.

On Linux, pcscd's libccid drives only the readers that its Info.plist lists by vendor and
product id. This includes its class driver. So `setup` adds 1209:000f there, as libccid
documents for a new reader. pcsc-lite's polkit policy serves only active local sessions.
`setup --pcsc` adds a rule for the group. It is opt-in, because the rule opens every
reader, not just this one.

A printer is a Printer Class 1.1 device (1209:0011) with three interfaces:

- 7/1/2, bidirectional. It answers GET_DEVICE_ID with an IEEE 1284 id, and GET_PORT_STATUS
  with the paper-empty, select and not-error bits. Bytes written to it are a raw job, ended
  when nothing arrives for 2 s.
- Two 7/1/4 interfaces, IPP over USB (USB-IF's IPP USB 1.0). Each carries one HTTP/1.1
  connection over its bulk pipes. ipp-usb wants two, so that a status query can run beside a
  print job.

Behind the IPP interfaces is a minimal IPP Everywhere printer (RFC 8010 and 8011, PWG
5100.14). It supports Get-Printer-Attributes, Print-Job, Validate-Job, Create-Job,
Send-Document, Cancel-Job, Get-Job-Attributes and Get-Jobs. It takes PDF, PWG Raster and
Apple Raster, the three formats IPP Everywhere clients send. It keeps each document as it
came. `jobs` decodes the two raster formats to PNG, because their run-length encoding is
simple and fixed. Rendering PDF or PostScript would need an interpreter, and the files are
already what a reader wants.

The agent's conditions (out of paper, jam, offline, toner low) live in core's
`PrinterState`. The printer reports them as `printer-state` and `printer-state-reasons`, and
in the port status. A stopped printer accepts jobs and holds them as `processing-stopped`, as
a real printer's queue does, so the host's spooler shows the job waiting rather than failed.

The printer is verified end to end like this:

- In WSL, usblp binds the raw interface, and an IPP client over usbfs gets the attributes and
  prints a PWG Raster job.
- In a QEMU Ubuntu guest, ipp-usb and CUPS make a driverless queue of it. `lp` prints, CUPS
  sends Apple Raster, and `lpstat` shows a jam the agent set.
- In WSL with cups and ipp-usb installed, the same: `lp` prints a text file, which arrives as
  a one-page PDF that reads what was sent. Out of paper shows in `lpstat`, and the next job
  waits until `printer ready`. ipp-usb detaches usblp as it takes the printer, as it does a
  real one, so `/dev/usb/lp0` lasts only until ipp-usb starts.
- Windows 11 binds usbprint and makes a queue with the Microsoft IPP Class Driver. Apps print
  PDF to it, and a paper-out condition shows as the printer's status.

A 3D printer is a simulated machine, `Machine` in core's `printer3d.rs`, with G-code's own
rules beside it in `gcode.rs`. No USB class exists for 3D printers. They are serial ports that
speak G-code, or print servers on the network, so those are the two ways in:

- **Serial.** The printer is behind a CDC-ACM port over USB, and behind any other backend's
  serial port (`SerialPrinter` wraps a pty or a com0com pair). It speaks Marlin's protocol,
  which most hosts and slicers call their default.
- **Network.** `PrintServerBackend` serves OctoPrint's REST API on 127.0.0.1, because every
  slicer with a "send to printer" button has OctoPrint among its host types. It is the same
  code on every OS, in `agent-hardware-usb`. It shares `LoopbackServer` with macOS's printers
  and scanners. It wants its API key with every request, as OctoPrint does. Without that, any
  web page in the computer's browser could post a print to a localhost port.

The machine has no thread and no clock. Its holder says how much time passed, and gives and
takes bytes. So tests are exact, a web page can run it, and `speed` is a multiplication. A tick
runs from one event to the next (a move ends, a heater arrives), so a sped-up print comes out as
a slow one does. Commands take effect in Marlin's order: a move is answered once the planner has
room for it, and `M109`, `G4` or `M400` once it is over.

What it does not do is part of the design. It has no acceleration, and it judges no print: it
says what was laid, and the agent compares. A jam is silent, because most printers have no sensor
for one. `jobs` measures the part from the G-code as it ran, with the slicer's comments telling
the model from its skirt where a file has them, and draws it by running the G-code again.

A streamed print has no name, start or end on the wire. Marlin's print timer has the same
problem, and its answer is used: waiting for heat starts a print, and both heaters off ends one.

The 3D printer is verified like this:

- On macOS 27.3 and on Linux (a container, kernel 7.0), the probe's two scenarios pass: a host
  prints over a pty, with a corrupted line and a filament runout, and a slicer's upload prints
  through the print server.
- In unkernel, Linux enumerates the USB device byte for byte.
- On macOS, PrusaSlicer 2.9.8 uploads to the print server with its own "Upload and Print", and
  the print pauses for filament and goes on. The layers, filament and size `jobs` gives match
  the slicer's, and so they do for a print streamed over the pty.
- On macOS, OctoPrint 2.0.3 connects over the pty and prints. It follows a filament runout, the
  printer's pause, resume and cancel buttons, thermal runaway and M112, and it writes files to
  the SD card and prints them from there.
- Not yet seen: `cdc_acm` or `usbser.sys` bound to it, com0com, and other slicers.

A scanner is the same Printer Class device (1209:0013) with only the two 7/1/4 interfaces.
A raw interface would carry nothing for a scanner, and leaving it out keeps usblp off it.
Behind the interfaces is an eSCL scanner (Mopria eSCL 2.63): `ScannerCapabilities`,
`ScannerStatus`, a POST to `ScanJobs` that answers 201 with the job's `Location`,
`NextDocument` for each page, and DELETE for the job. This is how USB multifunction printers
scan, and the only driverless scan protocol both Windows and Linux speak over USB.

The scanner is both a kind of its own and an option of the printer:

- `plug scanner` is what an agent asks for when it wants to test scanning. It needs no print
  queue and no print state.
- `plug printer --scanner` is the multifunction printer most scanners are. Both protocols
  share one `UsbPrinter` and one HTTP router: requests under `/eSCL/` go to the scan service,
  and the rest to the IPP service. So ipp-usb and Windows see one device with both services,
  as they do a real MFP.

The two share everything below the router: descriptors, the IPP-USB connections, the IEEE
1284 device id (`CLS:SCANNER` alone, or the printer's with the scanner beside it) and the
port status. The scanner's conditions (jam, cover open, offline) live in core's
`ScannerState`. On a multifunction printer they sit beside the printer's in `PrinterState`,
because a printer jam does not stop the glass.

What the agent loads is decoded by the daemon, and bounded before it is: one page for the
glass, 50 for the feeder, 64 megapixels a page and 256 megapixels a load, each counted from the
file's headers or a PDF's page count and MediaBox before anything is decoded or rendered. A
PDF page larger than the glass is rendered at the scale that fits it, as it is shrunk to fit
anyway, so a MediaBox of any size costs at most the glass at 200 dpi. The decoders are `png`,
`zune-jpeg` and `hayro` for PDF, all pure Rust. The `agent-hardware` crate therefore needs Rust 1.92, which
hayro does; the other crates keep 1.85. Decoding stays out of `agent-hardware-usb`, so the
wasm build carries no PDF renderer. A page is kept as RGB at its own size. Rendering what the
host asked for happens when it fetches the page with `NextDocument`: area-averaged to the
resolution, cut to the region, turned to grey or thresholded to black and white, and
encoded as JPEG (`jpeg-encoder`), PNG (`png`) or a one-image PDF written by hand. Doing it
then, rather than when the job is made, keeps a job that is never fetched cheap. The eSCL
service answers `NextDocument` with the rendering still to do, and the device runs it on a
thread of its own. Meanwhile the device keeps answering control requests and the other
IPP-USB connection, as ipp-usb expects of a scanner it polls for status. Requests behind the
page on the same connection wait for it, as HTTP/1.1 answers in order. A connection that
restarts while a page renders (a new configuration, or SOFT_RESET) drops it, so the new
client never reads an answer to a request it did not send. wasm has no threads, so there the
page renders where the request is handled. A 600 dpi colour page (36 megapixels) takes about
half a second. That is fast enough only optimized, so the
workspace builds `agent-hardware-usb` and the codecs optimized in dev builds too.

The scanner is verified end to end like this:

- In WSL, the kernel enumerates it, and an eSCL client over usbfs, as ipp-usb drives it,
  scans: a loaded PNG comes back pixel for pixel at 100 dpi, and regions, grey, black and
  white, PDF and a two-page feeder job are right. A jam refuses a feeder scan with 409, and
  offline shows as `Stopped` with 503. The multifunction printer does the same beside usblp's
  `/dev/usb/lp0`.
- In WSL with ipp-usb and sane-airscan installed, `scanimage` finds the scanner through
  Avahi. It scans the test page in colour, and a three-page feeder batch in grey that stops
  with "Document feeder out of documents". The feeder's first page was a page just printed
  through CUPS, so this also checks printing and scanning back.
- Windows 11 binds usbprint, and its eSCL-over-USB driver (`SWD\ESCLUSB`) makes a WIA
  scanner. WIA scans the loaded picture pixel for pixel, and the feeder's pages. WIA's
  scripting `Transfer` returns one page, although the driver fetches the whole feeder in one
  job. Windows also makes a print queue for the scanner, as for any IPP-USB device.

`--absolute` makes a mouse report where it is, as QEMU's usb-tablet does. It uses the boot
mouse's report, with X and Y as absolute 16-bit items (Logical 0..32767, Input
Data,Var,Abs, HID 1.11 §6.2.2.5). So the host needs no other driver.

- Windows' mouhid maps it onto the primary display (`MOUSE_MOVE_ABSOLUTE`).
- Linux's hid-input gives ABS_X/ABS_Y with mouse buttons, which libinput takes for a
  tablet-like pointer.
- macOS moves its cursor on the main display.

Every report carries the position, which core keeps in `State::Mouse::at`. So a click lands
where the mouse is. Its product id is 0x0010, since hosts keep quirks by id. uinput builds
the same axes. `sendinput` sends `MOUSEEVENTF_ABSOLUTE` over the primary display. `cgevent`
posts the point on the main display.

`--xinput` makes a gamepad an Xbox 360 controller. Most Windows games read gamepads only
through XInput, and XInput serves only devices that Microsoft's xusb22 driver binds. The
controller is a vendor-specific interface (class FF, subclass 5D, protocol 01). It has a
20-byte input report on an interrupt IN endpoint. Rumble and LED commands arrive on an
interrupt OUT endpoint. Windows binds xusb22 by the compatible id XUSB10. The device gives
that id through Microsoft OS 1.0 descriptors: string 0xEE, then the extended compat ID
request. So it needs no Microsoft vendor id. Linux's xpad takes the same interface by class,
for any vendor, 0x1209 included, and reports it as "Generic X-Box pad". In a Linux guest,
xpad reads the buttons, sticks and triggers, and lights the player LED. It also passes a
game's force-feedback rumble back to the device, and `get` shows it. Windows' xusb22 binds it
too, on a host and in a guest, and XInputGetState reads it. Its product id is 0x0017, not the
HID gamepad's 0x0003. With one id for both, browsers in a Windows 11 guest did not see a
controller plugged after a HID gamepad, though XInput did.

`--model` makes a gamepad a real controller, so that the driver written for it binds: games
and SDL treat these pads by name, read their motion sensors and touchpads, and set their
lights. Each speaks its controller's USB protocol, as Linux's drivers read it, and uses the
controller's vendor and product ids, since those drivers match nothing else. They share
`UsbFunction::Pad`, a `Controller` that takes the whole pad state and gives back what the host
set (`observed`).

- `dualsense` and `dualshock4` are HID devices that `hid-playstation` drives. The 64-byte
  input report carries sticks, buttons, triggers, the gyro and accelerometer, two touchpad
  fingers and the battery. The driver reads the pairing, firmware and calibration feature
  reports first, and refuses a pad that lacks one. The calibration makes the motion units
  exact: 8192 per g, and 1024 per °/s after the driver's scaling. Output reports on the
  interrupt OUT endpoint set rumble, lightbar, player LEDs, the mic LED and the adaptive
  triggers' effects.
- `dualsense-edge` is a DualSense with its own product id and four more buttons, in bits that
  the DualSense leaves at 0.
- `switch-pro` is a HID device that `hid-nintendo` drives. The driver handshakes over USB
  commands (0x80), then sends subcommands that the pad answers in 0x21 reports: device info,
  SPI flash reads of the factory calibration, report mode, IMU and vibration enables and
  LEDs. The pad then streams report 0x30 every 15 ms, so the function ticks. Nothing goes out
  between the stream's reports: the driver dates the IMU samples by its average gap between
  reports (15 ms to start with), not by their arrival, so an extra report would run motion
  time fast. A change waits for the next report, and changes quicker than that queue, one
  per report, so a short tap is still seen.
- `switch2-pro` has a HID interface for reports and a vendor one whose bulk endpoints take
  commands. The driver reads the serial number and calibration from the flash, enables features
  and starts the reports, and the pad sends none before that. The report both drivers choose
  holds no rotation speed: it holds how the pad is turned, as a quaternion, with a clock in
  ticks of 1.25 ms, and the driver divides the difference. So the pad turns an orientation of
  its own by the speed that was set. It sends a report every 5 ms, not the real 4: SDL divides
  800 by the ticks between two reports as whole numbers, which is exact for 4 ticks and not for
  3. A Microsoft OS descriptor, which the real pad lacks, has Windows bind WinUSB to the vendor
  interface, so that libusb can open it. The audio interfaces are left out.
- `steam-controller` is Valve's of 2026, which `hid-steam` and SDL drive on its cable. One
  vendor HID collection carries the state, the battery and the haptics, and feature report 1
  carries commands. Its serial number keeps to 13 characters, as the kernel names a thermal zone
  after it and refuses the battery if the name is too long. The mouse and keyboard that the real
  one imitates until a driver takes it are left out: an agent that wants those plugs them.
- Joy-Cons are left out. A pair is two controllers that the driver or the app joins into one, so
  it would take two devices behind one gamepad.
- `xbox-series` and `xbox-elite2` speak GIP, the Xbox One protocol, on a vendor interface
  (FF/47/D0) that xpad binds for Microsoft's vendor id. xpad's power-on packet starts the
  input packets. xpad powers the pad on each time a program opens it, and polls only while it
  is open, so each power-on drops the packets that waited and starts from the pad as it is.
  The guide button has a packet of its own. The Elite 2 reports bcdDevice below 5.0, so xpad
  reads its paddles where that firmware put them: P1 to P4 in bits 0 to 3.
- On Windows, `dc1-controller` drives the GIP pads. The exchange follows Microsoft's open
  specification, MS-GIPUSB. The pad says hello every 500 ms. Windows asks for its metadata,
  which lists its messages and interfaces, and then starts it. Windows next authenticates a
  controller as licensed hardware, with keys these pads do not have. But the specification
  (5.1) has controllers for a PC list an interface in their metadata that opts out of this over
  USB, and these pads list it. Windows then says at once that the authentication succeeded.
  Without that interface it asks four times over about ten seconds and resets the pad. The
  specification gives the opt-out for a PC, not for an Xbox console.
- The metadata says what the input report holds. The Series lists the console function map,
  where share is, and the "dynamic latency input" after it, which puts share where xpad looks
  for it. The Elite 2 lists its paddles. Windows keeps both from apps: Windows.Gaming.Input
  showed nothing for any byte after the sticks, nor did Windows ask a pad with newer Elite
  firmware for its separate paddle reports. By the specification, Windows may cache metadata
  by the ids and firmware version until it restarts.
- `xbox360` is the `--xinput` controller above.

Battery formats follow the controller: the PlayStation pads give a level in tenths and a
charging state, the Switch pad a level of 0 to 4 with charging and powered bits, the Switch 2
pad a level of 0 to 9 and a voltage, and the Steam Controller percent. The Xbox
pads have no battery field over USB, so they refuse `--battery`. Motion uses the sensor hub's
frame (x right, y away from the player, z out of the face, accel as the pull of gravity), so
`sensor` means the same on a hub and on a pad. Each function maps that frame onto its
controller's axes.

A display is a GUD device (include/drm/gud.h). Vendor requests on endpoint 0 describe the
display: descriptor, formats, connectors, modes and EDID. They also carry the host's state:
mode check and commit, and controller and display enable. Each update is a SET_BUFFER that
names a rectangle, followed by its pixels on a bulk endpoint. The display offers:

- XRGB8888 only. This is the format compositors draw in. Offering RGB565 would make the
  host pick 16 bits.
- no compression;
- one HDMI connector, always connected;
- CVT reduced-blanking modes: the native one, preferred, then standard smaller sizes.

The EDID (1.4) gives a physical size at 96 dpi, so desktops choose no scaling. A failed
request stalls, and GET_STATUS says why. Transfers are capped at 256 KiB (the descriptor's
max_buffer_size). With whole frames (4 MB at 1280x800), QEMU 8.2's xHCI never delivered
gud's scatter-gather transfers, on four boots out of four. With the cap, they went through
every time.

The device keeps the picture. `screenshot` encodes it as a PNG. `record` samples it on a
frame clock, as a capture card on the monitor's input would. It pipes the frames to ffmpeg,
which encodes H.264 into a temporary Matroska file. The H.264 preset is ultrafast, so a 4K
screen keeps up on one core. `--stop` copies the file into mp4, mkv or mov without encoding
again, or encodes it as webm or gif. Frames are always the panel's native size. A smaller
mode is scaled to fit and letterboxed. A blank screen is black. So a recording survives
mode changes, and its time is wall-clock time. Between updates, the picture the OS last
sent is held, as a panel does. Windows has no GUD driver. There, a display is a monitor on
agent-hardware's own IddCx driver (`--via idd`, see [Windows](#windows)).

A MIDI device is a USB MIDI 1.0 device (USB Device Class Definition for MIDI Devices 1.0,
1209:0014). It has two interfaces:

- An Audio Control interface (class 1, subclass 1) with only its header, which names the
  MIDIStreaming interface. The MIDI spec requires it, and every host's audio driver looks
  for it.
- A MIDIStreaming interface (1/3) with one bulk endpoint each way. Each port (`--ports`, 1 to
  16) is a cable. A cable has four jacks, as in the spec's Appendix B: an embedded IN and an
  external OUT jack for what the device sends, and an external IN and an embedded OUT jack
  for what the host sends. The bulk endpoints' class-specific descriptors list the embedded
  jacks, one per cable.

Both ways carry 4-byte USB-MIDI event packets: a cable number and a Code Index Number,
then up to three MIDI bytes (spec §4). The device splits a SysEx into CIN 4 packets of
three bytes and ends it with CIN 5, 6 or 7. It reads the host's packets the same way. It
feeds the bytes into a MIDI 1.0 parser for each cable, so running status and a real-time
byte inside another message come out right, as they would from a 5-pin DIN port.

MIDI messages are not `InputEvent`s. A SysEx has any length, so a message cannot be `Copy`.
Like a serial port, the device has its own trait, `MidiPort`, with `send` and an inbox that
`read` and `expect` use. Core's `MidiState` keeps the notes held on each port and channel,
so `release` lets go of them. The inbox keeps up to 100,000 unread messages, or 16 MiB of
them, since a SysEx can be 64 KiB. It drops the oldest past that, and `get` counts what it
dropped. `read` and `expect` take turns on a lock of their own, so a `midi` or `play` goes
through while an `expect` waits.

The device holds up to 64K event packets for the host, which reads them only once an app
opens the port. Past that it drops the oldest whole messages, never part of one, and `get`
counts them as `lost`. A new SET_CONFIGURATION starts both ways over: the parsers forget a
half-received message, and the rest of a message the host was reading is dropped, since the
host's own parser starts afresh too. Whole messages still queued stay.

MIDI 2.0 is not offered. USB MIDI 2.0 puts Universal MIDI Packets on alternate setting 1 of
the same interface, and hosts fall back to MIDI 1.0 when it is absent.

macOS has a non-USB backend, `coremidi` (see macOS below). Others are possible but not built:
an ALSA sequencer client on Linux, and the Windows MIDI Services loopback on Windows. Each
would show apps a port without a device behind it.

The MIDI device is verified end to end like this:

- In WSL, snd-usb-audio binds it and makes `/dev/snd/midiC<n>D0` with a subdevice for each
  port. Bytes written there, with running status and SysEx, come back from `read` on the
  right port. What `midi` and `play` send arrives on the right subdevice. WSL's kernel has no
  `snd-seq`, so the ALSA sequencer is not verified.
- Windows 11 binds `usbaudio.sys`. WinMM lists its ports both ways, and messages pass both
  ways on each port, SysEx included. Chrome's Web MIDI passes the probe's scenario.

A network adapter is a USB Ethernet adapter, CDC-NCM (USB CDC 1.2, NCM 1.0): a
communication interface with the Ethernet and NCM functional descriptors, and a data
interface whose alternate setting 1 carries frames in NTB16 blocks. NCM is the class that
Linux (`cdc_ncm`), Windows 10 2004 and later (`UsbNcm.sys`) and macOS all bind in-box.
Windows has no ECM driver, and RNDIS is deprecated. Four things are left out:

- Wi-Fi: USB has no Wi-Fi class, and every chip needs a vendor driver.
- Bridging to the real LAN: the way out is the daemon's own sockets, so the host's firewall,
  VPN and proxy still apply.
- Intercepting HTTPS: that needs a CA in the host's trust store, which is a security setting.
- Cellular modems.

There is no Linux TAP backend either. NetworkManager makes no automatic connection for a TAP
device, so it would never run DHCP there.

What makes it useful is the other end of the cable. That is `Lan`, in core: one object that
takes the host's frames and returns frames for the host, with no threads, files or clock of
its own. The transport calls `poll(now)`, so it builds for wasm and behaves the same under
every backend. It plays a gateway: DHCPv4, ARP, ICMP and ICMPv6 echo, the router
advertisement with RDNSS and DNSSL, neighbour discovery, and DNS. Its own packets are written
by hand (`network/wire.rs`). TCP is ended by smoltcp, on the IP medium behind that, for the
HTTP responder, the captive portal and the NAT; `Lan` decides each connection by the rules
before smoltcp sees it. The NAT's sockets are the daemon's, behind a trait (`Uplink`) whose
calls all return at once, so core still has no sockets or threads. The agent's part is `NetworkState`, which the
`network` verb changes like the printer's conditions: fake hosts, DNS overrides, flow rules,
and the link's conditions. Every frame passes the conditions in each direction on a queue
with its own due time. A seeded xorshift picks the frames `loss=` drops, so a run repeats.

The adapter must not take over the computer it is plugged into. So on the host it offers
only addresses unless asked (`--route link`), and a default route is DISRUPTIVE without
`--allow-default-route`. In a guest the default route is the point, and it is the default.
The subnet is picked from 198.18.0.0/15, clear of the host's routes. Nothing sets the
adapter's route metric: DHCP has no option for it, and changing it would be a host setting.
So under `--route default` on the host, the adapter's default route competes with the
computer's own, and Windows 11 gives both the same metric and sends traffic both ways.

Both MAC addresses are locally administered and start `02:41:48` ("AH"). The host's comes
from the device's serial. The gateway's follows the subnet, because Windows and
NetworkManager know a network by its gateway's MAC address, so one subnet is one remembered
network, not one per plug. Under `--route link` and `domain` there is no router, and Windows
files every plug under its one "Unidentified network". Removing remembered networks at unplug
would be a host setting, so it is not done.

The NAT's `Uplink` holds a TCP SYN until its own socket has connected, so the host sees the
far end's real answer: a connection, a reset, unreachable, or a timeout after 20 s. Flow
control is a pull both ways, through a 256 KiB buffer. A UDP flow ends after 60 s of
silence, as a home router's NAT does.

Without `--internet nat`, the network reaches only the host it is plugged into, and it never
answers HTTPS as another site, so it offers no more than a café's captive portal. With `nat`
it reaches what the computer reaches, but never its loopback, nor a link-local, multicast or
broadcast address of its links.

`record` captures the cable as pcapng, with each frame's direction, in `Lan` itself, so
every backend records the same way.

macOS's `usb` backend does not offer the adapter yet, so there the adapter is an Ethernet
interface of a DriverKit driver (`dext`, below), which carries frames as the USB adapter does, or a packet tunnel
(`tunnel`, below), which carries IP packets, not frames. `Lan` has an IP mode for it: `from_host_packet` puts an
Ethernet header on each packet, from a MAC address it gives the host, and `poll_packets`
takes the header off what it returns. So the far side is the same code on every backend,
and a recording shows that header. A tunnel has no DHCP, ARP or router advertisement. Its
settings (`Lan::tunnel_settings`) give the host its address (the first lease's, `.100`, and
`::100`), and map `--route` onto routes and DNS: the subnet and /64 for `link`, those and the
DNS server for `<id>.test` names for `domain`, and the default routes and the DNS server for
every name for `default`.

It is verified end to end in an Ubuntu 24.04 guest. systemd-networkd takes the lease and the
IPv6 prefix, and resolved takes the DNS server and the `<id>.test` domain. Fake hosts and
overrides resolve, and `curl` is refused, dropped or told unreachable as the rules say.
Latency, rate and loss show in echo times, and `down` takes the carrier away. In WSL,
`cdc_ncm` binds the adapter, but WSL leaves the interface down. On Windows 11, `UsbNcm` binds
it, and the probe's network scenario passes: the lease, getaddrinfo, TCP refused, dropped and
slowed, fetch in Chrome, and the cable pulled and put back. On macOS 27.2 it passes on `dext`
and on `tunnel`, as does network-portal on `tunnel`. `--internet nat` is verified in a guest
whose own network is down: `apt-get update`, and HTTPS downloads at 15 MB/s.

In a Windows 11 guest (26100) both scenarios pass too. With the guest's own card unplugged,
Windows takes the default route, goes online through `--internet nat`, and loads HTTP and HTTPS
pages. With `--portal`, it opens Edge at its redirect address, which reaches the portal's page,
and Accept puts it online. With its own card up as well, both default routes have metric 25 and
Windows picks one for each destination, and the window it opens misses the portal. That build's
DHCP request does not ask for option 114, so it does not use the portal API that way. Build
26300 asks for it, and whether it then uses the API is an open question.

Windows sends every DNS query to every adapter's server. So outside its own domain, and
unless it is the host's whole DNS, the far side answers a name it was not given with
REFUSED, not NXDOMAIN, which Windows could cache as the name's absence.

A Bluetooth adapter is a USB Bluetooth adapter: the Wireless Controller class (0xE0/0x01/0x01)
on the device and both interfaces, as Bluetooth Core 5.4, Vol 4 Part B, gives it. Interface 0
carries HCI. Commands come as class requests on the control endpoint, events go out on an
interrupt endpoint, one event at most to a transfer, and ACL data uses bulk endpoints.
Interface 1 carries voice on isochronous endpoints, with the six alternate settings that the
specification gives it. Linux's `btusb` and Windows' BthUSB bind it by its class alone.

Its controller is `HciController`, in core. Like `Lan`, it keeps no time of its own: the
function passes the time in, so an inquiry ends when its length is up. It says it is a 4.2
dual-mode controller with legacy advertising only. That keeps hosts on the 4.2 commands, not
5.0's extended advertising and scanning. Its supported-commands bitmap is built from the same
list the controller answers from. A host sends an optional command only when the bitmap names
it, so the list decides which commands a host sends at all. Anything else gets "Unknown HCI
Command", and `observed.unknown_commands` names it. Its company identifier is 0xFFFF, which
the Bluetooth SIG keeps for testing, and its address is made from its serial, as a
controller model's is. A host keeps state per address, such as pairings and settings, so the
same id gets the same address each time.

A BLE peripheral is a device of its own, `plug ble`, which no backend makes. The daemon puts
it in range of an adapter through the adapter's `Device::radio`, and `unplug` takes it out
of range. The peripheral's slot names its adapter, so unplugging the adapter unplugs its
peripherals first. That keeps state in core and one envelope per command: the peripheral is a
`GattSpec` and a `Peripheral` in core, and the controller holds what is in range. While the
host scans, the controller's tick sends each peripheral's advertising as an LE Advertising
Report at its interval, and its scan response when the scan is active. It honours the scan's
duplicate filter and accept list, and the host's event masks. A peripheral advertises from a
random static address made from its serial, so a host that remembers it finds it again.

What it advertises is built when it is plugged, and a GATT file that would advertise more than
31 bytes is refused then, with the bytes, rather than cut short. The name goes in the scan
response, so the advertising data has room for UUIDs.

A host connects as the central, with LE Create Connection, directly or through the filter
accept list. The controller makes the connection at the peripheral's next advertising event,
as an initiator answers advertising with a connection request, and the peripheral then stops
advertising. The controller also answers what hosts send on a new link: Read Remote Version,
LE Read Remote Features (LE Encryption), LE Connection Update and Disconnect. Its supported-commands
bitmap names them, so a host sends nothing else. ACL data from the host is acknowledged at once
with Number Of Completed Packets, which no event mask holds back, so the host's LE buffers
never run out. Fragments are joined into L2CAP frames. ATT goes to the peripheral's GATT server
(`att.rs`), SMP to its Security Manager (`smp.rs`), and signaling requests get Command Reject
(`l2cap.rs`). Answers go back as ACL data in packets of at most 251 bytes.

The GATT database is built once from the spec, in a fixed order, so the handles are the same
each plug: a host that cached them finds them unchanged. Subscriptions reset with each
connection, unless the peripheral has a bond with the host.

Pairing is the peripheral's side of SMP, as a responder (Vol 3 Part H): legacy pairing and LE
Secure Connections, by Just Works, passkey entry or numeric comparison, as the two devices'
IO capabilities choose. Its functions (`crypto.rs`: c1, s1, f4, f5, f6, g2, AES-CMAC) take and
give values least significant octet first, as SMP's PDUs carry them, and are tested against
the spec's sample data. P-256 comes from the `p256` crate, AES from `aes`: both are pure Rust,
so musl and wasm need no C. The agent is the peripheral's user: a pairing that needs a passkey
typed or a number confirmed waits for `ble`, and `observed.pairing.state` says so. Under
numeric comparison, the peripheral holds back its DHKey check until the agent confirms.

The controller is both ends of the link, so LE encryption is a lookup, not a cipher. LE Enable
Encryption gives the peripheral the host's EDIV, Rand and LTK. The peripheral finds its key by
EDIV and Rand, the pairing's or its bond's. With none, the host gets Encryption Change with
"PIN or Key Missing"; with another key, the connection ends with "MIC Failure", which is what a
real link does when the two ends' keys differ. With the same key, the link is encrypted, and
the GATT server checks each characteristic's `security` against it. Keys are distributed only
over an encrypted link, so the controller holds them until the Encryption Change event has
been taken from its queue. The bond is the peripheral's, so it lasts while it is plugged.

`ble <id> <words>` is one `BleCommand`, parsed in core, which the daemon hands to the
peripheral's device and the device to its adapter's radio, as `Radio::command`. The controller
applies it under the adapter's lock, so it is in step with the host's ATT traffic: a value set
is the one the next read gets, and a notification goes out as ACL data after anything already
queued. Notify answers with what happened, not an error, when no host is subscribed. The
value is still set, which is what an agent changing a sensor reading means; `result.sent`
says whether the host heard of it. A server sends one indication at a time, so a second waits
for the host's confirmation, as the spec asks. `range out` ends a connection with a
connection timeout, which is what the host sees when a device walks away. `disconnect` ends it
with Remote User Terminated Connection, as a peripheral that hangs up does.

A keyboard or mouse plugged `--via bluetooth` is a BLE peripheral too, whose GATT file is
made for it (`hog.rs`): the HID service of HOGP 1.0, with the USB device's report descriptor
as its Report Map, its reports numbered 1 (BlueZ 5.72 drops the LEDs of a keyboard whose map
has no report IDs), a Battery service that the Report Map's External Report Reference names,
and Device Information with a PnP ID. Its slot keeps the keyboard's or mouse's own state and
kind, so the input verbs and the timeline work as for any keyboard, and the same function
(`hid::event_reports`) turns an event into the reports the USB device and the BLE one send.
The BLE device sends each as a notification of the input Report. It is not queued for later:
input with no host subscribed fails with NOT_CONNECTED, because a keyboard whose host is gone
types nothing. A host's write to the output Report is the keyboard's LEDs.

A serial port plugged `--via bluetooth` is a Classic (BR/EDR) device, a `ClassicPeripheral`
in core (`classic.rs`), and the controller's `bredr` module is its side of the air. An inquiry
for the general access code gets it back as the result the host's inquiry mode asks for: an
extended one carries its name and Serial Port UUID. Create Connection pages it, and a page to
an address nobody answers times out after the host's page timeout. The controller answers
what hosts ask of a new BR/EDR link: remote features and the host's own (Secure Simple Pairing
supported), the remote name, the clock offset, the role, link policy and packet types.

Pairing is Secure Simple Pairing, as the host's Authentication Requested starts it. The
controller asks the host for a link key, then for its IO capability, and the device's own
`--io` picks the model from Vol 3 Part C Table 5.7, as in LE. It plays both ends, so the link
key is a random number it gives the host in Link Key Notification. A device that bonds keeps
it, so the next Authentication Requested succeeds with Link Key Request Reply, and a key the
device forgot fails with "PIN or Key Missing". Encryption is again a lookup: Set Connection
Encryption succeeds once the link is authenticated.

The device answers L2CAP's BR/EDR signaling (`classic.rs`): connection, configuration (the
MTU; ERTM and streaming modes are refused, so channels stay in basic mode), information,
echo and disconnection. SDP (`sdp.rs`) runs on PSM 1, with a Serial Port record whose
protocol list names RFCOMM channel 1, and answers the three searches with continuation
states. RFCOMM (`rfcomm.rs`, TS 07.10 as RFCOMM 1.2 profiles it) runs on PSM 3, which needs an
encrypted link, as BlueZ's security levels expect. It takes PN, MSC, RPN, RLS and Test, gives
credits when the host offers credit-based flow control, and sends data only as the host's
credits allow. The port's inbox is the one a USB serial port has, shared with the CLI's
device, so `expect` and `read` work unchanged. `signal` becomes an MSC (DCD, DSR, RI, break)
or an RLS for a framing or parity error.

A headset plugged `--via bluetooth` is a Classic device too, whose services are earbuds'
(`earbuds.rs`): an A2DP sink, AVRCP, and a hands-free unit. The peripheral's L2CAP channels have a kind, so one
device routes SDP, RFCOMM, AVDTP signaling, AVDTP media and AVCTP to what it has, and refuses
the rest. The sink (`avdtp.rs`) is one stream endpoint, SEID 1, with SBC. It takes 48 kHz,
the rate every recording here is in, and 44.1 kHz, which `resample.rs` turns into it with a
windowed sinc. A2DP asks a sink for both, and Windows makes no music endpoint for one without
44.1. The source finds, configures, opens and starts
it; the second AVDTP channel it opens once the stream is open is the media channel. Media
packets are RTP with SBC's payload header. The SBC decoder (`sbc.rs`) follows the spec's
description in floating point, with the prototype filters of A2DP Appendix B, and is tested
against frames libsbc encoded and what libsbc's own decoder made of them: they differ by
rounding, a few steps in 65536 at most. The decoded sound goes to a tape that the CLI's
device shares, so `record` works as on a USB speaker.

AVRCP (`avrcp.rs`) runs over one AVCTP channel. As a controller, the earbuds send their
buttons as PASS THROUGH presses and releases; one play-pause button sends PLAY or PAUSE by
whether the stream is streaming, as earbuds do. As a category 2 target, they answer UNIT
INFO, SUBUNIT INFO, GetCapabilities and RegisterNotification for volume changes, and keep
the volume SetAbsoluteVolume gives them. Where the host keeps volume there, the volume
buttons step it themselves and send the CHANGED notification the host waits for, as
headphones with absolute volume do.

The hands-free unit (`hfp.rs`) is HFP 1.8 over the earbuds' own RFCOMM channel. When the host
opens it, the earbuds run the service level connection's AT commands one at a time, each
after the last one's OK: features, the host's indicators, event reporting, and HF indicators
where both sides have them. Then they follow the host's `+CIEV` indicators, so the hook knows
whether to answer, hang up or redial. They have no codec negotiation, so voice is CVSD: the
controller reports SCO, eSCO and CVSD in its LMP features, and SCO buffers in Read Buffer
Size. Setup Synchronous Connection makes a voice link on the earbuds' ACL link
(`hci/sco.rs`). Since the controller is both ends, there is no air to code CVSD for: the host's
16-bit linear samples go to the earbuds as they are. The USB adapter carries them on interface
1's isochronous endpoints, in the alternate setting the host picks for the link (btusb takes
2, 17 bytes a millisecond for one 16-bit link), as a byte stream that each side cuts into SCO
packets by their headers. The earbuds' 8 kHz voice is resampled by six to and from the 48 kHz
of `feed` and `record`: the microphone averages six samples, and the speaker interpolates.
The battery goes to the host as the Battery Level HF indicator, or as Apple's accessory
command where the host has no HF indicators.

Ear detection (`aap.rs`, `plug --ear-detection`) has no standard profile. AirPods' protocol is
used because hosts other than its vendor's read it, and it says where each earbud is. Google's
Fast Pair has one on-head bit for the whole device, encrypted with a key that needs a model
registered with Google. Apple publishes no specification, so the messages follow the LibrePods
project's notes. It is off by default, because the service UUID makes a host take the earbuds
for AirPods. The host opens L2CAP PSM 0x1001, sends a handshake, and asks for notifications.
The ear message gives the primary earbud first, and the battery message's order says which one
that is, so a new primary sends both. The battery message lists the case too, as disconnected,
because the Qt app ignores one without it. After the handshake the earbuds give their name,
model, maker and serial numbers (opcode 0x1D). The model and the maker are agent-hardware, so
that no app expects a real model's features of them. Asked for the keys of their LE advertising
(0x30), they answer with keys made from the serial number, though they advertise nothing over
LE: LibrePods' Rust app lists only a device that has given it keys. The earbuds do not pause the
music themselves: as with AirPods, the host does.

It is verified in WSL: `btusb` binds it, systemd starts bluetoothd when `hci0` appears, and
BlueZ 5.72 powers it on with no command the controller does not know. Discovery runs an LE
scan and a 5.12 s inquiry by turns, and each inquiry ends on time. `bluetoothctl scan le`
finds each peripheral with its name, service UUIDs, appearance, manufacturer data and RSSI.
A Bluetooth keyboard and mouse are verified in an Ubuntu 24.04 guest, because WSL's kernel has
no uhid: BlueZ pairs, makes them input devices with bus `0005`, and text typed and a mouse
moved, clicked and scrolled arrive in evdev as sent.
A Bluetooth serial port is verified in WSL: BlueZ finds it by inquiry with its class and
Serial Port UUID, pairs by Just Works, numeric comparison and passkey entry each way, and
bonds. `sdptool browse` reads its record, and an RFCOMM socket carries data both ways, 5000
bytes at a time under credit-based flow control. Through `rfcomm connect`, `/dev/rfcomm0`
carries data both ways too, and its DCD, DSR and RI follow `signal`.
Bluetooth earbuds are verified in WSL with PipeWire 1.0 as the source: it chooses joint
stereo SBC at 48 kHz with bitpool 53, a tone played with `pw-play` is recorded at the level it
was played, PipeWire's volume reaches the earbuds while it plays, and their volume buttons
move PipeWire's. BlueZ makes an AVRCP input device and accepts the play button. In
PipeWire's `headset-head-unit` profile, a tone fed to the microphone reaches `pw-record` at
1 kHz, a tone played to the sink is recorded at its level, and BlueZ shows the battery and
its changes. With ear detection, BlueZ lists the service, and a test client that sends what
LibrePods' two apps send gets each `wear` and battery change over an L2CAP socket. LibrePods'
Qt app (commit 89356c0) is verified in an Ubuntu 24.04 guest: it takes the earbuds for AirPods
and shows their battery. It pauses mpv when either earbud leaves an ear, resumes it once both
are back, and drops the earbuds as the audio output while neither is worn. Its Rust app (branch
`linux/rust`, commit 672e65a) does the same there. Its window lists the earbuds and follows
their battery. The first time they connect it shows their address, and from the second time
their name, because the app has no entry to put the name in until it has the keys.

Windows 11 asks more of an adapter than BlueZ does. Found with a Windows 11 LTSC 2024 guest, by
clearing one feature bit at a time and by the commands it stopped at:

- BthUSB unloads itself without role switch and sniff mode in the LMP features, or without Host
  Buffer Size. It leaves LE off without the bit for LE and BR/EDR at once.
- It reads a new LE connection's channel map before it uses the connection.
- A Classic pairing fails without Write Automatic Flush Timeout, Read Transmit Power Level and
  Read Link Quality.

The controller has all of these. Role, sniff mode, flow control and the link's settings behave
as a host set them, though no radio is behind them. With them, the probe's `ble` scenario
passes there. A Bluetooth keyboard and mouse pair and type, move, click and scroll, and Caps
Lock reaches the keyboard. A serial port becomes a COM port that carries data and modem lines.
Earbuds get a music endpoint and a hands-free one: a tone played is recorded at its pitch
without gaps, the buttons and the volume work, and Windows records the microphone.

These are verified there too:

- Every pairing method, with each `--io`, over LE Secure Connections, LE legacy pairing and
  Classic. A number the agent refuses fails the pairing.
- A call placed through Windows' VoIP call API: it rings the earbuds with the caller's number,
  the hook button answers it and hangs up, and voice passes both ways. The older `CallControl`
  API does not attach to the earbuds.
- The GATT presets, a 300-byte value, and a 500-byte one that Windows writes in parts.
- A keyboard that reconnects after it drops, and after Windows restarts, with one pairing.
- The battery of the earbuds, the keyboard and the mouse. Windows ignores ear detection.

Windows' Bluetooth stack uses one radio at a time. So a second radio would go unused, and
could unsettle the one whose keyboards and headsets the user is using. The Windows backend
refuses the adapter (DISRUPTIVE) while there is another radio, on any bus, and a VM is the
place to plug it. Windows closes an adapter's connections before it lets a detached one go, so
`unplug` waits for that. Otherwise the next `plug` would be refused for the adapter just
unplugged. macOS's `usb` backend does not offer the adapter, and macOS has no other way to add
a Bluetooth controller.

## Host settings

A plugged device is often only half useful until the OS is told about it. Many apps record
only from the default microphone. A new display lands wherever the OS puts it, while an
agent usually wants it at a known position and mode. Host settings close that gap. They
cover the settings that belong to a device agent-hardware plugged, and no others.

Default audio devices are verified on WSLg's PulseAudio, PipeWire, Windows 11 (VB-CABLE) and
macOS 27. On each, a daemon was also killed outright, and its successor put the default
back. On Windows 11 a USB microphone and speaker are verified too, with a daemon killed the
same way. MMDevAPI makes a USB device's endpoint a second or two after usbaudio starts, so
`plug` waits for it. Display layout is verified:

- on macOS 27, also after SIGKILL;
- on Windows 11, with an `idd` display beside two monitors;
- on Linux, as [Verification](#verification) says.

Whenever the set of monitors changes, Windows gives the new set the layout its persistence
database holds for that set. macOS does the same. Plugging an `idd` display turned on a
monitor the user had turned off. Unplugging it turned off a monitor they had on. So `idd`
notes the user's displays before a plug and before an unplug. Once Windows has settled, it
puts them back as they were: on or off, where, and in which mode. It does not save this
layout, and it places ours to the right of theirs (`displays::keep_others`). Both sides are verified
on Windows 11 26300 with a second monitor turned off: Windows turned it on for a moment at
plug, and `keep_others` turned it off again. Once in five plugs it stayed on, with nothing in
the daemon's log. `keep_others` runs only after Windows shows ours, and waits 5 s for that, so
the daemon now logs a plug or unplug that Windows did not finish in time.

### Scope

- **Only our own devices.** `configure` takes a device id that this daemon plugged. The
  user's real monitors and sound cards are never changed. They may move as a side effect of
  placing ours, because a layout is one whole. They move only as far as that placement
  needs.
- **Undone with the device.** Principle 7 says devices never outlive the daemon, and a
  setting must not either. Before the first change to a setting, the daemon saves the OS's
  value beside the device's state. `get` shows it under `host.defaults`. The daemon puts
  the value back on `unplug`, on `stop`, and at the next daemon start after a crash. For the
  crash case, the saved values are also written to `host-<session>.json` in the state
  directory (`$XDG_STATE_HOME/agent-hardware`, `%LOCALAPPDATA%\agent-hardware\state`). The
  file records the daemon's pid and start time, as the vcam registrations do. It goes in the
  state directory, not the runtime one, because the settings themselves outlive a reboot.
- **The user wins.** A setting is restored only while it still holds what we set. If the
  user or another daemon has changed it since, it stays as they left it. `unplug` then
  reports `restored: false` with the reason. The saved value may be another device of ours
  that is gone. Then the daemon looks past it, to what that device replaced (core's
  `plan_restore`, over every change the daemon made). If the saved value is someone else's
  device that is gone, the OS's own choice stands.
- **Reading the host is free.** `host displays` and `host audio` report the OS's whole
  layout and defaults, both ours and the user's. They change nothing. So an agent can check
  the result, as principle 3 asks.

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

`<where>` is `right-of|left-of|above|below:<id|primary>`, or `x,y` in the desktop's
coordinates. A mode must be one the display offers, from its EDID's list. Any other mode is
INVALID_ARGS, and `details` lists the modes the display does offer. A flag that the
platform or compositor cannot honour is UNSUPPORTED, with the platform and the reason in
`details`. It is never silently skipped. So the flags stay the same everywhere, and only
the answers differ. `status` lists those answers in advance, under `host_settings`. No new
error code is needed.

`--default` works on any microphone or speaker that the OS's sound system sees, whatever its
`--via`. A `usb` microphone is set through the same call as a `pulse` or `cable` one.

- A backend that makes the endpoint itself names it (`Device::audio_endpoint`). That is the
  pulse node, or the cable's capture or render half.
- A USB device's endpoint is the OS's to name. So `HostSettings::endpoint_of_usb` finds it
  by the device's serial. PulseAudio and PipeWire name a card after udev's `ID_SERIAL`
  (`device.serial`). Windows puts the endpoint's `SWD\MMDEVAPI\<id>` devnode under the USB
  device's instance, `USB\VID_…&PID_…\<serial>`.

`plug --default` waits up to 10 s for that endpoint. If it is not there by then, it plugs
nothing. `--role` covers Windows' three endpoint roles, plus macOS's alert sound device
(`alerts`). The default is `all`, which sets all three Windows roles. Linux has one default
per direction, so any role other than `all` is UNSUPPORTED there.

### Shape in code

Host settings are not a device backend. One setting call serves every backend of a kind.
For example, a USB display and an IddCx display are both placed through the OS's display
API. So each OS crate gets a `HostSettings` implementation beside its device backends. It
is chosen at daemon start by probing (below). Core gets the vocabulary:

- `DisplayPlacement`: position, mode, scale, rotation and primary.
- `AudioDefault`: direction and roles.

Both live in `State`, with their saved values. Backends map those enums with exhaustive
`match`es, as they map keys. A display is found in the OS's list by its EDID serial, which
is an `AH` serial (principle 10). It is never found by connector name or index, because
those change from run to run.

### Platforms

| | default audio | display layout |
|---|---|---|
| Windows | `IPolicyConfig::SetDefaultEndpoint`, per role. This is undocumented COM. But it has not changed since Vista, and every tool that switches endpoints calls it. | `SetDisplayConfig` with `SDC_APPLY` and without `SDC_SAVE_TO_DATABASE`, so nothing is persisted. The primary is the display at 0,0. A path's source mode keeps the monitor's unrotated size, and the path's target keeps the rotation. A new mode clears the target mode (`SDC_ALLOW_CHANGES`) and puts the refresh rate on the path. The modes offered come from `EnumDisplaySettingsW`. Scale needs undocumented `DisplayConfigSetDeviceInfo` types, so it is UNSUPPORTED. |
| macOS | CoreAudio's `kAudioHardwarePropertyDefaultInputDevice`, `…DefaultOutputDevice` and `…DefaultSystemOutputDevice`. These are documented. | `CGBeginDisplayConfiguration`, `CGConfigureDisplayOrigin` and `CGConfigureDisplayWithDisplayMode`. A helper process (below) completes the configuration with `kCGConfigureForSession`. So it lasts the login session, and the daemon records it for putting back. The main display is the one at 0,0. Scale is choosing a HiDPI mode. Rotation has no public API, so it is UNSUPPORTED. |
| Linux | `pactl set-default-sink` / `set-default-source`, since the `pulse` backend already runs `pactl`. WirePlumber takes these as the user's choice, so PipeWire works as PulseAudio does. | One implementation per compositor family. See below. |

On macOS, both are implemented. These are the findings from macOS 27:

- The core plans every change ([`plan_arrangement`] in `placement.rs`). The plan covers the
  whole arrangement: every display's origin, the mode of ours, and the primary. So an OS
  crate only applies a plan. The planner is unit-tested without a desktop.
  - A position beside another display is computed from that display's bounds and from our
    display's size in the new mode.
  - A new size alone keeps the edge that touches a neighbour.
  - An overlap is refused, because macOS would otherwise shove the displays apart.
- `--scale` chooses a mode with that many pixels per point. `--mode` counts pixels, so
  `--scale 2` at 1920x1080 is 960x540 points. The virtual display is made with HiDPI on.
  macOS adds 2x modes for its largest sizes: 1920x1080 and 1600x1200 for the default
  display. A size without a 2x mode is INVALID_ARGS, listing the modes there are.
  CoreGraphics lists 2x modes only when asked with
  `kCGDisplayShowDuplicateLowResolutionModes`. That key's value is `kCGDisplayResolution`.
  So the code links the symbol, rather than spelling the name.
- A helper process (`agent-hardware __cg-apply`) makes the configuration, for the login
  session (`kCGConfigureForSession`). The first plan was for the daemon to make it, with
  `kCGConfigureForAppOnly`. That failed. A process that makes a display configuration while
  it has a CGVirtualDisplay stops hearing about display changes. The WindowServer begins a
  reconfiguration of the virtual display and never ends it. So the process went on listing
  removed displays, and never listed new ones. An app-only configuration would end with the
  helper, so the session's configuration is used. The daemon records the change in
  `host-<session>.json`, so the next daemon puts the user's displays back after a crash.
- A helper also answers which modes a display has (`__cg-modes`). A process knows the modes
  of only those virtual displays that existed when it first asked.
- The daemon makes and releases its virtual displays on the main thread, with the main run
  loop running. Otherwise its display list stops changing.
- macOS gives each set of displays the arrangement it remembers for that set. Plugging a
  display moved the others back to where an earlier set had them. It also brought the new
  display up in a mode set back then. So `cgvirtual` puts every display back where it was
  before the plug, and puts ours beside them in its native mode. The same memory restores
  the user's arrangement once our displays are gone. So the put-back on unplug, and after a
  crash, often finds the displays already back. That counts as restored.

### Linux compositors

| desktop | interface | notes |
|---|---|---|
| X11, any window manager | RandR 1.5 through x11rb | Position, mode, rotation and primary. RandR has no per-output scale, so scale is UNSUPPORTED. |
| GNOME (Mutter) | `org.gnome.Mutter.DisplayConfig` on the session bus: `GetCurrentState`, then `ApplyMonitorsConfig` | Applied with method 1 (temporary), so nothing is written to `monitors.xml`. Full set. |
| KDE Plasma (KWin) | `kde_output_device_v2` and `kde_output_management_v2` (the protocol `kscreen-doctor` speaks) | Full set; primary is the output's priority. |
| wlroots and others: Sway, river, labwc, Hyprland, niri, COSMIC | `wlr-output-management-unstable-v1` | One implementation for all of them. The protocol has no primary, so `--primary` is UNSUPPORTED. |
| Weston (and WSLg, which is Weston) | none at run time | UNSUPPORTED, saying so. |

Mutter, KWin and wlr-output-management each apply a whole layout, not one output. So each
implementation reads the current layout, changes our display's part of it, and applies all
of it. X11, Mutter and KWin want the layout's top-left corner at 0,0. So when a display is
placed left of or above the others, the core's planner moves every display to keep the
corner there (`top_left_at_origin`).

Mutter is called through `busctl --user --json=short`, not through a D-Bus crate. zbus would
add some 85 crates and need a newer rustc. RandR connects to X's abstract socket first, as
libxcb does. Under WSLg the socket file is missing, and x11rb's TCP fallback hangs. Our USB
display is found by the serial in its EDID (`HostSettings::display_of_usb`).

`--compositor` is checked against the session, by the family's globals or bus name. It is
then kept for the daemon, so the put-back on unplug goes through the same compositor. On
Windows and macOS, `--compositor` is UNSUPPORTED, because they have one API.

The probe asks the compositor which Wayland globals it advertises, rather than trusting
`XDG_CURRENT_DESKTOP`. Mutter is detected by its D-Bus name being owned. Under Wayland,
RandR is never used, because Xwayland's RandR shows the layout but cannot change it. With
no Wayland display and a `DISPLAY`, the choice is X11. `status` reports the choice.
`--compositor x11|mutter|kwin|wlr` on `plug` and `configure` overrides a wrong guess.

### Verification

Each Linux implementation is tested in WSL against a headless session of its compositor:

- `mutter --headless --virtual-monitor` (Mutter 46);
- `kwin_wayland --virtual` (KWin 5.27);
- Sway with `WLR_BACKENDS=headless` (Sway 1.9);
- Xvfb with RandR.

The headless outputs of Mutter, KWin and Sway offer one mode each. So a mode change is
verified on Xvfb only.

Where the kernel has `gud` (WSL's does not), the test plugs a GUD display and places it.
Elsewhere it places the compositor's own headless outputs, which go through the same code
path. The test is `live_arrangements_take` in the Linux crate. It runs inside each session
with `cargo test -p agent-hardware-linux -- --ignored live_`. The sessions are started with
two outputs: `WLR_HEADLESS_OUTPUTS=2`, two `--virtual-monitor`s, or `--output-count 2`. Each
runs in its own `XDG_RUNTIME_DIR`. Mutter and KWin also run under `dbus-run-session`.

Audio defaults are tested on WSLg's PulseAudio and on PipeWire with WirePlumber. They are
read back with `pactl get-default-sink`.

On Windows, the tests set and restore a `cable` endpoint and an `idd` display. They check
that the user's other displays are where they were.

Each test also kills the daemon midway, and checks that the next start restores everything.

### Risks

- `IPolicyConfig` and the Windows DPI calls are undocumented, and could change in a Windows
  update. A failure there is BACKEND_UNAVAILABLE, never a crash.
- `wlr-output-management` is still marked unstable, though it has rarely changed.
- The worst failure is a layout the user cannot see. Making our display primary moves the
  taskbar or panel onto a screen nobody watches. So `--primary` is never implied by any
  other flag, and `unplug` puts the primary back first.

## Windows

The daemon, the envelope and every device's state are the same code as on Linux. Only the
transport and the backends differ.

**Daemon.** The session's endpoint is the named pipe
`\\.\pipe\agent-hardware-<user>-<session>`. The pipe is created:

- with the first-instance flag, so a second daemon for the session fails instead of sharing
  it;
- with remote clients refused;
- with a DACL that grants access only to the current user's SID.

This gives the same "only you" that a 0600 Unix socket gives.

The CLI starts the daemon with no console and in its own process group. It also starts it
outside the terminal's job object, where the job allows that. So closing the agent's
terminal does not take the daemon down. Before starting the daemon, the CLI marks its own
standard handles uninheritable. Otherwise CreateProcess would hand the daemon the agent's
stdout pipe, and a reader of the CLI's output would never see EOF.

State, logs and disk images live under `%LOCALAPPDATA%\agent-hardware`. The binary links
with an 8 MiB main-thread stack (build.rs). Windows' 1 MiB default is too small for the
CLI's parser in debug builds.

**`usb`.** usbip-win2 is a signed UDE driver and `usbip.exe`. It attaches only by connecting
to a USB/IP host. So each plugged device gets a TCP listener on 127.0.0.1, on an ephemeral
port. The daemon answers the client's OP_REQ_DEVLIST and OP_REQ_IMPORT with a description
built from the device's own descriptors (`agent_hardware_usb::usbip_net`). Then it serves
URBs on the same connection, as the Linux backend serves vhci-hcd's socket.

`plug` runs `usbip --tcp-port <p> attach --remote 127.0.0.1 --bus-id 1-2 --once`. It waits
for the import. Then it waits for the PnP node `USB\VID_xxxx&PID_yyyy\<serial>` to start
with the driver the kind expects: HidUsb, xusb22, usbvideo, usbaudio, disk, usbser,
usbprint, or WUDFRd for CCID. `get` reports the node tree, the COM port, and the disk number with its
drive letters. `unplug` detaches the port before closing the socket, because usbip-win2
retries a dropped connection. It attaches with `--receive-mode low-latency`, in which the
driver copies what the device sends. In its default mode, usbip-win2 0.9.8.1 gives a transfer's
buffer back while its pages are still locked, and Windows stopped once with PFN_LIST_CORRUPT
here ([its issue 209](https://github.com/vadimgrn/usbip-win2/issues/209), fixed after 0.9.8.1).
A smart card reader loses its card before it is detached, and is detached once Windows has
finished with it. Windows reads a card as soon as it arrives, and a reader that goes in the
middle of a command leaves Windows waiting 60 seconds for the answer. It keeps the reader that
long, and configures no other device on usbip-win2's hub. Attaching needs an administrator. So
an unelevated daemon has the broker attach and detach for it.

**`sendinput` and `pointer`.** These give input without a driver, as `uinput` and `cgevent`
do on Linux and macOS. They are used where usbip-win2 is missing, or where the daemon can
neither elevate nor reach the broker. `usb` stays first in `backends()`, so `auto` takes
`usb` whenever it can.

`sendinput` injects a keyboard's keys, and a mouse's motion, buttons and wheels, with
`SendInput`.

- Keys go as set 1 scan codes (`KEYEVENTF_SCANCODE`), with E0 keys flagged extended.
  Windows maps them through the foreground window's layout, as it does a real keyboard's.
  So `type` and AltGr (the right Alt) work as they do over USB.
- Pause has an E1 prefix that `SendInput` cannot express. So it goes as `VK_PAUSE`.
- Motion is relative. So the user's pointer speed applies, and Raw Input readers get the
  counts.
- An `--absolute` mouse's motion goes as `MOUSEEVENTF_ABSOLUTE`, 0..65535 over the primary
  display. This is how Windows maps a USB absolute mouse.

`pointer` is a synthetic pointer device (`CreateSyntheticPointerDevice`, Windows 10 1809+).
The function is looked up at run time, so the program still starts on older Windows. The
device is `PT_TOUCH` with ten contacts, or `PT_PEN`. It is fed `InjectSyntheticPointerInput`
frames that follow core's touch and pen state, on the primary display, in physical pixels:

- for touch, down, update and up for each finger;
- for the pen, hover, contact, pressure 0..1024, tilt, the barrel as the second button, and
  the eraser end as `PEN_FLAG_INVERTED`.

A contact held still needs no repeating: Windows 11 kept one down for 10 s.

Both backends give some things up, and `plug`'s warning says so:

- No device appears. Raw Input's `hDevice` is NULL, and hooks see `LLKHF_INJECTED`.
- UIPI keeps the input from elevated windows, unless the daemon is elevated.
- Nothing reaches the secure desktop or a locked session. `status` lists the backends as
  unavailable then.
- Several plugged keyboards or mice are one input stream.

`unplug` releases what the device held. Gamepads stay USB-only, because no driver-free API
feeds XInput or the browser's Gamepad API.

**`com0com`.** A serial port, GPS receiver or 3D printer is the B end (CNCB<n>) of a com0com pair. Apps
open the A end, which has the COM name. com0com's default wiring ties DCD and DSR to the
other end's DTR. So the daemon could not raise DCD alone. `setup` rewires the pair it
creates:

- The A end's DCD follows the B end's OUT1.
- The A end's DSR follows the B end's DTR.
- The A end's RI follows the B end's OUT2.
- The B end's DCD says whether an app has the A end open.

The daemon sets those lines through IOCTL_SERIAL_SET_MODEM_CONTROL. It reads the app's
DTR/RTS back, as the CDC-ACM device does. A pair with other wiring gets the lines its wiring
allows, and `signal` refuses the rest with UNSUPPORTED. Framing, parity and overrun errors
have no com0com equivalent. A break does. Output is held while no app has the port open, as
a USB serial device's output is.

**`cable`.**
A microphone or speaker is a virtual audio cable that the user installed. That can be
VB-CABLE, its A–D and Hi-Fi siblings, or Virtual Audio Cable. The backend recognizes a cable
by the endpoint names its driver gives Windows. Nothing of ours is installed or signed.

A cable is a render endpoint wired to a capture endpoint. A microphone is a shared-mode
WASAPI stream that the daemon plays into the render half, while apps record the capture
half. A speaker is the reverse. Each endpoint's audio sessions say when an app starts or
stops recording or playing. The daemon's own stream is always on the other half. So a clip
still waits for a listener, and a recording still holds only what apps played.

The cable delays sound by tens of milliseconds, and an idle cable flickers in its last bit.
So a recording starts at the first frame above −60 dBFS after an app starts playing. It
ends at the last such frame before the cable falls quiet after the app stops.

Volume and mute belong to the endpoints, and Windows applies them on the way through. The
daemon reports them. It changes neither them nor the default devices.

One cable carries one device. The daemon claims it with a `Global\` named mutex, so two
daemons cannot share it. With no free cable, `plug` fails with BACKEND_UNAVAILABLE.
VB-CABLE resynchronizes its two halves' clocks by dropping or padding a few milliseconds.
So a recording can be a few tens of milliseconds shorter than what was played.

This is verified with VB-CABLE on Windows 11. ffmpeg hears the fed tone at its pitch and
level. A WASAPI client's tone is recorded with no idle time around it.

**`dshow`.**
A camera is a DirectShow capture source registered for the current user. It needs no
driver, signature or administrator. `agent-hardware-vcam`'s filter DLL is a COM server under
`HKCU\Software\Classes`. It is listed in the video-input category with a hand-built
`FilterData`, because Chrome and Zoom skip cameras without one.

Each camera has its own CLSID: a fixed agent-hardware prefix over a hash of its serial. Each
also has its own `Local\` section. The filter finds the section, size, rate and name in its
own registry key. The daemon publishes YUY2 frames into three seqlocked slots at the
camera's frame rate, repeating the newest frame. That steady publishing tells the filter
the daemon is alive. The filter shows black once the frames stop. The filter offers YUY2
unchanged, and RGB32/RGB24 converted and bottom-up. It writes back into the section who is
pulling frames, in which format, and how many frames it delivered. `get` reports these.

Registrations record the daemon's pid and start time. So the next backend start removes the
registrations left by a daemon that died. COM loads a copy of the DLL in
`%LOCALAPPDATA%\agent-hardware\vcam`, named after its contents. So an app that holds the DLL
loaded never blocks an upgrade. A release ships `agent_hardware_vcam.dll` beside
`agent-hardware.exe`.

Apps that use only Media Foundation, such as the Camera app, do not enumerate DirectShow
sources. For those, there is `mf`.

This is verified with ffmpeg: two cameras at once, all three formats in colour and the right
way up, and the cameras gone from the device list after unplug.

**`mf`.**
A camera is a Windows 11 (build 22000+) Media Foundation virtual camera. The daemon calls
`MFCreateVirtualCamera(SoftwareCameraSource, Session, CurrentUser)`. The Frame Server then
publishes the camera to every app. That includes the Camera app and Store apps, which never
see a DirectShow filter.

Frames come from `agent-hardware-mfcam`'s media source. It is a COM DLL that the Frame
Server loads in its own process (LocalService, session 0). That costs one elevated step per
machine. `crates/agent-hardware-mfcam/register.ps1` copies the DLL under Program Files, and
registers eight slot CLSIDs under HKLM. This is needed because the service sees neither HKCU
nor the user's profile.

Per-camera settings cannot travel through the API without an administrator. So each camera
claims a slot. The CLSID that COM passes to the DLL names the slot, and the slot names a
frame file.

Frames cross sessions in a file-backed section that the daemon creates. A `Local\` name
never reaches session 0, and a standard user may not create `Global\` sections. The file is
in `%ProgramData%\agent-hardware\mfcam`. It is opened with `CREATE_NEW`, which is the claim,
and `DELETE_ON_CLOSE`, so it goes with the daemon. Its DACL grants access only to its owner
and LocalService.

The source offers NV12, then YUY2, both converted from the daemon's YUY2. It answers on its
own frame clock. It shows black once the daemon stops publishing. It writes back whether an
app is streaming, in which format, and how many frames it delivered. `get` reports these.

The two camera DLLs export their COM entry points under crate-unique symbol names. mfcam's
build.rs maps them to `DllGetClassObject` and friends in its own link only. So both DLLs can
be linked into one test binary or CLI.

This is tested in-process through Media Foundation's source reader. It is also tested
through the Frame Server by Chrome: in agent-hardware-probe, getUserMedia shows the fed
colours at 640x480.

Another user on the same machine could create a virtual camera on your slot's CLSID.
Closing that gap needs `IMFActivate` to learn the client.

**`idd`.**
A display is a monitor on agent-hardware's own Indirect Display driver (`drivers/idd`). The
driver is IddCx 1.2, user-mode and test-signed. Test signing stays off. The kernel's
code-signing policy, which test signing relaxes, does not cover a UMDF driver. A UMDF
driver's package only has to chain to the test certificate that setup trusts. This was seen
on Windows 11 build 26300 with Secure Boot off. Secure Boot on is untested.

`plug` creates a software device with SwDeviceCreate, which needs an administrator. The
device's properties carry the whole monitor:

- the GUD display's EDID and mode list, with pixel clocks rounded up so Windows reports
  60 Hz, not 59;
- the name of a frame section;
- the daemon user's SID.

One device is one adapter with one monitor. It lives as long as the daemon's handle, so a
dead daemon takes its monitors with it.

The driver takes no IOCTLs, and validates every property. It creates the section itself, as
`Global\agent-hardware-idd-<serial>-<nonce>`. It refuses a name that already exists. It
grants SYSTEM and LOCAL SERVICE full access, and only the plugging user read access. It
copies each changed swapchain frame through a staging texture into one of two BGRA slots,
under a per-slot seqlock. Beside the frame it writes the mode the OS committed, whether a
swapchain is assigned, and update counters.

The daemon maps the section read-only. It pulls pictures from it as it does from the GUD
display's framebuffer. So `screenshot`, `record` and `get` behave the same on both. No
hardware cursor is set up, so the pointer is in the picture, as a monitor would show it. An
unelevated daemon has the broker create the device, with the daemon as the reader.

This is verified on Windows 11 build 26300, with test signing and Secure Boot off. The
desktop extends onto the display, and screenshots match its pixels exactly.

**The broker.** Two plugs need an administrator on every call: `usbip attach` and
SwDeviceCreate. The daemon holds every device. So without help, the whole daemon would run
elevated. The broker is a Windows service (`agent-hardware-broker`, LocalSystem). It does
just those two things, for the daemons of the users that `setup` named. It plays the role
the `agent-hardware` group plays on Linux: one elevated step, then nothing elevated.

Setup does three things for the broker:

- It copies `agent-hardware.exe` under Program Files. Anyone who could replace the service's
  executable would run code as SYSTEM.
- It registers the service to run `agent-hardware broker`.
- It lists the user who ran setup in the service's `Parameters\Users` (HKLM).

The daemon talks to the broker over `\\.\pipe\agent-hardware-broker`. Each side sends a JSON
line. There is one connection for the daemon's life.

The service trusts nothing that the request does not prove:

- The pipe admits only the listed users, plus SYSTEM and Administrators. They do not get the
  right to create another instance of the pipe.
- Each connection's user is checked against the list again, from its process's token.
- An attach must point at `127.0.0.1:<port>`, where the connecting process itself listens.
  The service checks the owning PID in the TCP table. So a user attaches only devices their
  own daemon serves, never a remote host's.
- A detach must name a port that the same connection attached.
- The service makes a display's EDID, modes and section name itself, from the serial and
  mode. The mode must be within `plug`'s own bounds. The display's reader is the connecting
  user. So nobody can read another user's display, or feed the driver bytes that a plug
  could not.
- What a connection made goes away when the connection ends, however the daemon ended. This
  matches how devices go with the daemon itself.

The daemon checks the service in turn:

- It requires the pipe's server to be the service's process (the SCM's PID). So a process
  that took the pipe name first gets nothing.
- It connects at identification level. So the service can read the daemon's token, but not
  act as it.

The service keeps the next pipe instance ready before handing one off. So the name never
lapses for someone else to take. Setup installs the broker only once usbip-win2 or the
display driver is there for it to serve. `status` reports `broker` under `platform`. `usb`
and `idd` are unavailable when neither elevation nor the broker can plug them.

The protocol and its checks are tested over a real pipe, with stand-in actions. The service
runs on the Windows 11 test machine, where an unelevated daemon plugs USB devices and `idd`
displays through it.

**VMs.** QEMU's QMP, guest-agent and usbredir endpoints are loopback TCP ports, not Unix
sockets. QEMU is found on PATH or in `Program Files\qemu`. `--accel auto` picks WHPX when
the Windows Hypervisor Platform is enabled, that is, when WinHvPlatform.dll loads. Every QEMU
process is in a job object that kills it when the daemon exits. Under WHPX the guest's CPU is
`max` without VMX or SVM: WHPX gives guests no nested virtualization, and with VMX offered,
QEMU 11.1 stopped before the firmware ran ("WHPX: Unexpected VP exit code 4"). This is
verified on Windows 11 26300 with an Ubuntu 24.04 guest. A keyboard, a headset and a DualSense
plugged with `--vm` bind their drivers, and the DualSense's input reaches evdev. Killing the
daemon took QEMU with it. A Windows 11 LTSC 2024 guest boots to its desktop there too, and binds
a keyboard, a USB stick, a serial port and the Xbox 360 controller.

**`install` and `setup`.** These are two commands, because they change different things.

`install` fetches other people's software with the OS's package manager. It fetches only
what the user names; `all` means every missing one. It uses:

- winget for usbip-win2, ffmpeg and QEMU;
- dism for the Windows Hypervisor Platform;
- on Linux, apt-get, dnf or pacman for ffmpeg, QEMU, pcscd and the pulse tools.

Each requirement (`agent_hardware_core::Requirement`) says what it is for, whether it is
installed, and how to install it.

com0com has no package, so it is an `Install::Download`. The code pins the zip's address at
its SourceForge project, the zip's SHA-256, and the installer's SHA-256. The zip is fetched
with System32's curl, over HTTPS only, redirects included. It goes into
`Program Files\agent-hardware\downloads`, where only an administrator can write. So nothing
can swap the installer between its check and its elevated run. A file that is not the
pinned one is refused. A new com0com release means a new pin. `uninstall` runs the
vendor's own uninstaller, found where its installer put it.

VB-CABLE's licence forbids integrating it in another program's install. So it stays named,
with its vendor's page. A failing package manager is `INSTALL_FAILED`, with its output.

`setup` makes agent-hardware's own machine-wide changes, elevated. Each step runs only when
it is due and possible:

- a com0com pair wired for `signal`;
- the `mf` source DLL, copied under Program Files and registered;
- the display driver, test-signed and added to the driver store;
- the broker service.

The scripts for the mf and driver steps are built into the binary (`include_str!`), so a
release needs no source tree. Setup leaves test signing off, since the user-mode display
driver loads without it. The scripts' output is captured, so stdout still carries one
envelope.

**`uninstall` and `teardown`.** Each takes back one of the two, and only what agent-hardware
put there.

`install` asks the package manager about each package before and after it runs. It uses
dpkg-query, rpm, `pacman -Q` or `winget list`; for dism, the requirement's own check. It
records in a ledger only the packages that were missing before and present after.
`uninstall` removes those, and refuses every other name. A package the user already had is
theirs. The ledger holds names, never commands. Each command comes from core's `Manager`
templates, and only for a package that is still one of the requirement's own. On Linux the
removal is dpkg, rpm or `pacman -R`. These refuse to remove a package that something
depends on. `apt-get remove` and `dnf remove` would quietly remove the dependents too.

Where the ledger lives:

- Linux: `/var/lib/agent-hardware/ledger.json`, because install runs as root there.
- macOS: `~/Library/Application Support/agent-hardware/ledger.json`, because Homebrew
  refuses to run as root. Setup records nothing there: teardown finds the plug-in by its
  path.
- Windows: `%LOCALAPPDATA%\agent-hardware\ledger.json`. winget runs unelevated, and setup
  runs as the same user, elevated. A file under ProgramData could be created first by other
  users.

`teardown` finds agent-hardware's own parts by name:

- its files;
- its group;
- its reader's libccid entry;
- its CLSIDs;
- its driver package and test certificate;
- the broker service. This goes first, so the devices it holds go before their drivers.

It needs the ledger only to know which com0com pairs setup added. Without a record, it takes
every pair that is wired as setup wires them. It leaves test signing as it is, as setup
does. It leaves the kernel modules loaded until the next boot.

## macOS

macOS has no USB/IP client. A process can be a USB host controller, and can make a HID
device, but only with an entitlement Apple grants per app. So most macOS devices are the OS's
own virtual devices. They are made as the user, except for one step of `setup`.

Two backends are developers': `dext` and `usb` need entitlements Apple grants to
development builds only, or has not granted yet. So each is registered only in a build that
has what it needs: `usb` where the process is signed with its entitlement, `dext` where the app carries the Ethernet driver signed with its own profile, which only a
development build does (an ad hoc build carries it unsigned, for its layout). A
release's `status`, `plug` errors and `auto` do not know them, and `install` does not list
what they need, which no user can get. The user documents give them a short hint, pointing to
the skill's references/development-builds.md, where their notes are.

- **`pty`**: serial ports, GPS receivers and 3D printers are pseudo-terminals (`/dev/ttysNNN` in
  `os.tty_nodes`), as on Linux. A macOS pty refuses `tcgetattr` on the agent's end until an
  app has opened the other end. It resets its settings on every fresh open, as a real
  port's driver does. `observed.open` comes from `POLLHUP`, which a pty reports while no app
  holds it.
- **`diskimage`**: a USB stick is the raw disk image that `plug storage` makes or is given.
  The image is attached as a removable disk with `diskutil image attach`, or with
  `hdiutil attach` where that verb is missing. Finder and apps see the disk and mount it as they
  would a stick. `get` reads IOKit's block statistics for bytes read and written. The image
  is named after the daemon's pid. So the next daemon detaches and deletes what a dead one
  left.
- **`cgvirtual`**: a monitor is a `CGVirtualDisplay`. This is the private but stable class
  that Apple's own Sidecar and screen sharing use. It needs no entitlement and no driver.
  - The display is placed to the right of the others, in its native mode. It is never made
    main or mirrored.
  - The other displays stay where they were. Otherwise macOS would apply what it remembers
    for the new set of displays.
  - `--mode`, `--position` and `--primary` place it elsewhere (see Host settings).
  - `screenshot` and `record` read the WindowServer's picture of it
    (`CGDisplayCreateImage`). That needs the Screen Recording permission, and `status`
    warns without it.
- **`cgevent`**: a keyboard or mouse is input posted into the WindowServer's HID event
  stream (`CGEventPost` at `kCGHIDEventTap`). This needs the Accessibility permission for
  the app that runs agent-hardware.
  - Every app gets the input as a real device's input. It has side-specific modifier flags,
    drags while a button is held, click counts, and motion deltas for a locked pointer.
  - But no device appears. Apps that read devices directly see nothing. Examples are
    Chrome's raw (`unadjustedMovement`) pointer lock, and games that use GameController.
    `plug` says so in a warning.
  - `type` reads the host layout from the current input source. Apple's national layouts
    differ from the PC ones that the tables describe. So only the US layouts and Apple's
    `-PC` variants are typed through without `--layout`.
- **`hal`**: microphones and speakers come from agent-hardware's Audio Server Plug-in
  (`drivers/macos-audio`). `setup` installs it into `/Library/Audio/Plug-Ins/HAL`, and
  restarts coreaudiod to load it.
  - The plug-in starts with no devices. The daemon adds and removes them through custom
    properties (`kAudioObjectPropertyCustomPropertyInfoList`). The HAL carries these
    properties' CFPropertyList values between processes.
  - Sound passes the same way. A microphone's samples are queued about 60 ms ahead of the
    reader, and are made only while an app reads the microphone. A speaker's samples are
    drained every 20 ms.
  - Each device is owned by the daemon that made it. It is removed when that daemon stops
    calling for five seconds. So a crashed daemon's devices do not outlive it
    (principle 7).
  - The device UID names the daemon and the device's serial. It is the endpoint id that
    `host audio` and the default-device settings use.
  - A coreaudiod restart empties the plug-in, and coreaudiod picks other defaults. The
    daemon checks once a second. It adds its devices again under the same UIDs, and makes
    each one the default it was. So `unplug` still puts back what the defaults were before.
  - A headset is a microphone and a speaker of the plug-in, both with the headset's name.
    Apps list them among inputs and outputs, as they list a USB headset's two sides. The
    plug-in makes a device one way only, so the two are two CoreAudio devices; one device
    with both streams would take a plug-in that serves both, and a `setup` to install it.
  - Its call buttons and battery are HID, so they are an `IOHIDUserDevice` beside the two,
    with the headset's name. `HidBridge` serves the USB headset's function, whose HID
    interface is all it takes, so the reports are the USB headset's. macOS has no way to tie
    a HID device to a CoreAudio device, and `get` says that they are three.
  - Without the HID entitlement the headset has neither. `plug` warns (the backend's
    caveat), `get` says so, and `press` fails with `UNSUPPORTED`.
  - Seen on macOS 27.3: `volume-up` and `volume-down` move the Mac's output volume.
  - Verified on macOS 27.2: `system_profiler SPAudioDataType` lists both halves, a 1-channel
    input and a 2-channel output. The probe's headset scenario passes in Chrome: the page
    hears the tone `feed` plays, and `record` hears the tone the page plays.
- **`ifd`**: a smart card sits in a reader of agent-hardware's reader driver
  (`drivers/macos-smartcard`). The driver is an IFD handler, which is pcsc-lite's reader
  driver interface.
  - macOS has no API for a process to make a reader. A CryptoTokenKit extension would be a
    token, not a card. It would also need an app signed with a provisioning profile.
  - But macOS's reader service (`com.apple.ifdreader`) still loads drivers for the readers
    that `/etc/reader.conf` lists, as pcscd did. It loads them in `com.apple.ifdbundle`,
    which has library validation off. So a driver signed ad hoc loads.
  - `setup` installs the bundle into `/usr/local/libexec/SmartCardServices/drivers`. It adds
    two readers to reader.conf, between markers that teardown uses to remove them.
  - Found on macOS 27: LIBPATH must be the bundle, not its executable. pcsc-lite took the
    library, but macOS logs "Failed to create IFD bundle for static reader".
  - Found on macOS 27: launchd keeps the reader service running while reader.conf exists.
    Setup restarts the service with SIGKILL. SIP refuses `launchctl kickstart` for it, and
    the service lets a SIGTERM wait.
  - Found on macOS 27: the service can run, and list both readers, while neither listens. The
    cause is not known. So setup also restarts the service when a reader does not listen,
    even if the driver is unchanged, and `card_readers_listening` says whether they do
    afterwards. It asks lsof, as netstat leaves some listeners out.
  - Each reader listens on a localhost port. A daemon's card is a connection to that port.
    So the reader holds a card exactly while the daemon lives (principle 7). `card remove`
    closes the connection.
  - The daemon answers with the same PIV card as the USB reader. macOS's own pivtoken makes
    a token of it.
  - Verified: the identity appears in the keychain. A signature (`SecKeyCreateSignature`,
    with the PIN typed into macOS's dialog) verifies against the card's certificate. Two
    cards work at once. Remove and insert work. A daemon killed with SIGKILL empties both
    readers.
- **`iohid`**: the HID kinds are `IOHIDUserDevice`s, which IOKit lists as any other HID
  device. The HID kinds are a keyboard or mouse that is a device, gamepad, touchscreen, pen,
  security key, sensors and battery.
  - The device is the same USB class function that the usb backends serve. It is carried
    by `agent-hardware-usb`'s `HidBridge` instead of USB. The bridge enumerates the function
    as a host does: configuration, endpoints, report descriptor.
  - The backend hands IOKit the report descriptor, and each input report the function
    makes. It hands IOKit's set and get report calls back to the function. A call becomes
    an OUT endpoint write (a security key's CTAPHID packets), or a SET_REPORT /
    GET_REPORT. So reports are byte for byte what they are over USB.
  - The PlayStation and Switch pads are HID functions, which the bridge serves as it does the
    generic gamepad. The wired Xbox pads are not HID, so `UsbFunction::hid_only` makes the
    Xbox Series and Elite 2 what they are over Bluetooth, which is HID
    (`agent_hardware_usb::xbox_bluetooth`): each a real pad's ids and report descriptor, with
    the reports SDL's driver reads. The Xbox 360 pad never had a HID form, and the Switch 2
    pad needs a second interface, so both are refused.
  - A function that keeps time of its own is ticked by the backend's pump, as the USB server
    ticks it between transfers. The Switch Pro streams input report 0x30 on that tick; with
    no tick it sent only its handshake replies, and macOS saw it but none of its input.
  - Found on macOS 27.2 with an entitled build: the GameController framework takes a
    DualSense, a DualShock 4 and a Switch Pro over `Transport` `Virtual`, by their vendor and
    product ids (`GCDualSenseGamepad`, `GCDualShockGamepad`, `_GCNintendoSwitchGamepad`). No
    other transport is needed. It does the Switch Pro's handshake, sets its player LED, and
    sets the PlayStation pads' lightbar and player LEDs when they connect, all as output
    reports that `get` shows.
  - Verified on macOS 27.2: the probe's DualSense scenario passes in Chrome over `iohid`.
    Chrome names the pad "DualSense Wireless Controller (STANDARD GAMEPAD)", without the ids
    Linux and Windows add, so the scenario matches the name. A GameController client read
    each model's buttons, triggers and sticks.
  - Found on macOS 27.2: GameController reads more of the Switch Pro's flash than Linux's
    driver does, the stick parameters (0x6086, 0x6098) and the six-axis offsets (0x6080)
    among it. Erased there, the parameters read as a dead zone over the whole stick, and
    the sticks stayed at 0. The flash now holds a real Pro Controller's values, so the
    sticks have its dead zone: half a push reads about 0.44.
  - Found on macOS 27.2: GameController takes the Xbox Series pad (045e:0b13, Bluetooth LE)
    and the Elite 2 (045e:0b05, classic Bluetooth) for the real ones (`GCXboxGamepad`),
    through Apple's `XboxOneHIDServicePlugin`. A GameController client read every button,
    both sticks, both triggers, the Series' share button and the Elite's four paddles, and
    played haptics on each of the four motors, from the front and from the background. The
    Xbox button opens the Games app, as it does by default; an app did not see it, even
    frontmost with `preferredSystemGestureState` disabled.
  - Found by disassembling that plugin: it reads an Elite's profile from byte 19 of its input
    report (35 of a 55-byte one), and its paddles from byte 17 of a 39-byte report (33
    otherwise). The Elite's firmware 5.x report on Bluetooth LE (045e:0b22, 20 bytes) has the
    paddles in byte 19, so as 0b22 the pad had no paddles there, and a paddle read as a profile
    change. As 0b05, the pad's firmware 4.x form, it has them.
  - Not settled: a command-line GameController client's light colour and haptics reached the
    pad once (rumble), then not again. GameController may drive those only for the frontmost
    app.
  - macOS makes the device only for a process signed with
    `com.apple.developer.hid.virtual.device`. This is a restricted entitlement that Apple
    grants per app, in a provisioning profile. So the binary must be in an app bundle signed
    with one. `packaging/macos/build-app.sh --identity … --profile …` builds
    `AgentHardware.app`, whose `Contents/MacOS/agent-hardware` is the CLI.
  - Without the entitlement, `IOHIDUserDeviceCreateWithProperties` returns NULL (verified
    unsigned). So in a build without it `status` lists `iohid` as unavailable and says why:
    the keyboard and mouse are `cgevent`, and the other HID kinds have no backend.
  - A development profile grants the entitlement with no request to Apple. For Developer ID
    Apple grants it on request, and did for the app's id in December 2026.
  - Verified with Developer ID on macOS 27.3: such a build makes every HID kind, and the
    probe's gamepad, security-key and headset scenarios pass in Chrome.
  - Verified entitled. The probe's keyboard-text, keyboard-modifiers, mouse, gamepad and security-key
    scenarios pass in Chrome. battery-native reads the battery where macOS lists it, as a
    UPS (`pmset -g ps`).
  - Some things macOS does not do with the other kinds. `plug` says so (`caveat`), and the
    probe skips them. macOS has no touchscreen support, so a HID touchscreen moves nothing.
    It has no API through which apps read a sensor hub, so Chrome connects to none of its
    sensors. Chrome's Battery Status API does not follow a UPS.
  - To macOS, an unplugged UPS is the computer's power source. macOS alerts. It applies its
    UPS Power settings (here, sleep after a minute idle) and any UPS shutdown setting (all
    off here).
  - The pen passes the probe's pen scenario on the main display: hover, touch down, draw
    and lift, as `pointerType` pen where aimed. macOS's HID event driver does three things
    that the backend works around:
    1. It takes a stylus as touching from its pressure, at 75% of the range or more (the
       event service's `DigitizerTipThreshold`). It ignores the tip switch. So the backend
       moves a touching pen's pressure into that top quarter
       (`pen_report_tip_by_pressure`).
    2. It drops a report whose touch changes where the pen already was. So such a report
       moves X by one unit of 32767 (`pen_report_nudge_if_still`).
    3. Input sent before its event system opens a new device reaches no app. So `plug`
       waits for the event service's `DeviceOpenedByEventSystem`, up to 3 s (about 0.5 s
       seen). This applies to every kind that goes through the event system.
  - macOS passes on neither a pen's pressure nor its tilt; apps read 0. The *Digitizer*
    application, used in place of *Pen*, gets no events at all.
  - These were found with a throwaway entitled tool that made HID devices from any
    descriptor, and an NSEvent monitor.
- **`coremidi`**: a MIDI device is a CoreMIDI virtual source and virtual destination for
  each port, made by the daemon's CoreMIDI client. It needs no entitlement and no install.
  Every CoreMIDI app lists them as it lists an instrument's ports, and so does Chrome's Web
  MIDI.
  - The device is the USB device's MIDI side without the USB. What the agent sends goes out
    with `MIDIReceived`, a SysEx in packets of 256 bytes. What apps send arrives in the
    destination's read block, which feeds the same per-port MIDI 1.0 parser and inbox as the
    USB device's. So `read`, `expect` and `timeline` give the same messages.
  - A source has no transmit buffer. CoreMIDI hands a message to the apps connected at that
    moment, and to no one when none is, as a cable with nothing at its other end. CoreMIDI
    does not say who is connected. So `observed` has `sent` (messages handed to CoreMIDI)
    where the USB device has `delivered` and `pending`.
  - Names follow macOS's own USB MIDI driver. A one-port device's endpoints are named after
    the device. With more ports, each is "<device> Port N", as the driver names the
    entities of a class-compliant interface without jack names. `get` reads back the display
    names CoreMIDI gives apps (`os.endpoints`).
  - Each endpoint's unique id is derived from the device's serial and port, so a DAW that
    remembers ports by id finds them again in the next session.
  - The client is made on the main thread, which runs the daemon's run loop. The MIDI
    server removes a client's endpoints when its process ends. So a daemon killed with
    SIGKILL takes its ports with it (verified, principle 7).
  - Verified on macOS 27.2: the probe's MIDI scenario passes in Chrome 159, notes and SysEx
    both ways. A CoreMIDI client lists two ports each way with the names `get` reports, and
    messages pass both ways on each port.
- **`network`**: a printer or scanner is the same IPP Everywhere printer or eSCL scanner as
  over USB, on a localhost port. macOS prints driverless to the IPP printers Bonjour finds,
  and ImageCaptureCore scans from the eSCL scanners it finds (AirScan). So these are its
  printer and scanner.
  - The HTTP that IPP-USB carries elsewhere is carried by TCP. `PrinterServices` in
    `agent-hardware-usb` routes a request to the printer's IPP or the scanner's eSCL. The USB
    printer and this server both hand their requests to it. The server listens on 127.0.0.1
    only, on a port the OS picks.
  - It is announced with `DNSServiceRegister` as `_ipp._tcp`, with the `_universal` (AirPrint)
    and `_print` subtypes. The TXT record is AirPrint's (`rp`, `ty`, `pdl`, `URF`, `Color`,
    `UUID`, ...), each as the printer says it over IPP. It is registered on this Mac only
    (`kDNSServiceInterfaceIndexLocalOnly`), with `localhost` as its host. So `dns-sd -L`
    resolves it to `localhost.:<port>`, and nothing off the Mac sees it.
  - Found on macOS 27.2: registrations on this Mac only are not probed for conflicts. Two of
    one name both stand, and CUPS lists one. So the backend first asks mDNSResponder for the
    name's SRV record, and takes `name (2)` and so on if it is there, as Bonjour renames on a
    network.
  - Found on macOS 27.2: CUPS lists the announced printer (`lpstat -e`). It makes a temporary
    queue for it when a job is sent (`lp -d agent_hardware_Printer`), and removes the queue
    about a minute after it is idle. No admin is needed for that. But apps list only queues
    that exist: AppKit's `NSPrinter.printerNames` was empty. So `plug` also adds a queue with
    `lpadmin -m everywhere`, named as CUPS names the announced printer, and described by its
    name, which is the name apps list. `unplug` deletes it.
  - macOS's CUPS lets the `_lpadmin` group run lpadmin without sudo, and every admin is in
    it. `requirements()` lists that. Without it, the printer is still announced, and `get`
    says why there is no queue (`os.queue_note`).
  - The queue's location names the daemon's pid. A killed daemon's queue stays, offline,
    until the next `plug printer` deletes the queues of daemons that are gone, as `diskimage`
    does with images. The announcement and the port go with the daemon at once.
  - A scanner is announced as `_uscan._tcp`, with eSCL's TXT record (`rs=eSCL`, `vers`,
    `pdl`, `cs`, `is`, `duplex`, `UUID`). A multifunction printer's scanner is announced
    under the printer's name, on the same port, as a network multifunction printer is.
  - Found on macOS 27.2, before the backend was built: ImageCaptureCore's device browser
    lists a scanner announced on this Mac only, with `localhost` as its host, as a TCP/IP
    scanner. So Image Capture and Preview see it.
  - Found on macOS 27.2: ImageCaptureCore asks for JPEG, and converts the page from the
    scanner's sRGB into Generic RGB before it saves it. sRGB red arrives as 254 37 0. The
    probe's scanner scenario allows 60 a channel for it. Its macOS scan runs ImageCaptureCore
    from JavaScript for Automation (`osascript -l JavaScript`), which can implement the
    delegates with nothing macOS lacks, and reads the page through `sips`.
  - Verified on macOS 27.2: the probe's scanner scenario passes: the test page from the
    glass, a page from the feeder, and a jam. A Swift ImageCaptureCore client scanned the
    glass, then two pages from the feeder in one scan. A `printer --scanner` prints and scans
    under one name.
  - Verified on macOS 27.2: the probe's printer scenario passes. `lp` prints a text file,
    which arrives as a one-page PDF. Out of paper, CUPS shows "Out of paper" and the job
    waits, then completes on `ready`. An AppKit app's `NSPrintOperation`, the path TextEdit
    and Preview print through, prints to the queue with no dialog. Two printers get two
    names and two queues, and each job reaches its own printer. A killed daemon's
    announcement is gone at once.
- **Distributing `AgentHardware.app`**: a development profile grants both entitlements, but
  the app then runs only on the Macs the profile lists.
  - For any Mac, the build needs Developer ID profiles (the app's and the extension's), and
    signing with the Developer ID Application identity.
  - `build-app.sh --notarize KEYCHAIN_PROFILE` submits the app to Apple's notary service,
    staples the ticket, checks Gatekeeper's verdict, and writes `AgentHardware-VERSION.zip`.
  - HID Virtual Device is a development-only capability unless Apple grants it, as it has
    for the app's id. The profile must be made after the grant, with it chosen. `release.yml`
    checks that the app is signed with it, as `build-app.sh` claims only what the profile
    grants.
  - Verified: notarized and stapled. A quarantined copy unpacked from the zip is "accepted,
    source=Notarized Developer ID". Its extension has not yet been activated on a Mac
    without the development build.
  - Releases build it in `release.yml`. That is the only place it is signed and notarized.
    The job uses repository secrets: the profiles, the identity's .p12, and an App Store
    Connect API key for notarytool. They go in a keychain of the job's own. See
    [RELEASING.md](RELEASING.md).
- **`cmio`**: cameras come from agent-hardware's camera extension (`drivers/macos-camera`).
  It is a CoreMediaIO camera extension, which every app that lists cameras sees.
  - macOS has no API for a process to make a camera. It has loaded no DAL plug-ins since
    macOS 14. A camera extension is a system extension. It runs sandboxed as
    `_cmiodalassistants`, so it shares no file or memory with the daemon.
  - The extension vends two cameras, "agent-hardware Camera 1" and "2", from activation on.
    They are black while unfed. Each has a source stream that apps read, and a sink stream
    that a client writes sample buffers into (`CMIOStreamCopyBufferQueue`). This is
    CoreMediaIO's own path between processes (IOSurfaces).
  - A plugged camera is a helper process (`agent-hardware __cmio feed`). It claims a free
    slot by starting the slot's sink stream; the extension refuses a second feeder. It
    enqueues the frames that the daemon pipes to it.
  - A helper is used for two reasons. The device list CoreMediaIO gives a process is the one
    it saw first, and a daemon has no run loop for the notifications that update that
    list. Also, a wedged CoreMediaIO stalls the helper, not the daemon.
  - The helper reads its frames from stdin. So a daemon's camera ends with the daemon. The
    extension shows black when its feeder's connection ends (principle 7).
  - Frames stay YUYV (`'yuvs'`). Apps pick 640x480, 1280x720 or 1920x1080 at 30 fps. The
    helper fits each frame to that size, keeping the aspect ratio with black bars.
  - The extension's names are fixed, so `--name` does not name the camera. `plug` says so.
    `os.name` is the name apps list.
  - Activation: macOS activates a system extension only when the app that carries it asks.
    That app must be signed with a provisioning profile that grants
    `com.apple.developer.system-extension.install`, and must run from /Applications.
  - `packaging/macos/build-app.sh` builds `AgentHardware.app` with the extension inside. Its
    `setup` copies the app to /Applications with ditto. The copy is swapped in by rename
    over an earlier copy. Setup then asks for activation from that copy, as the user who
    ran sudo (`__sysext activate`, through `OSSystemExtensionRequest`). The user allows it
    in System Settings. `teardown` deactivates the extension from the copy, and removes the
    copy.
  - When replacing an earlier version, macOS can activate the new extension and not start
    it. launchd refuses the new job while the old one's is still stopping ("Submit job
    failed ... 37: Operation already in progress"). Nothing retries until a restart. So
    `setup` looks for the cameras after activating (`camera_extension.cameras`). Without
    them, it says to restart, or to run setup from a newer build, and so does `status`: an
    extension activated with no cameras is one waiting for the restart. Upgrading an extension
    that is not running has no old job to wait for, so the upgrade starts it (verified).
  - Verified activated, signed with a development profile. `setup` copied the app to
    /Applications and activated the extension, after the user allowed it. `status` lists
    `cmio` as available. macOS lists both cameras. The probe's camera scenario passes in
    Chrome: the camera is found by name, at 640x480, red then blue as fed.
  - macOS requires two things that it does not state. The extension's Mach service name
    must start with one of its app groups' names. Otherwise activation fails with
    OSSystemExtensionErrorDomain 9. And `CMIOStreamCopyBufferQueue` answers noErr with no
    queue unless it is given a callback.
- **`tunnel`**: a network adapter is a packet tunnel of agent-hardware's network extension
  (`drivers/macos-network`), an `NEPacketTunnelProvider` system extension. A packet tunnel is
  how a process gets an interface (`utunN`) whose packets it sees, and whose addresses, routes
  and DNS it sets. macOS shows it as a VPN, "agent-hardware network".
  - The extension holds no network of its own. The far side is the daemon's `Lan`, in IP
    mode (above). The daemon starts the tunnel through `NETunnelProviderManager`, with one
    option: its loopback port, a token, and the tunnel's settings, as JSON.
  - The extension connects to that port, sends `AHT1` and the token, and sets the tunnel's
    settings. Then packets cross the connection both ways, each as its length (u16,
    big-endian) and its bytes. Loopback is not routed into the tunnel. The token keeps any
    other local process from feeding the network.
  - When the connection ends, the extension cancels the tunnel. So the interface goes with
    the daemon, however the daemon went (principle 7). Started with no daemon (from System
    Settings), it refuses.
  - `down` stops the tunnel, which apps see as the VPN going away, and `up` starts it again.
    The configuration is one per app, so one tunnel runs at a time on the Mac. The first plug
    saves it, and macOS asks the user once to allow that.
  - macOS ties the configuration to the signature of the app that saved it, and refuses a
    start by an app of another, such as a release after a development build: the session
    goes to connecting and back within milliseconds, with `NEVPNConnectionErrorPluginDisabled`
    ("the VPN app ... is not installed"). `plug` then removes the configuration and saves
    this app's, which the user allows again. Developer ID builds match by team, so one release
    takes over another's.
  - `--metered` and `--mac` are UNSUPPORTED: a tunnel's settings have no metered flag, and it
    carries no Ethernet. macOS runs no captive-portal check on a VPN, so `--portal` only
    redirects plain HTTP.
  - Activation is the camera extension's: `setup` asks for both (`__sysext activate camera`,
    `__sysext activate tunnel`). The extension claims Network Extensions
    (`com.apple.developer.networking.networkextension`, `packet-tunnel-provider-systemextension`
    with Developer ID), which is a restricted entitlement. So it needs a provisioning profile
    of its own, for the app's id + `.tunnel`. The app needs Network Extensions too, to start
    the tunnel. `build-app.sh --tunnel-profile` builds it in; without one, the app has no
    network extension, and `status` says so.
  - `status` lists `tunnel` as available once `systemextensionsctl list` shows the
    extension activated and enabled.
  - Verified on a Mac from a development-signed build: the addresses, ping and fake hosts
    over IPv4 and IPv6, a supplemental resolver for `<id>.test` under `--route domain`, `down`
    and `up` (ten quick cycles, each one's connection kept), the tunnel going within half a second of the daemon, and the probe's network
    scenarios. The same from the notarized v0.5.0 release, a Developer ID build, once the
    configuration a development build had saved was replaced. Not tried: `--route default`. The daemon's end is also tested without macOS: a
    loopback connection with the token gets the far side's answers as bare packets, and one
    without it is refused.

- **`dext`**: a network adapter is an Ethernet interface (`enN`) of agent-hardware's
  DriverKit driver (`drivers/macos-ethernet`), an `IOUserNetworkEthernet`. It is what a
  process needs to get a real Ethernet interface whose frames it sees, and that macOS
  configures as it would a USB adapter: DHCP, the router advertisement, its own checks.
  - The driver is matched on `IOUserResources`. Each `IOServiceOpen` of it is one adapter:
    a user client that shares two rings of frames with the daemon (one each way), and creates
    the `IOUserNetworkEthernet` as its own child, with the MAC address the daemon gives. So
    the interface goes when the connection does, however the daemon went (principle 7).
  - The far side is `Lan` in its Ethernet mode. The daemon's tick takes the frames the host
    sent from one ring, puts what is due in the other, and calls the driver, which hands them
    to the stack in the buffers it lent. `down` reports the link inactive, and `rate=` a
    medium.
  - Activation is the extensions': `setup` asks for it (`__sysext activate ethernet`). Its
    entitlements (DriverKit, Family Networking, `allow-any-userclient-access`) come from a
    profile of its own, for the app's id + `.ethernet`, and are development-only. The kernel
    checks `allow-any-userclient-access` on the driver, not the app; without it an app needs
    `userclient-access` naming the driver, which Apple grants on request. The user client
    opens only for an app claiming `system-extension.install` (`IOServiceDEXTEntitlements`),
    which only a provisioning profile grants: an ad hoc signed program's `IOServiceOpen` gets
    `kIOReturnNotPermitted`, and one that claims the entitlement without a profile is killed at
    launch. Another team's app with System Extensions could still open it.
  - The daemon finds the interface by the driver's `IOMACAddress` and `IOInterfaceName` in
    the I/O Registry: macOS hides link-layer addresses from `getifaddrs`.
  - macOS requires three things it does not state. A driver's `CFBundleVersion` must be a
    kext version, so `build-app.sh` stamps it `YYMM.D.HdN`. A driver in use cannot be
    stopped, so a new build takes over at the next restart, and `status` says so until then.
    And a network with no router gets no resolver from its DNS server, not even a scoped
    one, so names do not resolve under `--route domain`.
  - macOS adds a network service and an `enN` name for each new interface, as it does for a
    USB adapter, and keeps them after unplug. While the screen is locked, configd names no
    interface it has not seen before ("Console locked, network interface[new] ignored"). So,
    without `--mac`, an adapter takes the first of a few MAC addresses that no adapter holds
    (`Mac::of_slot`), whatever its id or session, under a lock in /tmp that two daemons
    share. macOS then keeps one service for each adapter plugged at once, and a slot it has
    seen plugs on a locked Mac too. A new one there is PERMISSION_DENIED, and says why.
    `teardown` forgets the services and the interface records of adapters that are gone
    (`netprefs.rs`), through SystemConfiguration's preferences, since `networksetup` will not
    remove an interface's last service. Without its record, an interface is new again, so a
    later install gets a service from configd as the first did.
  - Verified on a Mac from a development-signed build: the lease and the router
    advertisement, ping and fake hosts over IPv4 and IPv6, `down` and `up`, the medium
    following `rate=`, two adapters at once, `record`, the interface going with unplug, stop
    and SIGKILL, and the probe's network scenario.
- **`usb`**: a gamepad or a USB stick is the same USB device the other OSes get, on a USB host
  controller of the daemon's own (`IOUSBHostControllerInterface`). Each device gets a
  controller with one root port. macOS's USB stack drives it as it drives an xHCI controller:
  it powers the port, resets it, makes the device and its endpoints, and binds its class
  drivers. The device is the `UsbFunction` vhci and usbip-win2 carry.
  - The kernel and the controller exchange 16-byte messages
    (IOUSBHostControllerInterfaceDefinitions.h). Each command is answered through the state
    machine Apple provides for its controller, port, device or endpoint. A command the state
    machine refuses is still answered, with an error: through the state machine, or, where it
    sends nothing, with an interrupt of the controller's own. The kernel takes the controller
    down when a command times out.
  - A doorbell says an endpoint's ring has transfers. Each is a message that points at a
    buffer in the daemon. A control transfer is a setup message, a normal message for its
    data stage, and a status message. A bulk or interrupt transfer is one normal message.
  - An IN transfer with nothing to send waits, as a device NAKs. The pump looks at the
    endpoint again whenever the function has data, as `serve` does over USB/IP.
  - The controller tells the kernel the bus's frame number every 100 ms, with the
    `mach_absolute_time()` at which that frame began. The kernel measures the 1 ms frame from
    these, allows it 1%, and takes the controller down beyond that. An update is skipped while
    the bus is still on the frame last given: usbip-macos found that a repeated frame takes
    the controller down too.
  - When macOS cancels a transfer, it pauses the endpoint and completes the transfer itself
    (usbip-macos's finding). So an IN transfer that waits for data is left alone: the pump
    serves an endpoint only while it is active.
  - A PortStatus command is a question. The answer gives the link as it is, so a port the
    kernel suspended stays suspended.
  - The kernel says through the interest callback when it takes a controller down
    (`kUSBHostMessageControllerException`, with why) or removes it. The header says the
    callback's refCon is the controller, and that the controller must then be destroyed. So
    the pump destroys it, `send` fails with DEVICE_GONE, and `get` gives the reason as
    `lost`.
  - A stick's disk is found by its serial number, which its IOUSBHostDevice carries as "USB
    Serial Number": the first BSD name below that device is the whole disk's. `get` gives `block_nodes` and `mount_points` as
    `diskimage` does. `unplug` ejects the disk first, by force as `diskimage` does, then
    disconnects the port. So macOS does not warn that the disk was pulled out.
  - Isochronous transfers are not served, because they are reported not to work through
    this interface (usbip-macos). So cameras and audio devices stay on `cmio` and `hal`.
    Only the gamepad and the USB stick are offered, until macOS is seen binding the others.
  - `auto` prefers `iohid` and `diskimage` for those kinds, because `usb` is untested (its
    caveat says so). `--via usb` chooses it. A `--model` with no HID form (`xbox360`,
    `switch2-pro`) asks for `usb` there, as it does on the other OSes.
  - A test checks every message the backend sends against the types the runtime gives the
    method. objc2 checks them in debug builds and panics on a mismatch, inside IOUSBHost's
    callbacks, which would abort the daemon. The enums there are C `int`s.
  - macOS opens the controller only for a process signed with
    `com.apple.developer.usb.host-controller-interface`. Apple grants it on request, through
    Feedback Assistant (macOS > USB), in a provisioning profile; it is not in the developer
    portal's capability list. Without it the controller is refused with kIOReturnNotOpen
    (seen on macOS 27.2.1 with SIP on).
    usbip-macos ships a Developer ID, notarized build that claims it, so a grant appears to
    cover Developer ID releases. Apple has not said so. agent-hardware never asks for SIP to
    be turned off, which is the other way to open the controller.
  - Not yet seen working. Apple had not granted the entitlement when the backend was
    written, so no Mac has enumerated one of its devices.
  - So it is a developer's backend until Apple grants the entitlement, as `dext`
    is (see [macOS](#macos)).

## Layout

The crates and folders are listed in [CONTRIBUTING.md](../CONTRIBUTING.md#layout).

## CLI grammar

Commands are verb-first, with the device id first after the verb, in kebab-case (`press
kbd1 ctrl+s`, `vm exec vm1 -- lsusb`). `--help` and the agent guide list every command.

`timeline` is `get`'s `observed` over time. The daemon samples every device's `observed`
every 20 ms, and logs each leaf that changed. So it covers every device and backend, with
no code of their own. The cost is that it misses a change shorter than a sample. Hooking
each host-side request would catch those, but would need a hook per device.

- Counters are left out by key, since they are progress rather than events.
- Agent commands are logged as they start, not as they end. So an LED that the OS sets in
  answer to a press always comes after the press.
- A ring of 10,000 entries keeps memory bounded, however long the session runs.
- PulseAudio devices cache their volume for 250 ms, since each read is two `pactl` runs.

Device ids are plain words (`kbd1`), not `@`-prefixed. They are long-lived and chosen by
the daemon. Also, PowerShell treats a bare `@` as splatting.

`wait`, `batch` and `mcp` run in the CLI, not the daemon. `wait` polls `get`. `batch` runs
each command as the CLI would. `mcp` builds its tools from the CLI's own definitions, with
a tool per subcommand and a property per argument. It turns each call back into the
command's words. So the CLI and the MCP tools cannot drift apart.

## Open questions

- **The network adapter.** Each of these is settled by trying it:
  - whether macOS reads `--metered`'s DHCP option 43 (`NWPath.isExpensive`);
  - whether Windows uses the portal API that option 114 gives (build 26300 asks for it, and
    26100 does not);
  - the tunnel beside another VPN that is connected, and the tunnel under `--route default
    --internet nat`.

- **USB ids.** Defaults use 0x1209 (pid.codes), with test product ids 0x0001-0x000F. A
  release needs product ids allocated by pid.codes. [release-ids.md](release-ids.md) has
  the request, and what it unblocks. A display uses 1d50:614d, the id gud binds. That id is
  OpenMoko's, for the protocol's reference device.
- **Gamepad models off Linux.** The DualSense Edge, the Switch 2 Pro and the Steam Controller are
  verified in an Ubuntu 24.04 guest with Linux 7.4-rc7 and SDL 3 (2026-12-15): every button,
  stick, trigger, motion sensor and trackpad, through the kernel's driver and through SDL's, and
  rumble through SDL's. A
  Windows 11 guest enumerates all three, with WinUSB on the Switch 2 pad's vendor interface, but
  no app has read them there. Every other model is verified in an Ubuntu 24.04 guest (6.8, with
  `linux-modules-extra`). Each binds its driver. Buttons, sticks, triggers, motion, touchpad
  and the extra buttons reach evdev. The batteries show as power supplies, and rumble and
  lights come back in `get`. On a Windows 11 host, the DualSense, DualShock 4 and Switch Pro
  get Chrome's standard mapping, and in a Windows 11 guest Edge's. There, XInput also reads
  the Xbox 360 pad's sticks and triggers. On the host, XInput
  reads every button, stick and trigger of the GIP pads, and in the guest the guide button
  too. Chrome gives them the standard mapping, and all four motors reach them. Their `share`
  and paddles reach no app on Windows. The PlayStation and Switch pads are untested on macOS
  hosts.
