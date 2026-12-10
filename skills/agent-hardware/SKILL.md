---
name: agent-hardware
description: Plug emulated keyboards, mice, gamepads, touchscreens, pens, webcams, microphones, speakers, USB sticks, serial ports, FIDO2 security keys, GPS receivers, motion and light sensors, batteries, smart card readers and monitors into the computer and drive them, to test or operate software that reads real input devices, draws on a second screen, plays sound, imports and exports files on removable drives, takes touch or stylus input, signs in with a passkey, security key or smart card (PIV), talks to a device over a serial port, follows a location, reacts to rotation or ambient light, or handles low battery and power loss; or boot a QEMU virtual machine and plug the same devices into it. Use alongside agent-desktop (accessibility tree) and agent-browser (web pages) when an app needs actual device input, device hotplug, or hardware that has no injection API.
---

# agent-hardware

`agent-hardware` creates virtual peripherals the OS treats as real hardware, and lets you
drive them command by command. Devices stay plugged in between commands until you unplug
them or stop the session.

## The loop

1. `agent-hardware status`: which backends work here, and the `fix` for any that don't.
2. `agent-hardware plug <kind>`: returns the device's `id` (`kbd1`, `mouse1`, `pad1`, `cam1`,
   `mic1`, `spk1`, `disk1`, `serial1`, `touch1`, `pen1`, `key1`, `gps1`, `sensors1`, `bat1`,
   `card1`, `display1`).
3. Act on the id: `press`, `hold`/`release`, `type`, `move`, `scroll`, `stick`, `trigger`;
   for a camera or microphone, `feed`; for a speaker, `record`; for storage, `files`;
   for a touchscreen, `tap`, `swipe`, `pinch` and `touch`; for a pen, `pen`, `tap` and
   `swipe`; for a serial port, `send`, `read`, `expect` and `signal`; for a security key,
   `approve`; for a GPS receiver, `position`; for sensors, `sensor`; for a battery,
   `battery`; for a smart card reader, `card`; for a display, `screenshot` and `record`.
4. Observe the effect with agent-desktop, agent-browser or a screenshot. `get <id>` shows
   what the device *sent* and what the OS told it (keyboard LEDs); it cannot show what the
   app did with the input. `timeline` shows the same over time: each change the OS made and
   each command you gave, in order, with times.
5. `agent-hardware unplug <id>` (or `stop`) when done.

## Commands

```sh
agent-hardware plug keyboard                 # --via usb|uinput|sendinput|cgevent, --id, --name
agent-hardware press kbd1 ctrl+shift+t       # tap a combination
agent-hardware type kbd1 "hello, world"      # through this computer's layout; --layout us|gb|de|fr|es|it|tr; --stdin for secrets
agent-hardware hold kbd1 shift               # stays down...
agent-hardware release kbd1                  # ...until released (no target = everything)

agent-hardware plug mouse
agent-hardware move mouse1 120 -40           # relative: +x right, +y down
agent-hardware click mouse1 right
agent-hardware scroll mouse1 3               # notches, +down; --dx for horizontal

agent-hardware plug mouse --absolute         # a USB tablet: it moves to a point
agent-hardware move mouse2 --to 0.5,0.5      # 0..1 of the main display, 0,0 top left
agent-hardware click mouse2 left             # clicks where it is

agent-hardware plug gamepad
agent-hardware press pad1 a                  # a b x y lb rb back start guide ls rs up down left right
agent-hardware stick pad1 left 0 1           # -1..1, +y up; stays until moved
agent-hardware trigger pad1 rt 0.5           # 0..1
agent-hardware release pad1                  # all buttons up, sticks centered
agent-hardware plug gamepad --xinput         # an Xbox 360 controller instead: what most Windows games read
                                             # (XInput); same commands; get shows rumble and the player LED

agent-hardware plug touchscreen              # ten fingers; points are x,y in 0..1, 0,0 top left
agent-hardware tap touch1 0.5,0.5            # --count 2 for a double tap, --hold-ms 800 for a long press
agent-hardware swipe touch1 0.5,0.8 0.5,0.2  # through any number of points; --ms 300, --fingers 2
agent-hardware pinch touch1 0.5,0.5 --from 0.1 --to 0.4   # finger spread, as a fraction of the screen: zoom in
agent-hardware touch touch1 down 0.2,0.3     # move, up: one finger at a time (--finger 0..9) stays down
agent-hardware release touch1                # every finger up

agent-hardware plug pen                      # a stylus on the screen, with pressure and tilt
agent-hardware pen pen1 hover 0.3,0.3        # in range, not touching
agent-hardware pen pen1 down --pressure 0.8 --tilt -10,20   # at the hover point (or give one)
agent-hardware pen pen1 move 0.6,0.4         # draws while down; also up, away
agent-hardware pen pen1 hover 0.5,0.5 --eraser true          # the other end; --barrel true holds the side button
agent-hardware swipe pen1 0.1,0.1 0.9,0.9 --pressure 0.4     # a whole stroke; tap works too

agent-hardware plug camera                   # --size 1280x720 --fps 30 (default 640x480 at 30); Windows: --via mf|dshow
agent-hardware feed cam1 bars                # moving color bars (the default)
agent-hardware feed cam1 color:#00ff80       # or a name: red, green, blue, white, black, gray
agent-hardware feed cam1 ./face.jpg          # image, letterboxed to the camera size
agent-hardware feed cam1 ./clip.mp4          # video, looped in real time (needs ffmpeg)

agent-hardware plug microphone               # 48 kHz mono; --via pulse: a source in PipeWire/PulseAudio, no USB; Windows: --via cable; macOS: --via hal
agent-hardware feed mic1 ./hello.wav         # any audio file, played once, then silence
agent-hardware feed mic1 ./noise.mp3 --loop  # played over and over
agent-hardware feed mic1 tone:1000           # or tone (440 Hz), noise, silence (the default)

agent-hardware plug speaker                  # 48 kHz stereo; apps can pick it as an output (--via pulse, --via cable too)
agent-hardware record spk1                   # start recording what plays
agent-hardware record spk1 --stop            # length, peak and RMS level, silent or not
agent-hardware record spk1 --stop --out ./played.wav   # ...and keep it as a WAV
agent-hardware plug microphone --default     # ...and make it this computer's default input until it is unplugged
agent-hardware configure spk1 --default      # make a plugged one the default; Windows: --role console|multimedia|communications; macOS: --role console|alerts
agent-hardware configure spk1 --reset        # put back the default it replaced, now
agent-hardware host audio                    # every input and output the OS lists, what each is the default for, which are yours

agent-hardware plug display --position right-of:primary --mode 1280x720   # placed once plugged
agent-hardware configure display1 --position above:display2   # or left-of|below:<id|primary|display id>, or x,y
agent-hardware configure display1 --primary  # the menu bar's display; the user's go back on unplug
agent-hardware host displays                 # every display: where, its mode, which is primary, which are yours

agent-hardware plug storage --from ./fixtures  # a USB stick holding a copy of these files
agent-hardware plug storage --size 1G        # blank (default 64M), FAT formatted
agent-hardware plug storage --image ./stick.img --read-only   # an existing disk image
agent-hardware files disk1                   # what is on the stick now
agent-hardware files disk1 --out ./exported  # ...copied out

agent-hardware plug serial                   # a USB serial port: /dev/ttyACM0, COM3, ...; --via pty: /dev/pts/N (macOS: /dev/ttysNNN); --via com0com
agent-hardware expect serial1 "AT\r"         # wait for what the app writes (--timeout-ms, 10000)
agent-hardware send serial1 "OK\r\n"         # answer; escapes \r \n \t \0 \e \\ \xHH
agent-hardware expect serial1 'ver=(\d+)' --regex   # data.groups holds the captures
agent-hardware send serial1 "02 10 ff" --hex # binary
agent-hardware read serial1 --wait-ms 1000   # everything the app wrote since the last read
agent-hardware signal serial1 dcd dsr=on ri=off   # modem status lines the app sees; also break, framing, parity, overrun

agent-hardware plug security-key             # a FIDO2 key: passkeys and 2FA in browsers and apps
agent-hardware plug security-key --pin 1234  # one that already has a PIN
agent-hardware plug security-key --presence manual   # each request waits for approve
agent-hardware approve key1                  # touch it for the waiting request (waits --timeout-ms 10000 for one)
agent-hardware approve key1 --deny           # or refuse it, as a user who says no

agent-hardware plug gps                      # a USB GPS receiver: NMEA on /dev/ttyACM0, COM4, ...
agent-hardware position gps1 51.5007,-0.1246 --alt 12   # a fix here (lat,lon in degrees)
agent-hardware position gps1 51.5007,-0.1246 51.5033,-0.1196 --speed 14   # travel a route, m/s
agent-hardware position gps1 --hdop 6 --satellites 4   # a poor fix where it is
agent-hardware position gps1 --lost          # no fix: satellites lost

agent-hardware plug sensors                  # accelerometer, gyroscope, compass, ambient light, orientation
agent-hardware sensor sensors1 accel portrait   # a pose: flat, face-down, portrait, portrait-flipped, landscape-left, landscape-right
agent-hardware sensor sensors1 accel 0 -9.8 0   # or x y z in m/s²
agent-hardware sensor sensors1 gyro 0 0 30   # degrees a second
agent-hardware sensor sensors1 magnet 20 0 -44   # microtesla
agent-hardware sensor sensors1 light 5       # lux: a dark room (sunlight is 30000 and more)

agent-hardware plug battery                  # a battery (a UPS to the OS), full and charging
agent-hardware battery bat1 15 --unplugged   # 15 %, on battery; time left follows unless --minutes
agent-hardware battery bat1 --plugged --charging false   # on the charger but held, as battery care does
agent-hardware plug battery --vm vm1         # for a critical battery: the guest hibernates, not this computer

agent-hardware plug smartcard                # a reader with a PIV card in it (PIN 123456)
agent-hardware plug smartcard --algorithm rsa2048   # an RSA key: what Windows signs and logs in with
agent-hardware plug smartcard --pin 24681357 --cert ./me.pem --key ./me.key   # your certificate and key (P-256 or RSA-2048)
agent-hardware card card1 remove             # take the card out; insert puts it back

agent-hardware plug display --vm vm1         # a monitor the OS extends its desktop onto (Windows host: --via idd); --size 2560x1440 --refresh 75 (default 1920x1080 at 60)
agent-hardware screenshot display1 --out ./screen.png   # exactly the pixels the OS sent it
agent-hardware screenshot display1 --out ./screen.png --settle-ms 500   # once nothing changed for 500 ms
agent-hardware record display1               # start filming what it shows; --fps 10 (default 30, at most 60)
agent-hardware record display1 --stop --out ./screen.mp4   # also .mkv, .mov, .webm or .gif

agent-hardware vm start ./ubuntu.img         # boot a guest; --memory 4G --cpus 4 --persist --cdrom x.iso
agent-hardware vm wait vm1                   # until its guest agent answers (first boot: minutes)
agent-hardware plug keyboard --vm vm1        # any device kind, into the guest instead of this computer
agent-hardware vm exec vm1 -- lsusb          # run a program in the guest: exit_code, stdout, stderr
agent-hardware vm screenshot vm1 --out ./screen.png
agent-hardware vm get vm1                    # console's last lines, guest agent up or not
agent-hardware vm stop vm1                   # power off now; its devices are unplugged

agent-hardware list
agent-hardware get kbd1
agent-hardware unplug --all

agent-hardware wait 500                      # milliseconds
agent-hardware wait kbd1 --until observed.leds.caps_lock=true   # until get shows it; also path alone, path!=value; --timeout-ms 10000
agent-hardware timeline                      # what the OS and you did, in order: {seq, ms, device, by, ...}
agent-hardware timeline kbd1 --since 42      # one device, only entries after seq 42 (an earlier reply's next)
agent-hardware batch '[["press","kbd1","ctrl+l"],["type","kbd1","example.com"],["press","kbd1","enter"]]'   # in order, one call; --bail; or the JSON on stdin
agent-hardware mcp                           # every command as an MCP tool over stdio (vm start is vm_start)
```

`batch` returns each command's envelope in `data.results`; it is ok only if all were, and
otherwise its error names the first that failed (`details.index`), the rest having run
unless `--bail`. `wait --until` takes a path into what `get` returns (`observed.mode`,
`os.event_nodes.0`); alone it waits for the value to be set (not null, false, 0 or empty),
and a string compares as itself, anything else as JSON (`true`, `3`). It fails with
`TIMEOUT`, `details.value` holding the last value seen. In `mcp`, a tool's arguments are
the command's own, by name (`hold_ms`, not `--hold-ms`), and its result is the envelope,
`isError` when not ok; `type` takes its text as `text` there.

`timeline` is the session's history, kept from the daemon's start (the newest 10,000
entries): `by: "os"` entries are a value of `observed` that changed (`path`, `from`, `to`:
`leds.caps_lock` false to true, `rumble.left`, `open`, `line`, `mode`, `volume_db`,
`waiting_for_touch`...), and `by: "agent"` entries are the commands that act on a device
(`command`, `args`, and `error` if it failed), logged as they start so their effects come
after them. `ms` counts from the daemon's start (`start_unix_ms`). It samples `observed`
every 20 ms, so a change that comes and goes faster can be missed, and leaves out counters
(bytes, frames, reports, the GPS fix); `get` has those. Pass the reply's `next` as `--since`
to see only what came after; `dropped` says how many were lost to the limit. A device's
history stays after it is unplugged.

## Backends

- `usb` (default when available): an emulated USB device on a virtual host controller. The
  OS enumerates it and binds its own driver, so apps cannot tell it from hardware. Linux:
  the kernel's vhci-hcd. Windows: usbip-win2, installed by an administrator; `os.instance_id`
  is the device's PnP instance id, `os.pnp` its device tree with each node's driver,
  `os.com_ports` a serial port's or GPS receiver's `COMx`, `os.disks` a USB stick's
  `\\.\PhysicalDriveN` and drive letters. On Linux, `os.missing_module` names a kernel
  module the device needs and this kernel lacks (xpad for `--xinput`), so nothing binds it.
  Windows has no driver for USB displays, so there `plug display --via usb` warns and
  nothing draws on it: use `--via idd`.
- `vm`: the same USB device, plugged into a QEMU guest's USB controller with `--vm <name>`.
  The guest's own drivers bind it. Verified with Linux guests; Windows guests are untested.
  QEMU runs on Windows hosts too (WHPX acceleration when the Windows Hypervisor Platform is
  on, `--accel whpx`; emulated otherwise, with a `warning`), untested there.
- `pty` (Linux): a serial port or GPS receiver (NMEA each second) as a pseudo-terminal,
  `/dev/pts/N` in `os.tty_nodes`, as socat makes. Needs no setup or kernel module, so it works in containers; but it has no
  modem lines (`signal` fails with `UNSUPPORTED`), and the kernel forces 8 data bits and no
  parity, so `observed.line` shows `8N1` whatever the app set. `open` and the baud rate are
  reported as over USB.
- `pulse` (Linux): a microphone or speaker in the desktop's sound server, PipeWire (with
  pipewire-pulse) or PulseAudio, through `pactl`, `pacat` and `parec` (pulseaudio-utils). No
  setup, no sound card: apps see "agent-hardware Microphone" among inputs (its null sink,
  "... (feed)", also shows among outputs) or "agent-hardware Speaker" among outputs.
  `os.pulse_source` / `os.pulse_sink` name it for `parec --device` or `paplay --device`.
  `feed`, `record` and `observed` work as over USB. Works where `usb` can't (no vhci-hcd)
  and under WSLg, whose sound server is PulseAudio.
- `uinput` (Linux): a kernel input device. Lighter, but reports itself as virtual. Input
  devices only: cameras, storage, security keys, GPS receivers, sensors, batteries, smart
  card readers and displays always come `--via usb` (microphones and speakers also `--via
  pulse`, serial ports `--via pty`). A touchscreen comes `--via uinput` by default where the
  kernel has no `hid-multitouch` driver (WSL's kernel, for one): over USB it would be read as
  a single pointer, and `plug --via usb` says so in a `warning`. A kernel without
  `hid-sensor-hub` (WSL's) gives sensors only a raw HID node, and `plug sensors` warns the
  same way: plug them `--vm` into a guest with the driver for IIO sensors. A display needs
  the `gud` driver (Linux 5.13+, Ubuntu's `linux-modules-extra`); WSL's kernel has none, so
  there a display enumerates but nothing draws on it, and `plug` warns: plug it `--vm`.

- `sendinput` (Windows): a keyboard or mouse as input injected with `SendInput`. No driver
  and no administrator, so `plug keyboard` and `plug mouse` get it where usbip-win2 is
  missing (or neither elevation nor the broker can attach), as Linux falls back to
  `uinput`. Apps get its keys, clicks, wheel and motion, but it is not a device: `plug` warns
  that Windows marks the input injected (Raw Input shows no device behind it), that windows
  of elevated apps ignore it unless agent-hardware runs elevated, and that several plugged
  keyboards or mice are one stream (one's held Shift is all of theirs). `type` works through
  the foreground window's layout, AltGr included. Unavailable while the session is locked or
  the secure desktop is up; a `send` then fails `PERMISSION_DENIED`. `observed.injected`
  counts inputs; a keyboard's `observed.leds` are the system's lock states, a mouse's
  `observed.cursor` where the pointer is (physical pixels).
- `pointer` (Windows 10 1809+): a touchscreen or pen as a synthetic pointer device, the
  driver-free fallback for those kinds as `sendinput` is for keyboards and mice. Apps get
  touch and pen pointer input (ten fingers; pen pressure, tilt, hover, barrel button and
  eraser end), mapped onto the primary display, with the same warning and limits as
  `sendinput`. `observed.screen` is the display it maps onto, in physical pixels.
- `com0com` (Windows): a serial port or GPS receiver as one end of a com0com null-modem
  pair; apps open the other end, named in `os.com_ports`. Bytes, breaks and the app's DTR
  and RTS (`observed.dtr`, `observed.rts`) cross the pair, but not the app's baud rate or
  framing, and not framing, parity or overrun errors (`signal` refuses those with
  `UNSUPPORTED`). On a pair com0com's installer made, `dcd` and `dsr` move together and
  `ri` stays off, and `observed.open` is null; a pair `agent-hardware setup` made (elevated)
  gives each line its own wire and reports `open`.
- `dshow` (Windows): a camera as a DirectShow capture source registered for you alone: no
  driver and no administrator. Apps that list DirectShow cameras (browsers, Zoom, Teams,
  OBS, ffmpeg `-f dshow`) see it by its name; the Camera app and other Media
  Foundation-only apps don't (use `mf`). An app already running may need restarting to see a
  new camera. It offers one size and rate, as YUY2, RGB32 and RGB24. `observed.streaming`,
  `observed.viewers` (each app's pid and format) and `observed.frames_delivered` show who is
  watching; `os.clsid` and `os.friendly_name` identify it.
- `mf` (Windows 11): a camera as a Media Foundation virtual camera, which every app sees,
  the Camera app included. It needs a one-time elevated registration
  (`crates\agent-hardware-mfcam\register.ps1`), which `status` names; the daemon then needs
  no administrator. Windows lists it as "<name> Windows Virtual Camera", offering NV12 and
  YUY2 at the plugged size and rate, and asks the user under Settings > Privacy > Camera
  (a refusal is `PERMISSION_DENIED`). `observed.streaming`, `observed.format` and
  `observed.frames_delivered` show an app using it. Eight at once at most.
- `cable` (Windows): a microphone or speaker on a virtual audio cable you installed
  (VB-CABLE, its A–D siblings, Virtual Audio Cable). Apps pick the endpoint in
  `os.select`: a microphone's is the cable's recording half ("CABLE Output"), a speaker's
  its playback half ("CABLE Input"). `feed`, `record` and `observed` work as over USB: a
  clip plays only while an app records, a recording holds only what apps played (it can be
  a few tens of milliseconds short where the cable resynchronizes its clocks). One device
  per cable; with every cable in use, `plug` fails with `BACKEND_UNAVAILABLE`. Volume and
  mute are the endpoint's, set in Windows; agent-hardware never changes them or the default
  devices.
- `pty` (macOS) is the only serial and GPS backend there, as on Linux; `observed.line`
  shows what the app set, and `signal` fails with `UNSUPPORTED`.
- `diskimage` (macOS): a USB stick as a raw disk image attached as a removable disk, which
  Finder mounts as it would a stick. `os.block_nodes` (`/dev/diskN`), `os.mount_points` and
  `os.image` say where; `observed` has `mounted`, `ejected` (the user or an app ejected it)
  and the bytes read and written. `unplug` detaches it, forcibly if an app holds it open; a
  dead daemon's images are detached by the next one.
- `cgvirtual` (macOS): a display as a CoreGraphics virtual display, which macOS extends the
  desktop onto, placed right of the others and never made main. `os.display_id` and
  `os.bounds` say where; `screenshot`, `record` and `observed` (mode, `on`, `main`,
  `mirrors`, updates) work as for a USB display, and need the Screen Recording permission for
  the terminal or app that runs agent-hardware (`status` warns without it).
- `cgevent` (macOS): a keyboard or mouse as input posted into the system's event stream.
  Needs the Accessibility permission for the terminal or app that runs agent-hardware
  (`status` says so, with where to grant it). Apps get its keys, clicks, wheel and motion,
  but it is not a device: `plug` warns that apps reading devices directly see nothing, and
  that includes Chrome's raw pointer lock (`unadjustedMovement`; plain pointer lock works).
  `type` follows the host's input source for US and Apple's `-PC` layouts; with another,
  it refuses unless given `--layout`. `observed.posted` counts events; a mouse's
  `observed.cursor` is where the pointer is.
- `hal` (macOS): a microphone or speaker from agent-hardware's audio plug-in, which `sudo
  agent-hardware setup` installs once (restarting coreaudiod, which interrupts sound for a
  moment). Apps list it by the plugged name; `os.uid` is its CoreAudio UID, the endpoint id
  for `host audio` and `--default`. `feed`, `record` and `observed` work as over USB: a clip
  plays only while an app records (`observed.ms_starved` counts what the reader got no sound
  for), a recording holds only what apps played. A device lives as long as its daemon: one
  killed takes its devices with it within five seconds. After coreaudiod restarts, the
  daemon adds them again (`observed.readded` counts it), still the defaults they were.
- `iohid` (macOS): keyboards, mice, gamepads, touchscreens, pens, security keys, sensors and
  batteries as HID devices, the same devices and reports as over USB (`--xinput` is
  refused: not HID). Only for an agent-hardware built into `AgentHardware.app` and signed
  with a provisioning profile that grants `com.apple.developer.hid.virtual.device`
  (`packaging/macos/build-app.sh`); otherwise `status` lists it unavailable, saying why, a
  keyboard or mouse goes through `cgevent`, and the other kinds fail with
  BACKEND_UNAVAILABLE. `observed.reports_sent` counts the input reports IOKit took.
  macOS itself has no touchscreen support and no sensor API, so a touchscreen or sensor hub
  reaches only apps that read HID devices; a battery is taken for a UPS (`pmset -g ps`),
  which Chrome's Battery Status API does not follow. Unplugged, it becomes the computer's
  power source: macOS alerts that it runs on UPS backup power, applies its UPS Power
  settings (often sleep after a minute idle) and any UPS shutdown setting (`pmset -g ups`).
  A pen points on the main display and hovers, touches down and draws as a pen, but apps
  read its pressure and tilt as 0.
  `plug` says so in its warning.
- `cmio` (macOS): a camera of agent-hardware's camera extension, which apps list as
  "agent-hardware Camera 1" or "2" (`os.name`; `--name` cannot rename it). Only once the
  extension is active: an `AgentHardware.app` built by `packaging/macos/build-app.sh` with a
  provisioning profile granting System Extensions, its `sudo ... setup` run (which copies
  it to /Applications), and the extension allowed in System Settings; otherwise `status` lists it
  unavailable, saying how. `feed` works as for any camera; apps pick 640x480, 1280x720 or
  1920x1080 at 30 fps and frames are fitted to it (`observed.format`, `observed.viewers`).
  Two cameras at once; a third finds both taken (BACKEND_UNAVAILABLE).
- `ifd` (macOS): a smart card in one of the two readers ("agent-hardware Reader 1" and 2)
  of agent-hardware's reader driver, which `sudo agent-hardware setup` installs and lists in
  /etc/reader.conf; the readers stay, empty, while nothing is plugged. The card is the same
  PIV card as over USB, and macOS's own PIV support makes a token of it
  (`security list-smartcards`, the identity in the keychain), so apps sign with it as with
  a YubiKey, macOS asking for the PIN in its own dialog. `card insert|remove` work; a
  daemon that exits takes its cards out. A third card finds both readers taken
  (BACKEND_UNAVAILABLE).
- `idd` (Windows): a display as a monitor on agent-hardware's Indirect Display driver,
  which must be installed (`drivers/idd`, by setup; test signing stays off); plugging needs an elevated
  daemon or the broker (below). Windows lists it among its displays (`os.display` gives its `\\.\DISPLAYn`,
  position and size); `screenshot`, `record` and `observed` (mode, `on`, updates) work as
  for a USB display. The pointer is drawn into its picture.

Four commands prepare a machine and take it back, and all change it, so run them only when
the user asks (`--print` on any shows what would happen, changing nothing):

- `agent-hardware install` lists what backends and commands stand on (ffmpeg, QEMU,
  usbip-win2, pcscd, ...), whether each is installed, and how. `install <name>...` (or
  `all`, every missing one) installs them with the OS's package manager: apt-get, dnf or
  pacman as root on Linux, winget on Windows (an installer may raise its own UAC prompt),
  Homebrew on macOS (as you, never with sudo).
  com0com (Windows) has no package: `install com0com`, elevated, downloads its signed build
  and runs the installer only if the zip and installer match the SHA-256 hashes pinned in
  agent-hardware (`details.results[].stages` shows each check). VB-CABLE's licence leaves
  installing it to the user: it is listed in `details.by_hand` with where it comes from, and
  the command fails with `UNSUPPORTED`. A package manager that fails gives
  `INSTALL_FAILED` with its output's last lines in `details.results`. Afterwards open a new
  shell (for PATH) and run `agent-hardware stop`, so the daemon sees the new tools.
- `agent-hardware setup` (Linux and macOS: `sudo`; Windows: an elevated PowerShell) makes
  agent-hardware's own machine-wide changes. On Linux, `usb` and `uinput` need it once
  (`pty` and `pulse` don't). On macOS only `hal` needs it: it installs the audio plug-in. On Windows its `steps` are: wire a com0com pair for `signal`,
  register the `mf` camera's source DLL, test-sign and install the `idd` display driver,
  and install the `agent-hardware-broker` service. Each runs only when due and possible;
  `skipped` says why not and `fix` what to do. Setup never turns test signing on, and
  nothing needs it. The broker attaches `usb` devices and creates
  `idd` displays for the user who ran setup, so their daemons need no administrator;
  `status` shows `platform.broker`. Without it, those two backends need the daemon elevated
  (`agent-hardware stop`, then run from an elevated shell).
- `agent-hardware uninstall` lists the packages `install` added (it records only those
  that were missing before, in a ledger: `/var/lib/agent-hardware/ledger.json` on Linux,
  `%LOCALAPPDATA%\agent-hardware\ledger.json` on Windows, `~/Library/Application
  Support/agent-hardware/ledger.json` on macOS, where Homebrew installs as you, not root). `uninstall <name>...` (or `all`)
  removes them; a name install did not record is refused with `INVALID_ARGS`, since the
  package is the user's. On Linux dpkg, rpm or `pacman -R` remove them, which refuse to
  take anything that depends on them along (`INSTALL_FAILED`, and the package stays
  recorded).
- `agent-hardware teardown` (sudo; Windows: elevated) undoes `setup`: on Linux the udev
  rules, modules list, polkit rule, `agent-hardware` group and libccid entry; on Windows the
  broker service, the com0com pairs setup added, the `mf` registration, and the display
  driver with its test certificate. It leaves installed packages and test signing alone. Run `agent-hardware
  stop` first, so no device is plugged while its backend goes.

When `status` or `plug` fails with `BACKEND_UNAVAILABLE`, show the user the `fix` rather
than retrying.

## Output and errors

Every command prints one JSON envelope: `{version, ok, command, data}` or
`{version, ok: false, command, error: {code, message, disposition: {retry}, fix?, details?}}`.
Branch on `error.code`. Retry only when `error.disposition.retry` is `safe`.

| code | meaning |
|---|---|
| `INVALID_ARGS` | bad key/button name or number; `details.valid` lists the names |
| `UNKNOWN_DEVICE` | no such id in this session; `details.devices` lists them |
| `UNKNOWN_VM` | no such VM in this session; `details.vms` lists them |
| `WRONG_KIND` | the action doesn't apply to that device (e.g. `stick` on a keyboard) |
| `BACKEND_UNAVAILABLE` | the backend exists but isn't set up; follow `fix` |
| `UNSUPPORTED` | nothing on this OS can do that yet |
| `DEVICE_GONE` | the OS detached the device; `get`/`list`, then plug a new one |
| `DISRUPTIVE` | the command would make this computer act on itself: a battery on battery power at or under the OS's critical level makes it sleep, hibernate or shut down; `details.policy` has the level, the action and where it is set. Use a VM, or pass the flag `fix` names only if the user agreed to this computer going down |
| `INSTALL_FAILED` | a package manager command `install` or `uninstall` ran failed; `details.results` has each command and its output's last lines; `retry` is unsafe, since part may have run: check `install` or `uninstall` (no names) first |
| `TIMEOUT` | `expect` saw no match in time (nothing consumed; `details.unread` shows what came), `approve` found no request waiting, `screenshot` found no mode set or no settled screen, or `wait --until` never saw its value (`details.value`: the last) |

## Notes

- Sessions: `--session <name>` (or `AGENT_HARDWARE_SESSION`) keeps separate device sets,
  each with its own daemon. Stopping a session unplugs its devices.
- A keyboard sends keys, not characters: the OS turns them into text through its keyboard
  layout. `type` reads that layout from this computer (Windows: the foreground window's;
  Linux: the system XKB setting, not a desktop's per-user one) and reports it as `layout`
  with `layout_source: host`; `--layout` (us, gb, de, fr, es, it, tr) overrides it, as for
  a keyboard plugged into a VM, which types as `us` otherwise. A host layout with no table
  here (a variant such as US-International, or Dvorak) fails with `UNSUPPORTED`
  (`details.host_layout`) rather than type garbled text; with `--layout` it types anyway.
  Each layout types what its keys give with Shift and AltGr (the right Alt), and accented
  letters through its dead keys (`é` on `de` is the acute dead key, then `e`).
  A character the layout cannot type is rejected before anything is typed (`INVALID_ARGS`,
  `details.index`). `press` names keys by their US position whatever the layout (`press kbd1
  y` is the key German keyboards label Z).
  `iso102` is the extra key beside the left Shift on ISO keyboards (`<>` on most
  European ones). `f13` to `f24` are on no ordinary keyboard, so pressing one disturbs no
  app: the key to test with, and what macro pads and global shortcuts often bind. macOS
  sends `f13` to `f15` as the Print Screen, Scroll Lock and Pause keys (a Mac keyboard's
  F13 to F15) and has no `f21` to `f24` (`UNSUPPORTED`). A `press` or `hold` that fails part
  way releases the keys it pressed.
- A camera streams continuously at its own frame rate whenever an app has it open;
  `get cam1` shows `observed.streaming` and `frames_sent`. Feeding files needs `ffmpeg`;
  patterns don't.
- A microphone plays to whatever is recording: a clip starts when an app reads the mic and
  waits while nothing does, so feed it before or after the app starts listening. To know when
  a clip has been heard, poll `get mic1` until `observed.clip.done` is true (`played_ms` and
  `duration_ms` show progress). `observed.volume_db` and `muted` are the capture volume and
  mute the OS or an app set; the microphone applies them, as hardware would. For speech, make
  a file with any text-to-speech tool and feed it.
- On Windows a USB microphone's sound goes through its endpoint's effects before apps get
  it: Voice Clarity, which Windows 11 puts on a new microphone, silences noise at once and a
  steady tone within half a second, while speech passes. `observed.ms_sent` still climbs, so
  the device looks fine. To test with a tone or noise, plug it `--via cable`, whose endpoint
  has no effects, or feed speech.
- A speaker records only between `record` and `record --stop`, and only what the OS sends
  it: time when nothing plays is not in the recording, so a sound's length is its own. To
  check that an app made a sound, start a recording, trigger it, then stop: `silent: false`
  and `duration_ms` say whether and how long. `get spk1` shows `observed.streaming` (an app
  has the speaker open) and `level_dbfs` (the last 100 ms, `null` when quiet) without
  recording. Most apps play to the OS's *default* output: make the speaker the default
  (`configure spk1 --default`), or pick it in the app, or nothing reaches it. Its `observed.volume_db` and `muted` are the
  OS's volume, applied to what it records, as a speaker's amplifier would.
- `--default` (on `plug` or `configure`) changes this computer's setting, not the device,
  and only for as long as the device is plugged: `unplug`, `stop`, and the next daemon after
  a crash put back what it replaced, and `unplug` reports each role in `data.restored`
  (`restored`, and `to` or `reason`). If the default was changed since (by the user, or by
  another device made the default after), it is left as it is: the user's choice wins.
  `get` shows what is in effect under `host.defaults`, `status` what this OS supports under
  `host_settings` (Linux: one default per direction; Windows: three roles each, all set
  unless `--role` names one). `plug --default` either plugs the device and makes it the
  default or does neither. A USB microphone or speaker is found in the OS's sound system by
  its serial, waiting up to 10 s for it to appear; a sound server that cannot see this
  machine's USB devices (WSLg's) never lists it, so use `--via pulse` there. A device in a
  VM has no default here (`UNSUPPORTED`): the guest sets its own.
- A USB stick is one FAT filesystem labelled `AGENT HW`; `--from` copies the directory, so
  the original is never touched. `files` reads the disk as the host left it, and hosts
  cache writes: a file an app saved shows up once the OS flushes it (seconds on Linux, at
  once with "safely remove" / eject, or `sync`). `observed.ejected` turns true when the OS
  ejects the stick, and `locked` while it has the disk open; `bytes_written` shows any
  write at all. `--image` serves a file in place, so the host's writes change that file; a
  new disk is a temporary file, gone when unplugged, so copy what you need with
  `files --out` first. Unplugging is pulling the stick out, unsafe for a host that is
  still writing, as with hardware.
- A serial port is the device end of the cable: you play the device, the app under test is
  the host. What the app writes waits until `read` or `expect` takes it, each byte once
  (`expect` takes through its match; `data.before` is what came first). What you `send`
  waits in the device until the app reads the port. Script a conversation as expect,
  send, expect, ... `observed.open` is true while a program has the port open (it raised
  DTR), and `observed.line` is the baud rate and framing it set (`115200 8N1`), worth
  checking since bytes flow whatever they are. Text in `read` and `expect` results is
  JSON-escaped (`\r\n`); data that is not UTF-8 also comes as `hex`.
- A security key is a FIDO2 (CTAP 2.0) USB key: browsers and apps use it for passkeys
  (discoverable credentials) and second-factor logins with no setup, as with a key in a
  drawer. It signs with ES256 (P-256), attests itself ("packed" self-attestation, which
  sites accept unless they demand a certified key), and with `--pin` it already has a PIN,
  so a site that asks for user verification gets it once the app or browser asks for that
  PIN. `--presence auto` (the default) touches the key for every request; with `manual`, a
  request waits up to 30 s for `approve` (or `--deny`), so you can check what a site asks
  for, or test what an app does when the user refuses or never touches. `get key1` shows
  `observed.waiting_for_touch` (the site and account a request is for), `credentials`
  (site, user, discoverable, `sign_count`), `pin_set` and `pin_retries`, and `recent`
  requests with their outcome (`ok`, `no_credentials`, `pin_required`,
  `operation_denied`, ...). Credentials live only as long as the key: unplugging it, or
  stopping the session, forgets them, so a test that registers and then signs in must keep
  the key plugged in between. It speaks CTAP2 only, not the older U2F (CTAP1); current
  browsers and libfido2 use CTAP2 with any key that offers it.
- A GPS receiver is a USB serial port sending NMEA 0183 (RMC, GGA, GSA, GSV, VTG) once a
  second, as most USB receivers do: gpsd, ModemManager-free Linux location stacks and
  navigation apps read it; on Windows, apps that read a COM port. It has no fix until
  `position` gives one. A route is travelled in order at `--speed` (default 1.4 m/s, a
  walk), the heading following each leg; `observed.arrived` turns true at its last point,
  where the receiver stays. `get gps1` shows `observed.position` (rounded as a receiver
  reports it), `open` (a program has the port) and `epochs` sent. A program that does not
  read the port misses nothing it needs: each second's sentences replace the last unread
  ones. `--hdop` 5 and above, or fewer than 4 satellites, is a fix apps should distrust.
- Sensors are one HID sensor hub (the kind laptops and tablets have): accelerometer,
  gyroscope, compass and ambient light, plus a device orientation the hub works out from the
  accelerometer and compass, so `magnet` turns the heading apps see (WinRT's Compass reads
  that, not the compass). Windows and Linux (`hid-sensor-hub`, then IIO and
  iio-sensor-proxy) read it for screen rotation, auto-brightness and motion. WinRT's
  Magnetometer class finds no USB sensor. Values hold
  until changed. The accelerometer measures the push against gravity, so a device lying
  flat reads z = -9.8 m/s² (`flat`); the poses set it for each orientation, which the OS
  turns into screen rotation. The host chooses how often a sensor reports, or turns it off:
  `get sensors1` shows each sensor's `reporting`, `power` and `interval_ms`, as the OS set
  them, and `polls` (reads on request). A sensor the OS has not turned on reports nothing.
- A battery shows to the OS as a UPS (USB HID Power Device), the one battery a USB device
  can be: Windows shows it as the system battery, Linux's UPower (after `setup`, which tags
  it) and NUT as a UPS. `battery` sets the charge and `--plugged`/`--unplugged`; charging
  follows (plugged and not full) unless `--charging`, and minutes left follow the charge
  unless `--minutes`. `get bat1` shows `observed.status` (charging, discharging,
  ac-present, below-limit, shutdown-imminent, ...) and the `warning_level` and `low_level`
  the OS set; under the low level the battery says it is below its limit, which is
  what makes an OS warn, hibernate or shut down: try that in a VM, not on this computer.
  On this computer `battery` refuses a state at which its OS would act (on battery at or
  under the power plan's critical level on Windows, UPower's on Linux) with `DISRUPTIVE`;
  `--allow-critical` goes ahead, and only the user can say this computer may go down.
- A smart card reader holds a PIV card (NIST SP 800-73): one key in its authentication
  slot (9A), P-256 unless `--algorithm rsa2048`, with a self-signed certificate for
  `CN=agent-hardware`, or your own with `--cert` and `--key` (PEM or DER; the key P-256
  or RSA-2048, which brings its own algorithm). OpenSC, browsers' client certificates, SSH
  (PKCS#11) and smart card logins on Linux take either. On Windows use `rsa2048`: the
  built-in PIV minidriver reads only RSA keys from a PIV certificate, so with a P-256 card
  CNG, certutil and Windows logins find no key ("Missing stored keyset"). An RSA card
  signs (PKCS #1 v1.5 and PSS) and decrypts through the Smart Card Key Storage Provider;
  `observed.certificate.algorithm` says which key the card holds.
  The PIN is 123456 unless `--pin` (6 to 8 digits); three wrong tries block it, as on a
  real card, until it is plugged again. The reader is CCID: Linux needs `pcscd` with
  `libccid` (`sudo apt install pcscd libccid opensc`), and then `sudo agent-hardware setup`
  (again after a libccid upgrade): libccid drives only readers on its list, and setup adds
  this one. Without that, pcscd shows no reader and `observed.messages` stays 0. A reader
  plugged with its own `--vendor-id`/`--product-id` is not on the list. pcscd also serves
  only users logged in at the machine: from WSL, SSH or a container it refuses everyone
  but root ("not authorized for action: access_pcsc" in its log) unless the user runs
  `sudo agent-hardware setup --pcsc`, which lets the agent-hardware group in from any
  session, for every reader on the machine, real ones included. Setup without `--pcsc`
  takes that away again. `card remove` and `card insert` pull
  and push the card, forgetting a verified PIN. `get card1` shows `observed.inserted`,
  `powered` (a program is using it), `pin` (`verified`, `tries_left`, `blocked`),
  `certificate` (subject, SHA-256, PEM), `signatures` made and `recent` commands.
- A display is a USB monitor (the Generic USB Display protocol): Linux's `gud` driver makes it
  a DRM output like any monitor's (`HDMI-A-n`), so the console, a compositor (GNOME, KDE,
  sway, weston) or any DRM program draws on it, and its picture is exactly what the OS sent,
  not a capture. It offers its native mode (preferred) and the standard smaller sizes that
  fit, with an EDID naming it `agent-hw` at 96 dpi; the OS picks the mode. `screenshot`
  waits up to `--timeout-ms` (10000) for the OS to set a mode, then saves an RGB PNG at the
  mode's size; `--settle-ms` also waits until the OS has sent nothing for that long, so a
  window still opening is not caught halfway. A blinking cursor or a clock never settles:
  the `TIMEOUT` says where the last change was, and a `--settle-ms` under its period (200
  ms for the Linux console's cursor) works. `get display1` shows `observed.mode` (what the
  OS drives, `null` before it takes the display into use or after it lets go), `on` (not
  blanked), `updates` and `bytes` received, `ms_since_update`, `last_update_rect`
  (x, y, width, height) and `modesets`. A new display starts black. `record display1`
  films it until `record display1 --stop`, which reports `duration_ms`, `frames`, `updates`
  (how often the OS changed the screen; `still: true` if never), `blank_ms` (no mode or
  turned off) and with `--out` saves a video, in the format the extension names. The video
  runs in real time and is always at the native size: a smaller mode is scaled to fit with
  black bars, as a monitor shows it, so a mode change mid-recording stays in one file.
  Recording needs `ffmpeg`; a wrong `--out` fails and leaves the recording running.
  In a guest with no other
  screen, a compositor runs on it as on any monitor, e.g. weston: `apt-get install weston
  seatd`, then `seatd -g root` and `XDG_RUNTIME_DIR=/run/w LIBSEAT_BACKEND=seatd weston
  --backend=drm` (both detached, as `vm exec` needs); keyboards and mice plugged into the
  same guest drive its windows.
- Where a display sits, its mode and whether it is primary are this computer's settings, not
  the device's. On macOS, `--mode WxH[@Hz]`, `--position right-of|left-of|above|below:<device
  id|primary|display id>` or `x,y` (points), `--scale 2` (HiDPI: the same pixels at half the
  points, so `--mode 1920x1080 --scale 2` looks like 960x540; `observed.points` and `scale`
  show it) and `--primary` on `plug display` or `configure` set them; `--rotate` other than 0 is
  UNSUPPORTED there, a mode the display does not offer is INVALID_ARGS listing those it does
  (`get` shows them under `os.modes`), and an overlap with another display is INVALID_ARGS.
  Moving the user's displays (making ours primary) is undone on unplug, after a crash by the
  next daemon, unless they were arranged since. `host displays` lists them all. On Windows
  (`displayconfig`) the same flags work in pixels, with `--rotate`; `--scale` is UNSUPPORTED,
  and ids are `<adapter luid>-<target id>`. On Linux `status` names the compositor family under
  `host_settings.displays.via`: `randr` (X11: no `--scale`), `mutter`, `kwin`, or
  `wlr-output-management` (sway, Hyprland, niri: no `--primary`, nor `right-of:primary`);
  ids are connector names (`HDMI-A-1`), and WSLg (Weston) is unavailable; `--compositor`
  `x11|mutter|kwin|wlr` overrides a wrong guess for the rest of the daemon's life. Placing a display
  left of or above the others on X11, GNOME and KDE moves them all, as their desktop starts at
  0,0. A display in a VM is the guest's, so in a guest lay several displays out with the desktop's own tool from `vm exec`. GNOME (mutter): `org.gnome.Mutter.DisplayConfig` over D-Bus
  (`GetCurrentState`, then `ApplyMonitorsConfig` with each monitor's x, y, scale, rotation
  and primary flag); KDE: `kscreen-doctor output.HDMI-A-2.position.1920,0`; sway:
  `swaymsg output HDMI-A-2 pos 1920 0 transform 90`; X11: `xrandr --output HDMI-2 --pos
  1920x0 --rotate left`. Each display's EDID serial ends in its id (`…-display2`), which is
  how desktops tell identical monitors apart and remember their places. Each display is a
  DRM device of its own, so a guest without a GPU limits the choice: mutter drives several
  (copying frames to the others with the CPU; it needs a logind session, e.g. autologin on
  tty1); weston drives several with `--additional-devices=card1` but always side by side;
  sway (wlroots 0.17) and Xorg drive only one there. Which screen a touchscreen maps to is
  the OS's choice. On Windows a display comes `--via idd`, a
  monitor Windows arranges in Settings > Display like any other.
- A VM is a QEMU guest the session owns: `vm start` boots a disk image (cloud images work
  as they are) and returns at once; `vm wait` blocks until the guest agent answers. The
  image is not changed unless `--persist`: the guest writes to a throwaway overlay. By
  default the guest also gets a cloud-init seed that creates an `agent` user and installs
  `qemu-guest-agent` and `usbutils` on first boot (needs the guest to reach the network);
  `--user-data` replaces it, `--no-seed` drops it. `vm exec` runs as root in the guest and
  needs `qemu-guest-agent` there. It returns when the program's output ends, so a program
  left running in the background must let go of it, or `vm exec` waits until its timeout:
  `setsid -f prog </dev/null >/tmp/prog.log 2>&1`. A `warning` in `vm start` means no KVM: the guest is
  emulated and much slower. Ubuntu's *minimal* images lack most USB class drivers
  (`cdc_acm`, `uvcvideo`, `snd-usb-audio`): `vm exec <vm> -- sh -c 'apt-get install -y
  linux-modules-extra-$(uname -r)'`, or use the standard image. A speaker in a VM records
  about 120 ms of silence after each sound ends (the guest's queued audio), so allow for it
  in `duration_ms`. VMs and their devices go when the session stops.
- A serial port's `signal` sets the modem status lines the device reports, as a modem
  would: `dcd` (carrier), `dsr`, `ri` (ring), each `=on`/`off` (bare means on); lines not
  named keep their level, and `state` shows them. `break`, `framing`, `parity` and `overrun`
  report one line event each (the app's driver counts them; a break also reads as a 0 byte).
  The app sees them only while it has the port open. Dropping `dcd` hangs up an app that
  did not set CLOCAL, as a lost carrier does.
- Touchscreens and pens are absolute: a point is `x,y` in 0..1 across the whole screen
  (0,0 top left, 1,1 bottom right), so it lands at the same place whatever the resolution.
  An OS maps them onto its main display; with several displays, which one is the OS's
  choice. `state.contacts` shows the fingers down; `state` of a pen shows `at`, `touching`,
  `pressure`, `tilt`. Gestures send a frame every 8 ms, end with their fingers up, and use
  fingers not already down, so a finger held with `touch` stays put (a two-finger gesture
  around a held finger, for one). Pressure is 0..1 (default 0.5) and only while touching;
  tilt is degrees, -90..90, +x right and +y toward the user. Options left out of `pen`
  keep their value. `get touch1` shows `observed.input_mode`: `multi-touch` once the OS's
  driver has switched the screen into it.
- A mouse moves relatively, like a real one: `move <id> dx dy` in counts, which the OS's
  pointer speed scales. `plug mouse --absolute` is a mouse that reports where it is instead
  (a USB tablet, as QEMU and VMs use): `move <id> --to x,y` in 0..1 of the main display, as
  a touchscreen's points, and then `click`, `hold` and `scroll` act there. It refuses dx dy,
  a relative mouse refuses `--to`, and an absolute mouse refuses clicks until its first
  `--to` (it has no position before). `state.at` is where it is. Apps that lock the pointer
  (games, a browser's pointer lock) read relative motion, which an absolute mouse doesn't
  give; for a click on a UI element by name, agent-desktop.
