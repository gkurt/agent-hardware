# agent-hardware-probe

End-to-end checks from an app's side. A web page reports what a browser sees of each virtual
device (key events, pointer motion, touch and pen pointer events, the Gamepad API, camera
frames, microphone levels, what plays to a speaker, the Generic Sensor and Battery Status
APIs, WebAuthn). For the kinds a browser cannot reach, native steps do what an app does
through the OS's own interfaces: open a COM port or tty, read a GPS's NMEA, save a file on a
stick where the OS mounted it, read a smart card's PIV certificate over PC/SC, read a
display's mode. The runner plugs and drives devices through the `agent-hardware` CLI, as an
agent would, and checks both. The page is plain HTML and JavaScript and the runner is Rust
with no other dependencies than the OS's own libraries (PC/SC is loaded at run time), so the
same scenarios run on Linux, Windows and macOS; a browser is launched only for scenarios
with page steps.

```sh
cargo build                                    # the CLI and the probe, side by side
agent-hardware-probe list                      # the scenarios
agent-hardware-probe run                       # all of them, on every available backend
agent-hardware-probe run --only camera --via dshow
agent-hardware-probe run --file my-scenario.json    # a scenario under development
agent-hardware-probe serve --open              # the page alone, its events on stdout
```

`run` launches Chrome, Chromium or Edge (`--browser` to choose; `--no-browser` to open the
page yourself, e.g. in Safari) with a throwaway profile and camera/microphone prompts
auto-granted, never Chrome's fake devices. Each run gets its own daemon session, stopped
before and after, named `probe-<scenario>-<backend>`: the same on every invocation, so the
OS knows the devices again (the daemon makes their serials from the session) instead of
keeping a new device node for each run, as Windows does. Run one probe at a time. Lines go
to stderr; a JSON report goes to stdout; the exit code is 1 if a run failed.

**Keyboard, mouse, touch and pen input is real input.** Keys and motion go to the foreground
window; taps and pen strokes go to whatever window is on top at their point (the touch and
pen scenarios wait until the probe window has focus, reminding you every 5 s). Windows keeps
a newly opened window behind the one you are using, so click the probe window when it opens
and leave the keyboard alone until it closes. Each scenario first presses Shift alone (up to
four times, saying so) and types only once the page has seen it, so input meant for the
probe never reaches another window. An `expect` step's `tries` re-runs the `run` step before
it.

## Scenarios

`scenarios/*.json`, built into the binary. A scenario names the `kind` under test and runs
once per backend that `status` reports for that kind (`via` narrows them). Each step is one
of:

| step | does |
|---|---|
| `{"plug": "<kind>", "as": "<alias>", "args": [...]}` | plugs a device; `{run}` in an argument becomes a word unique to the run within an invocation (its session's name) |
| `{"run": ["<command>", "$alias", ...], "check": <pattern>, "as": "<alias>"}` | runs a CLI command; `$alias` is the device's id, `$alias.a.b` a field of what that step returned; `check` matches the command's data |
| `{"page": {"do": "<command>", ...}, "as": "<alias>"}` | asks the page to do something and waits for it (`focus-text`, `arm-pointer-lock`, `zero-motion`, `camera`, `microphone`, `where`, `play`, `battery`, `sensors`, `webauthn-create`, `webauthn-get`, `reset`); `$alias.result.x` is its result |
| `{"native": {"do": "<command>", "os": "$alias.os", ...}, "check": <pattern>, "as": "<alias>", "tries": n}` | does what a native app does (below), in this process; `tries` runs it again, 300 ms apart, while it fails or until `check` matches |
| `{"expect": <pattern>, "timeout_ms": n}` | waits for a page event matching the pattern, after the last plug, run or page step |
| `{"restart_browser": "why"}` | closes the browser and opens a new one, for what a browser takes in only once |
| `"only": ["linux", "windows:usb"]` on any step | does the step only where one of these environment tags (or tag and backend) applies, and passes over it elsewhere; a `!tag` (`"!macos:cgevent"`) passes over it where that tag applies |

Native commands take the device by the `os` object that `plug` or `get` returned, so the same
step finds a COM port on Windows and a tty on Linux:

| `do` | does |
|---|---|
| `serial-open` (`baud`), `serial-write` (`text`, with `\r \n \t`), `serial-read` (`until`, `timeout_ms`), `serial-lines`, `serial-close` | a serial port as a terminal program uses it: raw 8N1, DTR and RTS up while open; `serial-lines` reads DCD, DSR, RI and CTS |
| `nmea` (`status` A or V, `timeout_ms`) | reads NMEA 0183 until an RMC with that status, and the rest of its epoch: `lat`, `lon`, `fix_quality`, `satellites`, the sentences seen, bad checksums |
| `file-write` (`name`, `text`), `file-read` (`name`), `dir-list` | files where the OS mounted the stick (its drive letter, or its mount in /proc/mounts); writes are flushed to the device |
| `card-readers`, `card-present` (`reader`), `piv-certificate` (`reader`) | PC/SC (winscard, pcsclite, or macOS' PCSC framework): the readers, whether a card is in, and the SHA-256 of the certificate in PIV slot 9A, read in one transaction |
| `storage-mount` | where the stick is mounted; with no desktop session to mount it (a CI runner), mounts it through udisks as a file manager would, or else with `sudo -n mount` owned by this user, and unmounts it when the run ends |
| `battery` | the battery on its own as the OS reports it to apps: Windows' battery class device (IOCTL_BATTERY_QUERY_STATUS) that HidBatt made of it, or UPower's `ups_hiddevN` on Linux; `level` 0..1, `charging`, `plugged` |
| `display-mode` | the mode the OS drives the display in: Windows' current display settings for its GDI name, the DRM connector's modes on Linux, or CoreGraphics' mode for its display id on macOS |

A pattern matches an event when each of its keys matches. Operators: `$gt`, `$lt`,
`$near: [target, tolerance]`, `$contains` (substring, or array element), `$any: [patterns]`.
A step's `hint` is added to its failure message. `skip: {"wsl": "why"}` skips a scenario in
an environment, `{"wsl:usb": "why"}` one backend of it there.

## What it found (2026-12-08, Windows 11, Chrome 158)

- USB cameras, microphones and speakers lost "agent-hardware" from their names, which come
  from iProduct alone; fixed.
- `plug keyboard` and `plug mouse` returned before kbdhid or mouhid started, so the first
  input was lost; fixed.
- `type` assumed a US layout, so on a Turkish Q host "Hello, World!" arrived as
  "Helloö World!". It now types through the host's layout and has a Turkish Q table, checked
  character by character in Chrome.
- Chrome reports raw pointer-lock motion at twice the counts that Raw Input reads.
- Chrome ignores an XInput pad that is plugged in after a HID gamepad left the same browser.

## What it found (2026-12-09, Windows 11 and WSL2 Ubuntu, Chrome 158)

- `plug sensors` and `plug battery` on Windows returned when HidUsb started, seconds before
  the sensor driver (UMDF) or HidBatt; they now wait for those.
- Chrome on Windows finds sensors only when it starts, and reads the default one of each
  type; the scenario plugs the hub, then restarts the browser. Magnetometer and
  AmbientLightSensor need both `--enable-blink-features=SensorExtraClasses` and
  `--enable-features=GenericSensorExtraClasses`. Light is rounded to 50 lux.
- Windows shows the hub's 3D compass as a Compass with no raw Magnetometer, so Chrome cannot
  connect to a magnetometer; not checked.
- Without WebAuthn `hints: ["security-key"]` Windows asks whether to use a phone or a
  security key and waits for a click.
- WSLg: keyboard, mouse, touch and pen input come from Windows over RDP, not from the kernel's
  input devices; its PulseAudio shows no USB microphone or speaker; its kernel has no xpad,
  HID_SENSOR_HUB or HID_BATTERY_STRENGTH. Chrome takes about 2 s to open a PulseAudio output,
  so the page waits for the AudioContext's clock before it plays.
- Chrome on Linux misses a gamepad button already held when it opens the pad, and reports no
  change of the uinput pad's ABS_Z/ABS_RZ triggers, though joydev does.
- CI (GitHub's ubuntu-24.04, Xorg with the dummy driver and libinput): UPower takes the
  battery as a UPS and polls it every 30 s, but Chrome reads only UPower's DisplayDevice and
  only when its type is Battery, which a UPS makes type UPS, so the page always sees a full,
  charging battery. An X server that loads only the dummy driver crashes when the display's
  gud card appears, unless `AutoAddGPU` is off. X delivers the wheel as smooth-scroll
  valuators, and Chrome takes the first value after a mouse appears as its starting point,
  so the first wheel report scrolls nothing. xf86-input-libinput makes a pen's tool device
  when the pen first comes in range and loses that event, and the next one arrives without
  moving the pointer. Chrome sends no pointer events at all from a tool device made after it
  started, so the scenario brings the pen in range at two points and then restarts the
  browser, on Linux only: on Windows a restarted browser got no pen input at all. Its pointerdown has pressure 0 and tilt 0, as the driver posts the tip press
  without axes; the moves after it carry them.
  The first motion after Chrome locks the pointer sometimes reports 0,0 (2 of 5 runs), likely
  taken for Chrome's warp of the cursor to the window's center; the scenario moves once more.
  A one-report pen move landed a quarter of the way, under libinput's smoothing: the daemon
  now approaches the point over three more reports.
- Native battery and storage (2026-12-09): Windows' battery class device follows the battery
  at once; UPower reads a UPS every 30 s. WSL has neither UPower nor udisks, and its sudo
  asks for a password, so both stay skipped there.
- Native (2026-12-09): serial, GPS, storage, smart card and display pass on Windows (usb,
  com0com, idd); serial, GPS and smart card pass in WSL. Windows' smart card service sends
  its own APDUs to a new card, so a PIV read outside a transaction can lose its pending
  response (GET RESPONSE answered 6985); pcscd sees a card's removal a moment after `card
  remove`; com0com sees the app's DTR a moment after it opens the port and cannot see its
  baud rate. A display's `os` from `plug` predates its place on the desktop: `get` it once
  `observed.mode` is set.

## What it found (2026-12-10, Windows 11 26300, Chrome 158, Turkish Q layout, 150% scale)

- `--via sendinput`: keyboard-text, keyboard-modifiers and mouse pass. Text typed as scan
  codes comes out through the host's layout, AltGr included (`@ # { } [ ] \ | €` checked
  with a one-off scenario; `~` is a dead key on Turkish Q, which `type` refuses), and Chrome's
  raw pointer lock takes injected motion although no device is behind it.
- `--via pointer`: touchscreen and pen pass, landing where aimed on a 150% display (the
  backend injects physical pixels). A finger held still for 10 s lifted as `pointerup`, not
  `pointercancel`: Windows does not cancel a quiet synthetic contact, so nothing repeats it.
- mouse-absolute passes with `--via usb` and `--via sendinput`: both put the pointer where
  aimed on the primary display at 150%. A move to where the pointer already is reports nothing
  to the page, so the scenario moves twice. With Synergy (or another mouse-sharing app) sending
  the pointer to another computer, injected and USB mouse motion goes there too, and the local
  cursor is held at the screen's center.
