# agent-hardware-probe

End-to-end checks from an app's side. A web page reports what a browser sees of each virtual
device. That covers key events, pointer motion, touch and pen pointer events, the Gamepad API,
camera frames, microphone levels, what plays to a speaker, both halves of a headset, the Generic Sensor and Battery
Status APIs, WebAuthn, and Web MIDI both ways.

A browser cannot reach some kinds of device. For those, native steps do what an app does
through the OS's own interfaces:

- open a COM port or tty
- read a GPS's NMEA
- save a file on a stick where the OS mounted it
- read a smart card's PIV certificate over PC/SC
- read a display's mode
- print a page through the OS's print queue
- print on a 3D printer line by line over its serial port, or upload G-code to its print server
- find a network adapter's interface and lease, resolve a name, and open a TCP connection
- scan for a BLE peripheral, connect to it, read it and subscribe to it through BlueZ or WinRT
- read what a Bluetooth keyboard or mouse gives a Linux app through evdev

The runner plugs and drives devices through the `agent-hardware` CLI, as an agent would. Then
it checks both the page and the native steps. The page is plain HTML and JavaScript. The
runner is Rust, and uses no library from outside the OS. PC/SC is loaded at
run time. So the same scenarios run on Linux, Windows and macOS. A browser is launched only
for scenarios with page steps.

```sh
cargo build                                    # the CLI and the probe, side by side
agent-hardware-probe list                      # the scenarios
agent-hardware-probe run                       # all of them, on every available backend
agent-hardware-probe run --only camera --via dshow
agent-hardware-probe run --file my-scenario.json    # a scenario under development
agent-hardware-probe serve --open              # the page alone, its events on stdout
agent-hardware-probe guest ./windows.qcow2     # in a Windows guest, not on this computer
```

`run` launches Chrome, Chromium or Edge. Use `--browser` to choose one. Use `--no-browser` to
open the page yourself, for example in Safari. The browser gets a throwaway profile, and its
camera, microphone and MIDI prompts are granted automatically. The probe never uses Chrome's fake
devices.

Each run gets its own daemon session, named `probe-<scenario>-<backend>`. The session is
stopped before and after the run. Its name is the same on every invocation. The daemon makes
the devices' serials from the session, so the OS knows the devices again. Otherwise the OS
would keep a new device node for each run, as Windows does. Run one probe at a time.

The runner writes its lines to stderr and a JSON report to stdout. The exit code is 1 if a
run failed.

**Keyboard, mouse, touch and pen input is real input.** Keys and motion go to the foreground
window. Taps and pen strokes go to whatever window is on top at their point. The touch and pen
scenarios wait until the probe window has focus, and remind you every 5 s. Windows keeps a
newly opened window behind the one you are using. So click the probe window when it opens,
and leave the keyboard alone until it closes.

Each scenario first presses Shift alone, up to four times, and says so. It types only once
the page has seen the Shift. This way, input meant for the probe never reaches another
window. An `expect` step's `tries` re-runs the `run` step before it.

## In a Windows guest

`guest` runs the scenarios in a Windows VM, so no device and no input reaches the computer
itself. It boots the image with `vm start`, copies a Windows build of the probe into the guest,
runs each scenario there in a probe of its own, and prints the report that `run` prints. The
image is not changed. `--only` picks scenarios.

- The image needs Windows with the QEMU guest agent, and a user that is signed in at boot.
  `vm start --os windows --guest-agent` installs one like that ([API.md](../../API.md), "Virtual
  machines").
- The probe for the guest needs a static C runtime, because a new Windows has no Visual C++
  runtime. Build it on Windows, with `RUSTFLAGS="-C target-feature=+crt-static"`. From Linux or
  WSL, name it with `--probe`.

The CLI stays on the VM's host. The probe in the guest sends it each command over HTTP, at
10.0.2.2, where QEMU shows the guest the host's loopback. The host plugs the devices with `--vm`.
The guest then adds to `os` what only it knows, such as the COM port or the drive letter.

Before the scenarios, `guest` turns off two things in the guest that cover the page under test:
Edge's welcome screens, and the dialog with which Windows LTSC says that it has no Game Bar when
an Xbox controller comes. If the guest freezes or crashes, that scenario fails and the next one
gets a new guest.

Some scenarios run only there, and skip on `host`. `"only_network": true` turns the guest's own
network card off for the scenario, so that the adapter under test is the only way out.

## Scenarios

Scenarios are the files `scenarios/*.json`, built into the binary. A scenario names the
`kind` under test. It runs once for each backend that `status` reports for that kind. `via`
narrows the backends. Each step is one of these:

| step | does |
|---|---|
| `{"plug": "<kind>", "as": "<alias>", "args": [...]}` | Plugs a device. `{run}` in an argument becomes a word unique to the run within an invocation. That word is its session's name. |
| `{"run": ["<command>", "$alias", ...], "check": <pattern>, "as": "<alias>", "tries": n}` | Runs a CLI command. `$alias` is the device's id. `$alias.a.b` is a field of what that step returned. `check` matches the command's data. `tries` runs it again, 300 ms apart, until `check` matches, for what reaches the device a moment later. |
| `{"page": {"do": "<command>", ...}, "as": "<alias>"}` | Asks the page to do something, and waits for it. The commands are `focus-text`, `arm-pointer-lock`, `zero-motion`, `camera`, `microphone`, `where`, `play`, `battery`, `sensors`, `webauthn-create`, `webauthn-get`, `midi` (`name`: open the MIDI ports of that name), `midi-send` (`data`), `fetch` (`host`, `port`, `path`, `read`, `timeout_ms`: `outcome` is `answered`, `failed` or `timeout`; with `read` it is a CORS request, and the result has the `status` and `body`) and `reset`. `$alias.result.x` is its result, and `check` matches it. |
| `{"native": {"do": "<command>", "os": "$alias.os", ...}, "check": <pattern>, "as": "<alias>", "tries": n}` | Does what a native app does (see below), in this process. `tries` runs it again, 300 ms apart, while it fails or until `check` matches. |
| `{"expect": <pattern>, "timeout_ms": n}` | Waits for a page event that matches the pattern. It waits after the last plug, run or page step. |
| `{"restart_browser": "why"}` | Closes the browser and opens a new one. This is for what a browser takes in only once. |
| `"only": ["linux", "windows:usb"]` on any step | Does the step only where one of these environment tags applies, or one of these tags and backends. Elsewhere it passes over the step. A `!tag` (`"!macos:cgevent"`) passes over the step where that tag applies. |

Native commands take the device by the `os` object that `plug` or `get` returned. So the same
step finds a COM port on Windows and a tty on Linux:

| `do` | does |
|---|---|
| `serial-open` (`baud`), `serial-write` (`text`, with `\r \n \t`), `serial-read` (`until`, `timeout_ms`), `serial-lines`, `serial-close` | Uses a serial port as a terminal program does. The port is raw 8N1, with DTR and RTS up while it is open. `serial-lines` reads DCD, DSR, RI and CTS. |
| `nmea` (`status` A or V, `timeout_ms`) | Reads NMEA 0183 until an RMC with that status, then the rest of its epoch. It returns `lat`, `lon`, `fix_quality`, `satellites`, the sentences seen and the bad checksums. |
| `file-write` (`name`, `text`), `file-read` (`name`), `dir-list` | Works on files where the OS mounted the stick. That is its drive letter, or its mount in /proc/mounts. Writes are flushed to the device. |
| `card-readers`, `card-present` (`reader`), `piv-certificate` (`reader`) | Uses PC/SC: winscard, pcsclite, or macOS' PCSC framework. They list the readers, say whether a card is in, and give the SHA-256 of the certificate in PIV slot 9A. The certificate is read in one transaction. |
| `storage-mount` | Says where the stick is mounted. Without a desktop session to mount it, as on a CI runner, it mounts the stick itself. It uses udisks, as a file manager would, or else `sudo -n mount` owned by this user. It unmounts the stick when the run ends. |
| `battery` | Reads the battery on its own, as the OS reports it to apps. On Windows that is the battery class device (IOCTL_BATTERY_QUERY_STATUS) that HidBatt made of it. On Linux it is UPower's `ups_hiddevN`. It returns `level` 0..1, `charging` and `plugged`. |
| `print-queue` (`name`), `print` (`queue`, `text`) | Finds the print queue the OS made of the printer named `name`, and prints text on it. On Windows that is `Get-Printer` and `Out-Printer`, which print through the spooler. A queue of an unplugged printer of the same name is passed over. On Linux it is CUPS's `lpstat -e` and `lp`, with the queue ipp-usb's printer gets. |
| `scan` (`name`, `source`, `dpi`, `at`) | Scans a page from the scanner named `name`, from the glass (`platen`) or the feeder, as an app does, and returns its `width`, `height` and the colour at each point of `at` (inches from the top left). On Windows that is WIA's scripting API, which saves BMP. On Linux it is `scanimage -L` and `scanimage --format=pnm` with the sane-airscan device ipp-usb shares. On macOS it is ImageCaptureCore, as Image Capture uses it, run from JavaScript for Automation (`src/scan.js`), and `sips` turns the PNG into BMP. |
| `display-mode` | Reads the mode the OS drives the display in. On Windows, that is the current display settings for its GDI name. On Linux, it is the DRM connector's modes. On macOS, it is CoreGraphics' mode for its display id. |
| `net-adapter` (`configure`) | Finds the interface the OS made of a network adapter, by its MAC address: its `name`, whether it is `up`, its `ipv4` and `ipv6` addresses, and `lease`, the first IPv4 one. Tentative addresses, still in duplicate detection, are left out. On Windows that is `Get-NetAdapter` and `Get-NetIPAddress`. On Linux it is `/sys/class/net` and `ip -j addr`. On macOS it is the interface `get` names, read from `ifconfig`; a tunnel that `up` started again is found by its address, and one that is gone is down. With `configure`, a Linux interface that has no address gets one: NetworkManager takes a new wired interface on its own, and otherwise systemd-networkd is given a `.network` file for it through `sudo -n`, removed when the run ends. |
| `resolve` (`name`) | Looks a name up through the OS's resolver (getaddrinfo), as apps do. It returns the `addresses`, or none and the `error`. |
| `connect` (`address`, `port`, `timeout_ms`) | Opens a TCP connection. `outcome` is `connected`, `refused`, `timeout` or `unreachable`, and `ms` how long it took. |
| `http` (`address`, `port`, `host`, `method`, `path`, `headers`, `form`, `timeout_ms`) | Sends one plain-HTTP request, as an app with its own HTTP code does. `form` is sent as a multipart form, whose fields are text or files (`filename`, `text`). `address` is an IP address or a name the OS resolves, and `host` the Host header. Returns the `status`, the `location` header and the `body`. |
| `ble-scan`, `ble-connect`, `ble-info`, `ble-disconnect` (`controller`, `address`, `timeout_ms`) | Finds and connects to a BLE peripheral through BlueZ's D-Bus API, as a Linux app does. `controller` is the adapter's `os.controllers.0` and `address` the peripheral's `os.address`. `ble-scan` waits for the controller to be powered, runs discovery on it until BlueZ hears the peripheral, and returns `found`, its `rssi`, `name` and `services` (16-bit UUIDs in their short form). `ble-connect` waits for the services to be resolved. They and `ble-info` return `connected`, `services_resolved`, `paired` and `name`. On Windows they go through WinRT's Bluetooth LE API instead, on the default radio, so `controller` is not used: an advertisement watcher scans, and asking for the services uncached connects. The run keeps each device it connected, because Windows disconnects one that no app holds; `ble-disconnect` lets it go. macOS has no steps, because the adapter does not work on a Mac itself. |
| `ble-pair` (`controller`, `address`) | Pairs with a connected peripheral as an app asks BlueZ to, through a `bluetoothctl` agent with no input or output, so the pairing is Just Works. On Windows it is WinRT's custom pairing, accepting ConfirmOnly, which is Just Works too. Waits for BlueZ to say it is paired, and returns what `ble-info` does. `ble-scan` first removes a device BlueZ has paired with before, so a bond from an earlier run does not carry over. |
| `ble-read`, `ble-write` (`value` in hex, `command` for a write without response), `ble-subscribe`, `ble-notifications` (`count`) (with `controller`, `address` and `uuid`) | Uses a characteristic of a connected peripheral, named by its UUID or `<service>/<uuid>`. A read returns `value` in hex, and a refused read or write returns BlueZ's `error`, or on Windows the ATT error's code and name. `ble-subscribe` starts notifications or indications, held by a `bluetoothctl` until the run ends, and `ble-notifications` waits for `count` values and returns them all, in hex, as `gdbus monitor` saw BlueZ's signals for them. |
| `input-open` (`name`, `timeout_ms`), `input-events` (`name`, `count`, `timeout_ms`), `input-led` (`name`, `led`, `on`) | Reads an input device as a Linux app does, through evdev: the nodes of the devices of that name in `/proc/bus/input/devices`. `input-open` waits for one, starts reading, and returns `found`, its `bus` (`0005` is Bluetooth) and `nodes`. `input-events` waits for `count` key or button presses and for the device to go quiet, then returns what it gave since the last call: the `keys` and `buttons` pressed, by code (linux/input-event-codes.h), and the `x`, `y` and `wheel` motion summed. `input-led` turns `numlock`, `capslock` or `scrolllock` on or off by writing an EV_LED event, so the kernel sends the device its output report. Reading needs root or the `input` group. Linux only. |
| `xinput-pads`, `xinput-rumble` (`index`, `strong`, `weak`) | Uses an Xbox controller as a Windows game does, through XInput. `xinput-pads` returns the connected controllers: each one's `index`, its `buttons` as XInput's bit mask, its triggers `lt` and `rt`, and its `left` and `right` sticks. `xinput-rumble` runs the motors, 0 to 1 each. |
| `x-input` (`name`) | Asks the X server about the input device named `name`, with `xinput`. It returns `listed`, `enabled` (X reads its events only from then on) and `tool`, whether X has made a tool device for it. xf86-input-libinput makes a pen's tool device when the pen first comes into proximity. |

A pattern matches an event when each of its keys matches. The operators are `$gt`, `$lt`,
`$near: [target, tolerance]`, `$contains` and `$any: [patterns]`. `$contains` matches a
substring, or an element of an array. A step's `hint` is added to its failure message.

`skip: {"wsl": "why"}` skips a scenario in an environment. `{"wsl:usb": "why"}` skips one
backend of it there. The environment tags are the OS (`linux`, `windows`, `macos`), `wsl`,
`ci`, `guest` (run by the `guest` command) or else `host`, and on Linux `no-print`, `no-scan` and `x11`. The first two apply where CUPS and
ipp-usb, or ipp-usb, `scanimage` and sane-airscan, are not installed. The printer and scanner
scenarios skip on them, so they run on any Linux machine that has the packages, WSL included.
`x11` applies in an X11 session (`DISPLAY` set, no `WAYLAND_DISPLAY`) with `xinput` installed.
The pen scenario uses it to wait until X has the pen before it restarts the browser.

## What it found (2026-12-16, `guest`, Windows 11 LTSC 24H2, Edge 159)

All 31 scenarios that Windows can run passed in one run of `guest` under WSL's KVM. In the next
run, 30 did, and network-portal-window failed. ble-hid and display skip. The image was not a fresh Windows: it had usbip-win2 and agent-hardware's display
driver from earlier tests.

- The Xbox 360 controller shared the HID gamepad's USB id. Browsers did not see it when a HID
  gamepad had been there before. It has its own id now. Fixed.
- Until `guest` gave the Game Bar's link a program, browsers saw only the first Xbox controller
  after a boot. The guest also froze in about half of the runs of gamepad-xinput-native after a
  HID gamepad. Its processors waited for a spinlock in Microsoft's `hidgamepad.sys`
  (10.0.26100.9278). It has not frozen since, but why is not known.
- network-portal-window depends on Windows opening the browser by itself, which it did in 8 of 10
  runs. In the other two it found the portal, but opened nothing. Run the scenario again then.

## What it found (2026-12-15, WSL2 Ubuntu 24.04, and Ubuntu 24.04 and Windows 11 guests)

- ble (usb) passes in WSL, with BlueZ 5.72: scans, connections, reads, a failing read,
  pairing by Just Works and a read over the encrypted link, notifications, a disconnect from
  the peripheral's side, a confirmed indication, and writes to the `uart` preset with and
  without a response, and refused.
- ble passes in a Windows 11 LTSC 2024 guest too, driven from the guest as ble-hid is below. It
  found that Windows refused the adapter, for want of features and commands BlueZ never asks
  for (docs/DESIGN.md lists them).
- ble-hid passes in the Ubuntu guest, with BlueZ 5.72. The probe ran in the guest and drove
  the CLI in WSL through a relay script given as `--cli`, which plugged the adapter with
  `--vm`. It found that Caps Lock never reached the keyboard: BlueZ dropped every LED report
  but 0, because the report map had no report IDs. The map now numbers its reports.
- Pairing's other methods were checked by hand in WSL, with a BlueZ agent on D-Bus as the
  host's user: Secure Connections passkey entry (the peripheral displays, the host types),
  numeric comparison, legacy passkey entry (the host displays, the agent types), a read of a
  protected characteristic that has BlueZ pair on its own, a Security Request from the
  peripheral, and a reconnection that encrypts with the bond.
- In a QEMU guest, the adapter failed to start: Linux's Read Local Extended Features timed
  out. Its reply is exactly 16 bytes, one full packet of the event endpoint, and QEMU's
  usb-redir joins interrupt packets until a short one, so it waited for more. The adapter now
  ends such an event with a zero-length packet, as USB asks of a transfer that ends on a full
  packet. BlueZ in the guest then finds, connects to and reads the peripheral and receives its
  notifications. The guest image needs `bluez` and `libglib2.0-bin`, and its kernel `btusb`,
  which is in `linux-modules-extra`.
- The scan step first waits for BlueZ to power the controller: right after `plug`, BlueZ may
  not have it yet.
- The scenarios without Bluetooth ran in the Windows guest (Edge 159), with each device plugged
  with `--vm`. These pass: battery, battery-native, camera, gamepad, gamepad-dualsense,
  gamepad-xinput, gps, headset, keyboard-modifiers, keyboard-text, microphone, mouse,
  mouse-absolute, network, network-portal, pen, printer, scanner, sensors, serial,
  serial-lines, smartcard, speaker, storage and touchscreen. The DualShock 4 and the Switch Pro
  pass the DualSense's steps. The display is skipped, because Windows has no driver for a USB one.
- Run inside that guest, with usbip-win2 and the display driver installed there, display passes
  over `idd`, and ble over `usb`. ble failed there when it ran twice in a row: Windows still had
  the first run's adapter, so the second was refused. `unplug` now waits until it is gone.
- smartcard failed there at first: a fresh Windows starts its smart card service only when the
  first reader arrives. The step that lists the readers now tries again until it runs.
- network-portal failed there at first: build 26100 does not ask for DHCP option 114, which
  26300 does. The scenario no longer expects Windows to.
- security-key timed out there, at two dialogs of Windows' own: "Security key setup" and
  "Passkey saved". No site can turn them off. The probe now presses OK in both, through UI
  Automation, and only in those of the account it registers (`src/consent.ps1`). It passes.
- midi failed there: Edge 159 lists no MIDI ports, also when it starts after the plug. WinMM and
  WinRT both list them. The probe now starts the browser with
  `--enable-features=MidiManagerWinrt`, and it passes.

## What it found (2026-12-13, Windows 11 26300, Chrome 158)

- network (usb) passes. `UsbNcm` binds the adapter under usbccgp, and Windows takes the
  lease and the IPv6 prefix. getaddrinfo resolves a fake host through the adapter's DNS
  under `--route domain`. A reset takes Windows about 2 s to report as refused, because it
  sends the SYN twice more first. Chrome's fetch fails on the reset and times out on a drop.
- Windows asks every adapter's DNS server for every name. So the network now answers names
  outside its domain with REFUSED, not NXDOMAIN.
- `ConvertTo-Json` in Windows PowerShell writes a one-element list as the element alone.
- On CI's Linux runner (2026-12-13) the scenario passes too. There, systemd-networkd takes the
  lease within 0.3 s, and `networkctl reload` needs root. Chrome's fetch to a dropped port
  failed after 0.9 s, not timing out, while the IPv6 address was still tentative. So the
  scenario waits for settled addresses first: Chrome on Linux fails a request in flight when
  an address changes.

## What it found (2026-12-14, macOS 27.2, Chrome 159)

- network passes on `dext` and `tunnel`, run with `--cli` pointing at a development-signed
  `AgentHardware.app`. On `dext`, the resolver steps are passed over: macOS makes no
  resolver of the network's DNS server under `--route domain`, so network-portal, which
  reaches the portal by name, is skipped there. network-portal passes on `tunnel`.
- The run found one bug: a tunnel plugged just after another session stopped was refused
  while the old one was still disconnecting. `plug` now waits for it.

## What it found (2026-12-11, macOS 27.2, Chrome 159)

- midi (coremidi) passes. Chrome lists the CoreMIDI virtual source and destination by the
  device's name, and notes and SysEx pass both ways.
- printer (network) passes. CUPS lists the printer that Bonjour announces, and prints to the
  queue `plug` added. Out of paper, the job waits and completes on `ready`.
- scanner (network) passes. ImageCaptureCore finds the scanner Bonjour announces and scans
  the glass and the feeder. It converts pages into Generic RGB, so the scenario allows 60 a
  colour channel. The probe drives ImageCaptureCore from JavaScript for Automation.
- headset (hal) passes. The microphone and speaker of the headset's name pass both ways. The
  scenario presses no call button.
- gamepad-dualsense (iohid) passes, run with `--cli` pointing at an entitled
  `AgentHardware.app`. Chrome on macOS names the pad without its vendor and product ids, so
  the scenario matches "DualSense Wireless Controller".
- gamepad-xbox-series (iohid) passes in Chrome 159 (2026-12-16), the pad in its Bluetooth HID
  form.

## What it found (2026-12-11, Windows 11, Chrome 158)

- headset (usb) passes. Windows names its endpoints "Headset Earphone" and "Headset
  Microphone", of form factor Headset.
- gamepad-dualsense (usb) passes. So do the same steps with `--model dualshock4` and
  `--model switch-pro`, run with `--file`.
- gamepad-xbox-series (usb) passes in Chrome 159 (2026-12-16), and so do the same steps with
  `--model xbox-elite2`. The pads' XInput buttons, sticks, triggers and rumble were checked too.

## What it found (2026-12-08, Windows 11, Chrome 158)

- USB cameras, microphones and speakers lost "agent-hardware" from their names. Their names
  come from iProduct alone. Fixed.
- `plug keyboard` and `plug mouse` returned before kbdhid or mouhid started, so the first
  input was lost. Fixed.
- `type` assumed a US layout. So on a Turkish Q host, "Hello, World!" arrived as
  "Helloö World!". It now types through the host's layout. It also has a Turkish Q table,
  checked character by character in Chrome.
- Chrome reports raw pointer-lock motion at twice the counts that Raw Input reads.
- Chrome ignores an XInput pad that is plugged in after a HID gamepad left the same browser.

## What it found (2026-12-09, Windows 11 and WSL2 Ubuntu, Chrome 158)

- `plug sensors` and `plug battery` on Windows returned when HidUsb started. That was seconds
  before the sensor driver (UMDF) or HidBatt started. They now wait for those.
- Chrome on Windows finds sensors only when it starts. It reads the default sensor of each
  type. So the scenario plugs the hub, then restarts the browser. Magnetometer and
  AmbientLightSensor need both `--enable-blink-features=SensorExtraClasses` and
  `--enable-features=GenericSensorExtraClasses` (with MidiManagerWinrt in the same switch). Light is rounded to 50 lux.
- Windows shows the hub's 3D compass as a Compass with no raw Magnetometer. So Chrome cannot
  connect to a magnetometer. This is not checked.
- Without WebAuthn `hints: ["security-key"]`, Windows asks whether to use a phone or a
  security key. Then it waits for a click.
- In WSLg:
  - Keyboard, mouse, touch and pen input come from Windows over RDP, not from the kernel's
    input devices.
  - Its PulseAudio shows no USB microphone or speaker.
  - Its kernel has no xpad, HID_SENSOR_HUB or HID_BATTERY_STRENGTH.
  - Chrome takes about 2 s to open a PulseAudio output. So the page waits for the
    AudioContext's clock before it plays.
- Chrome on Linux misses a gamepad button that is already held when it opens the pad. It also
  reports no change of the uinput pad's ABS_Z/ABS_RZ triggers, though joydev does.
- CI runs on GitHub's ubuntu-24.04, with Xorg, the dummy driver and libinput. There:
  - UPower takes the battery as a UPS, and polls it every 30 s. But Chrome reads only
    UPower's DisplayDevice, and only when its type is Battery. A UPS makes its type UPS. So
    the page always sees a full, charging battery.
  - An X server that loads only the dummy driver crashes when the display's gud card
    appears, unless `AutoAddGPU` is off.
  - X delivers the wheel as smooth-scroll valuators. Chrome takes the first value after a
    mouse appears as its starting point. So the first wheel report scrolls nothing.
  - xf86-input-libinput makes a pen's tool device when the pen first comes in range, and it
    loses that event. The next event arrives without moving the pointer. Chrome sends no
    pointer events at all from a tool device made after it started. So the scenario brings
    the pen in range at two points, and then restarts the browser. It does this on Linux
    only. On Windows, a restarted browser got no pen input at all.
  - The pen's pointerdown has pressure 0 and tilt 0, because the driver posts the tip press
    without axes. The moves after it carry them.
  - The first motion after Chrome locks the pointer sometimes reports 0,0 (2 of 5 runs). It
    is likely taken for Chrome's warp of the cursor to the window's center. So the scenario
    moves once more.
  - A one-report pen move landed a quarter of the way, under libinput's smoothing. So the
    daemon now approaches the point over three more reports.
- Native battery and storage (2026-12-09): Windows' battery class device follows the battery
  at once. UPower reads a UPS every 30 s. WSL has neither UPower nor udisks, and its sudo
  asks for a password. So both stay skipped there.
- Native (2026-12-09): serial, GPS, storage, smart card and display pass on Windows (usb,
  com0com, idd). Serial, GPS and smart card pass in WSL. Also:
  - Windows' smart card service sends its own APDUs to a new card. So a PIV read outside a
    transaction can lose its pending response (GET RESPONSE answered 6985).
  - pcscd sees a card's removal a moment after `card remove`.
  - com0com sees the app's DTR a moment after the app opens the port. It cannot see the
    app's baud rate.
  - A display's `os` from `plug` predates its place on the desktop. `get` it once
    `observed.mode` is set.

- Native printer (2026-12-10): passes on Windows (usb). Windows 11 makes a queue with the
  Microsoft IPP Class Driver, and Out-Printer's page arrives as a one-page PDF. A job sent
  while out of paper waits, and completes after `printer ready`. WSL has no CUPS or ipp-usb,
  so the scenario is skipped there. Its Linux commands were run by hand in an Ubuntu guest.

- Native scanner (2026-12-10): passes on Windows (usb). Windows 11 binds usbprint, and its
  eSCL-over-USB driver makes a WIA scanner; WIA scans the test page with its colour bars in
  place, and the feeder's first page. Windows also adds a print queue for the scanner. WSL has
  no ipp-usb or SANE, so the scenario is skipped there, and its Linux path is not yet run.

## What it found (2026-12-10, Windows 11 26300, Chrome 158, Turkish Q layout, 150% scale)

- `--via sendinput`: keyboard-text, keyboard-modifiers and mouse pass. Text typed as scan
  codes comes out through the host's layout, AltGr included. `@ # { } [ ] \ | €` were checked
  with a one-off scenario. `~` is a dead key on Turkish Q, and `type` refuses it. Chrome's
  raw pointer lock takes injected motion, although no device is behind it.
- `--via pointer`: touchscreen and pen pass. They land where aimed on a 150% display, because
  the backend injects physical pixels. A finger held still for 10 s lifted as `pointerup`,
  not `pointercancel`. Windows does not cancel a quiet synthetic contact, so nothing repeats
  it.
- mouse-absolute passes with `--via usb` and `--via sendinput`. Both put the pointer where
  aimed on the primary display at 150%. A move to where the pointer already is reports
  nothing to the page. So the scenario moves twice.
- When Synergy (or another mouse-sharing app) sends the pointer to another computer, injected
  and USB mouse motion goes there too. The local cursor is held at the screen's center.
- midi (usb) passes. Chrome lists the device's ports through WinMM, which cuts a name to 31
  characters, so the page also takes a port whose name is the start of the one asked for.
  Notes and SysEx pass both ways. Chrome asks before it gives a page MIDI, so the probe grants
  `midi` and `midi_sysex` for its own origin in the throwaway profile. WSL's kernel has no
  `snd-seq`, which Chrome's Linux Web MIDI needs, so the scenario is skipped there.
