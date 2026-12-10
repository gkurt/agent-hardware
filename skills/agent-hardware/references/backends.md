# Backends

`--via <backend>` on `plug` picks how a device is made; without it, the best one available.
`status` lists each backend, whether it works here, and the `fix` when it doesn't.

## Every OS

- **`usb`** (the default where available): an emulated USB device on a virtual host
  controller. The OS enumerates it and binds its own driver, so apps can't tell it from
  hardware. Linux: the kernel's vhci-hcd. Windows: usbip-win2, installed by an administrator.
  - Linux: `os.missing_module` names a kernel module the device needs and this kernel lacks
    (xpad for `--xinput`), so nothing binds it.
  - Windows: `os.instance_id` is the PnP instance id, `os.pnp` the device tree with each
    node's driver, `os.com_ports` a serial port's or GPS receiver's `COMx`, `os.disks` a
    stick's `\\.\PhysicalDriveN` and drive letters. Windows has no driver for USB displays:
    `plug display --via usb` warns and nothing draws on it; use `--via idd`.
- **`vm`**: the same USB device in a QEMU guest's USB controller, with `--vm <name>`; the
  guest's own drivers bind it. Verified with Linux guests; Windows guests are untested. On
  Windows hosts QEMU uses WHPX when the Windows Hypervisor Platform is on (`--accel whpx`),
  and is emulated otherwise, with a `warning`; untested there.

## Linux

- **`pty`**: a serial port or GPS receiver (NMEA each second) as a pseudo-terminal,
  `/dev/pts/N` in `os.tty_nodes`, as socat makes. No setup or kernel module, so it works in
  containers. No modem lines (`signal` fails `UNSUPPORTED`), and the kernel forces 8N1, so
  `observed.line` shows `8N1` whatever the app set. `open` and the baud rate are reported as
  over USB.
- **`pulse`**: a microphone or speaker in PipeWire (with pipewire-pulse) or PulseAudio,
  through `pactl`, `pacat` and `parec` (pulseaudio-utils). No setup, no sound card. Apps see
  "agent-hardware Microphone" among inputs (its null sink, "... (feed)", also among outputs)
  or "agent-hardware Speaker" among outputs; `os.pulse_source` / `os.pulse_sink` name it for
  `parec --device` or `paplay --device`. Works where `usb` can't (no vhci-hcd) and under
  WSLg, whose sound server is PulseAudio.
- **`uinput`**: a kernel input device; lighter, but it reports itself as virtual. Input
  devices only.
  - A touchscreen comes `--via uinput` by default where the kernel has no `hid-multitouch`
    (WSL's, for one): over USB it would be read as a single pointer, and `plug --via usb`
    warns.
  - Without `hid-sensor-hub` (WSL's kernel), sensors get only a raw HID node and `plug`
    warns: plug them `--vm` into a guest with IIO sensor drivers.
  - A display needs `gud` (Linux 5.13+, Ubuntu's `linux-modules-extra`). WSL's kernel has
    none, so a display enumerates but nothing draws on it, and `plug` warns: plug it `--vm`.

## Windows

- **`sendinput`**: a keyboard or mouse as input injected with `SendInput`. No driver, no
  administrator: what `plug keyboard` and `plug mouse` fall back to without usbip-win2 (or
  when neither elevation nor the broker can attach). It is not a device, and `plug` warns:
  Windows marks the input injected (Raw Input shows no device behind it), elevated apps'
  windows ignore it unless agent-hardware runs elevated, and several plugged keyboards or
  mice are one stream (one's held Shift is all of theirs). `type` uses the foreground
  window's layout, AltGr included. Unavailable while the session is locked or the secure
  desktop is up (`PERMISSION_DENIED`). `observed.injected` counts inputs; a keyboard's
  `observed.leds` are the system's lock states, a mouse's `observed.cursor` the pointer
  (physical pixels).
- **`pointer`** (Windows 10 1809+): a touchscreen or pen as a synthetic pointer device, the
  driver-free fallback for those kinds. Ten fingers; pen pressure, tilt, hover, barrel button
  and eraser; mapped onto the primary display, with `sendinput`'s warning and limits.
  `observed.screen` is that display in physical pixels.
- **`com0com`**: a serial port or GPS receiver as one end of a com0com null-modem pair; apps
  open the other end, named in `os.com_ports`. Bytes, breaks and the app's DTR and RTS
  (`observed.dtr`, `observed.rts`) cross; the app's baud rate and framing don't, and
  framing, parity and overrun errors are refused (`UNSUPPORTED`). On a pair com0com's
  installer made, `dcd` and `dsr` move together, `ri` stays off and `observed.open` is null;
  a pair `setup` made gives each line its own wire and reports `open`.
- **`dshow`**: a camera as a DirectShow source registered for you alone: no driver, no
  administrator. Apps that list DirectShow cameras (browsers, Zoom, Teams, OBS, ffmpeg
  `-f dshow`) see it; the Camera app and other Media Foundation-only apps don't (use `mf`).
  An app already running may need a restart to see it. One size and rate, as YUY2, RGB32 and
  RGB24. `observed.streaming`, `observed.viewers` (each app's pid and format) and
  `observed.frames_delivered` show who watches; `os.clsid` and `os.friendly_name` identify it.
  On Windows on Arm it loads only into Arm64 apps.
- **`mf`** (Windows 11): a Media Foundation virtual camera every app sees, the Camera app
  included. Needs a one-time elevated registration, which `setup` does and `status` names;
  the daemon then needs no administrator. Listed as "<name> Windows Virtual Camera", NV12 and
  YUY2 at the plugged size and rate. Windows asks the user under Settings > Privacy > Camera
  (a refusal is `PERMISSION_DENIED`). `observed.streaming`, `format` and `frames_delivered`
  show an app using it. Eight at most.
- **`cable`**: a microphone or speaker on a virtual audio cable you installed (VB-CABLE, its
  A–D siblings, Virtual Audio Cable). Apps pick the endpoint in `os.select`: a microphone's
  is the cable's recording half ("CABLE Output"), a speaker's its playback half ("CABLE
  Input"). A clip plays only while an app records; a recording holds only what apps played
  (a few tens of ms short where the cable resynchronizes). One device per cable; with every
  cable in use, `plug` fails `BACKEND_UNAVAILABLE`. Volume, mute and the default devices are
  left to Windows. Its endpoint has no effects, unlike a USB microphone's (see devices.md).
- **`idd`**: a display as a monitor on agent-hardware's Indirect Display driver, which
  `setup` installs (test signing stays off). Plugging needs an elevated daemon or the broker.
  `os.display` gives its `\\.\DISPLAYn`, position and size; `screenshot`, `record` and
  `observed` work as for a USB display, and the pointer is drawn into its picture.

## macOS

- **`pty`**: the only serial and GPS backend, as on Linux, but `observed.line` shows what
  the app set. `signal` fails `UNSUPPORTED`.
- **`diskimage`**: a USB stick as a raw disk image attached as a removable disk, which Finder
  mounts. `os.block_nodes` (`/dev/diskN`), `os.mount_points` and `os.image` say where;
  `observed` has `mounted`, `ejected` and bytes read and written. `unplug` detaches it,
  forcibly if an app holds it; the next daemon detaches a dead one's images.
- **`cgvirtual`**: a display as a CoreGraphics virtual display, placed right of the others
  and never made main unless asked. `os.display_id` and `os.bounds` say where; `screenshot`,
  `record` and `observed` (mode, `on`, `main`, `mirrors`, updates) work as for a USB display
  and need the Screen Recording permission for the terminal or app running agent-hardware
  (`status` warns).
- **`cgevent`**: a keyboard or mouse as events posted into the system's event stream. Needs
  the Accessibility permission (`status` says where). Not a device: `plug` warns that apps
  reading devices directly see nothing, Chrome's raw pointer lock (`unadjustedMovement`)
  included. `type` follows the host's input source for US and Apple's `-PC` layouts, and
  refuses others without `--layout`. `observed.posted` counts events; a mouse's
  `observed.cursor` is the pointer.
- **`hal`**: a microphone or speaker from agent-hardware's audio plug-in, which `sudo
  agent-hardware setup` installs (restarting coreaudiod, a moment's silence). Apps list it by
  the plugged name; `os.uid` is its CoreAudio UID, the endpoint id for `host audio` and
  `--default`. A clip plays only while an app records (`observed.ms_starved` counts what the
  reader got nothing for); a recording holds only what apps played. A killed daemon's devices
  go within five seconds. After coreaudiod restarts, the daemon adds them again
  (`observed.readded`), still the defaults they were.
- **`iohid`**: keyboards, mice, gamepads, touchscreens, pens, security keys, sensors and
  batteries as HID devices, with the same reports as over USB (`--xinput` is refused). Only
  from an `AgentHardware.app` (`packaging/macos/build-app.sh`) signed with a profile granting
  `com.apple.developer.hid.virtual.device`, which Apple gives development builds only, so
  released apps lack it: `status` says why, keyboards and mice go through `cgevent`, and the
  other kinds fail `BACKEND_UNAVAILABLE`. `observed.reports_sent` counts reports IOKit took.
  - macOS has no touchscreen support and no sensor API: a touchscreen or sensor hub reaches
    only apps that read HID.
  - A battery is a UPS to macOS (`pmset -g ps`), which Chrome's Battery Status API ignores.
    Unplugged, it becomes the power source: macOS alerts that it runs on UPS power and applies
    its UPS settings (often sleep after a minute idle; `pmset -g ups`).
  - A pen points, hovers and draws on the main display, but apps read pressure and tilt as 0.
- **`cmio`**: a camera of agent-hardware's camera extension, listed as "agent-hardware Camera
  1" or "2" (`os.name`; `--name` can't rename it). Only once the extension is active: an
  `AgentHardware.app` signed with a profile granting System Extensions, its `sudo ... setup`
  run (which copies it to /Applications), and the extension allowed in System Settings;
  `status` says what is missing. Apps pick 640x480, 1280x720 or 1920x1080 at 30 fps and
  frames are fitted (`observed.format`, `observed.viewers`). Two at once; a third is
  `BACKEND_UNAVAILABLE`.
- **`ifd`**: a smart card in one of two readers ("agent-hardware Reader 1" and 2) of
  agent-hardware's reader driver, which `sudo agent-hardware setup` installs and lists in
  /etc/reader.conf; the readers stay, empty, while nothing is plugged. The same PIV card as
  over USB: macOS makes a token of it (`security list-smartcards`, an identity in the
  keychain), so apps sign with it as with a YubiKey, macOS asking for the PIN. `card
  insert|remove` work; an exiting daemon takes its cards out. A third card is
  `BACKEND_UNAVAILABLE`.

## Preparing a machine

These four change the machine: run them only when the user asks. `--print` on any shows what
it would do, changing nothing.

- **`install`** lists what backends and commands use (ffmpeg, QEMU, usbip-win2, pcscd, ...),
  whether each is installed, and how. `install <name>...` (or `all`) installs them with the
  OS's package manager: apt-get, dnf or pacman as root on Linux, winget on Windows (an
  installer may raise UAC), Homebrew on macOS (as you, never sudo).
  - com0com has no package: `install com0com`, elevated, downloads its signed build and runs
    it only if the zip and installer match SHA-256 hashes pinned in agent-hardware
    (`details.results[].stages`).
  - VB-CABLE's licence leaves installing it to the user: it is listed in `details.by_hand`,
    and the command fails `UNSUPPORTED`.
  - A failing package manager gives `INSTALL_FAILED`, its output's last lines in
    `details.results`.
  - Afterwards open a new shell (for PATH) and run `stop`, so the daemon sees the new tools.
- **`setup`** (Linux and macOS: `sudo`; Windows: elevated) makes agent-hardware's own
  machine-wide changes. Linux: `usb` and `uinput` need it once (`pty` and `pulse` don't).
  macOS: installs the audio plug-in and reader driver, and activates the camera extension
  from an `AgentHardware.app`. Windows `steps`: wire a com0com pair for `signal`, register
  the `mf` camera, install the `idd` display driver, and install the `agent-hardware-broker`
  service. Each runs only when due and possible; `skipped` says why not, `fix` what to do.
  Setup never turns test signing on. The broker attaches `usb` devices and creates `idd`
  displays for the user who ran setup, so their daemons need no administrator
  (`platform.broker` in `status`); without it those two need the daemon elevated (`stop`,
  then run from an elevated shell).
- **`uninstall`** lists the packages `install` added: only those missing before, recorded in
  a ledger (`/var/lib/agent-hardware/ledger.json`, `%LOCALAPPDATA%\agent-hardware\ledger.json`,
  `~/Library/Application Support/agent-hardware/ledger.json`). `uninstall <name>...` (or
  `all`) removes them; a name not recorded is refused (`INVALID_ARGS`), being the user's. On
  Linux dpkg, rpm or `pacman -R` refuse to take dependants along (`INSTALL_FAILED`, the
  package stays recorded).
- **`teardown`** (sudo; Windows: elevated) undoes `setup`: on Linux the udev rules, modules
  list, polkit rule, `agent-hardware` group and libccid entry; on Windows the broker, the
  com0com pairs setup added, the `mf` registration, and the display driver with its test
  certificate. Packages and test signing stay. Run `stop` first, so nothing is plugged while
  its backend goes.
