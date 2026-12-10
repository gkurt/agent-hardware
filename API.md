# API

Every device, backend and command, and how to set a machine up. The [README](README.md) has the
short version. The agent guide is
[skills/agent-hardware/SKILL.md](skills/agent-hardware/SKILL.md) (`agent-hardware skills get`),
with its details in [references/](skills/agent-hardware/references); every flag of every
command is in `agent-hardware <command> --help`.

- [Devices](#devices)
- [Commands](#commands)
- [Backends](#backends)
- [Virtual machines](#virtual-machines)
- [Platform status](#platform-status)
- [Install](#install)
- [Setup](#setup)
- [Removing it](#removing-it)
- [Output and errors](#output-and-errors)
- [Sessions, history and scripting](#sessions-history-and-scripting)
- [Agents and MCP](#agents-and-mcp)

## Devices

`plug <kind>` returns the device's id; every other command acts on it.

| Kind | Id | What apps see |
|---|---|---|
| `keyboard` | `kbd1` | a keyboard; `get` shows the LEDs the OS set |
| `mouse` | `mouse1` | a relative mouse, or with `--absolute` a USB tablet that moves to a point |
| `gamepad` | `pad1` | a HID gamepad, or with `--xinput` an Xbox 360 controller; `get` shows rumble |
| `touchscreen` | `touch1` | a ten-finger touchscreen |
| `pen` | `pen1` | a stylus with pressure, tilt, hover, barrel button and eraser |
| `camera` | `cam1` | a webcam playing a pattern, a color, an image or a video |
| `microphone` | `mic1` | a microphone playing a sound file, a tone, noise or silence |
| `speaker` | `spk1` | an output whose sound can be recorded |
| `storage` | `disk1` | a USB stick, blank or holding files or a disk image |
| `serial` | `serial1` | a serial port (`/dev/ttyACM0`, `COM3`) with modem lines |
| `security-key` | `key1` | a FIDO2 key for passkeys and 2FA |
| `gps` | `gps1` | a GPS receiver sending NMEA |
| `sensors` | `sensors1` | an accelerometer, gyroscope, compass, ambient light and orientation sensor |
| `battery` | `bat1` | a battery (a UPS to the OS) |
| `smartcard` | `card1` | a CCID reader with a PIV card in it |
| `display` | `display1` | a monitor the OS extends its desktop onto |

## Commands

```sh
agent-hardware status                       # what works here, and the fix for what doesn't
agent-hardware plug keyboard                # -> kbd1; --via, --id, --name, --vm
agent-hardware type kbd1 "hello"            # through this computer's layout; --stdin for secrets
agent-hardware press kbd1 ctrl+s
agent-hardware hold kbd1 shift              # stays down until release
agent-hardware get kbd1                     # state, OS nodes, and what the OS told it
agent-hardware list
agent-hardware unplug kbd1                  # or --all
agent-hardware stop                         # unplug everything, end the session's daemon
```

Input:

```sh
agent-hardware move mouse1 120 -40          # relative: +x right, +y down
agent-hardware click mouse1 right
agent-hardware scroll mouse1 3              # notches, +down; --dx for horizontal
agent-hardware move mouse2 --to 0.5,0.5     # an --absolute mouse: 0..1 of the main display

agent-hardware press pad1 a
agent-hardware stick pad1 left 0 1          # -1..1, +y up; stays until moved
agent-hardware trigger pad1 rt 0.5

agent-hardware tap touch1 0.5,0.5           # points are x,y in 0..1, 0,0 top left
agent-hardware swipe touch1 0.5,0.8 0.5,0.2 --fingers 2
agent-hardware pinch touch1 0.5,0.5 --from 0.1 --to 0.4   # two fingers, zooming in
agent-hardware touch touch1 down 0.2,0.3    # move, up: one finger at a time

agent-hardware pen pen1 hover 0.3,0.3
agent-hardware pen pen1 down --pressure 0.8 --tilt -10,20
agent-hardware swipe pen1 0.2,0.2 0.8,0.6 --pressure 0.7  # one stroke of a stylus
```

Media:

```sh
agent-hardware feed cam1 ./clip.mp4         # apps see a webcam playing the clip (needs ffmpeg)
agent-hardware feed cam1 bars               # or color:#00ff80, or an image
agent-hardware feed mic1 ./hello.wav        # and hear this through a microphone; --loop
agent-hardware feed mic1 tone:1000          # or noise, silence
agent-hardware record spk1                  # ...an app plays a sound...
agent-hardware record spk1 --stop --out ./played.wav   # length, peak and RMS level, and the WAV
agent-hardware configure spk1 --default     # this computer's default output until unplugged
agent-hardware host audio                   # every input and output the OS lists
```

Feeding a file needs `ffmpeg` on the PATH; the built-in patterns and sounds don't.

Storage, serial and GPS:

```sh
agent-hardware plug storage --from ./fixtures   # a USB stick with these files on it
agent-hardware files disk1 --out ./exported     # what the app left on it

agent-hardware expect serial1 "AT\r"            # wait for the app's command...
agent-hardware send serial1 "OK\r\n"            # ...and answer it, as a modem would
agent-hardware read serial1 --wait-ms 1000
agent-hardware signal serial1 dcd dsr=on ri=off # modem status lines the app sees

agent-hardware position gps1 48.8584,2.2945 48.8606,2.3376 --speed 12   # drive across Paris
agent-hardware position gps1 --lost             # no fix: satellites lost
```

Security, sensors and power:

```sh
agent-hardware plug security-key --presence manual   # each request waits for approve
agent-hardware approve key1                     # touched when the site asks; --deny refuses
agent-hardware plug smartcard                   # a PIV card (PIN 123456); --cert, --key
agent-hardware card card1 remove                # insert puts it back

agent-hardware sensor sensors1 accel landscape-left   # the screen rotates
agent-hardware sensor sensors1 light 5          # lux: a dark room

agent-hardware battery bat1 4 --unplugged       # ...and the low-battery warning shows
```

Displays:

```sh
agent-hardware plug display --size 2560x1440 --position right-of:primary
agent-hardware configure display1 --primary
agent-hardware host displays                    # every display: where, its mode, which are yours
agent-hardware screenshot display1 --out ./screen.png --settle-ms 500
agent-hardware record display1                  # start filming what it shows
agent-hardware record display1 --stop --out ./screen.mp4
```

## Backends

`--via` picks how a device is made; `status` lists the backends that work here, and the fix for
those that don't. Without `--via`, a device gets the most faithful backend available.

### Linux

With `--via usb` (the default when available) the device is an emulated USB device: the kernel
enumerates it on a virtual host controller (vhci-hcd) and binds its own driver (`usbhid`,
`hid-multitouch`, `hid-sensor-hub`, `uvcvideo`, `snd-usb-audio`, `usb-storage`, `cdc_acm`,
`gud`; pcscd for the smart card reader), so nothing above the controller can tell it from
hardware.

Lighter ones need no setup, or less:

| `--via` | Kinds | What it is |
|---|---|---|
| `uinput` | keyboard, mouse, gamepad, touchscreen, pen | a kernel input device, which reports itself as virtual |
| `pty` | serial, gps | a pseudo-terminal, `/dev/pts/N`, as socat makes; no modem lines |
| `pulse` | microphone, speaker | a virtual device in PipeWire or PulseAudio |

`pty` and `pulse` need no setup, so they work in containers and under WSLg.

### Windows

`--via usb` does the same through usbip-win2's virtual host controller, and Windows binds its
in-box class drivers. Lighter ones need nothing signed:

| `--via` | Kinds | What it is |
|---|---|---|
| `sendinput` | keyboard, mouse | input injected with `SendInput`; no device appears |
| `pointer` | touchscreen, pen | a synthetic pointer device (Windows 10 1809+); no device appears |
| `dshow` | camera | a DirectShow camera registered for this user |
| `mf` | camera | a Windows 11 virtual camera every app sees |
| `cable` | microphone, speaker | an endpoint of an installed virtual audio cable such as VB-CABLE |
| `com0com` | serial, gps | one end of a com0com null-modem pair |
| `idd` | display | a monitor on agent-hardware's own Indirect Display driver |

`sendinput` and `pointer` are what keyboards, mice, touchscreens and pens fall back to without
usbip-win2, as Linux falls back to uinput. `plug` warns that Windows marks their input
injected, and that it stops at UIPI and the secure desktop. Apps that read Raw Input still
get it, with no device handle.

A USB microphone's sound passes through its endpoint's effects: Voice Clarity, which Windows
11 puts on a new microphone, silences noise at once and a steady tone within half a second.
Test with a tone or noise `--via cable`, or feed speech.

### macOS

| `--via` | Kinds | What it is |
|---|---|---|
| `cgevent` | keyboard, mouse | input posted into the event stream (Accessibility permission) |
| `iohid` | keyboard, mouse, gamepad, touchscreen, pen, security-key, sensors, battery | HID devices, as over USB; needs a signed `AgentHardware.app` |
| `cmio` | camera | a camera extension; needs a signed `AgentHardware.app` |
| `hal` | microphone, speaker | an Audio Server Plug-in that `setup` installs |
| `ifd` | smartcard | a reader of a reader driver that `setup` installs |
| `diskimage` | storage | a disk image attached as a removable disk |
| `cgvirtual` | display | a CoreGraphics virtual display (Screen Recording permission) |
| `pty` | serial, gps | a pseudo-terminal, `/dev/ttysNNN` |

What each backend reports in `get`, and its limits, are in
[references/backends.md](skills/agent-hardware/references/backends.md).

## Virtual machines

```sh
agent-hardware vm start ./ubuntu.img            # a QEMU guest; --memory 4G --cpus 4 --persist --cdrom x.iso
agent-hardware vm wait vm1                      # until its guest agent answers
agent-hardware plug gamepad --vm vm1            # ...with a gamepad in it
agent-hardware plug display --vm vm1 --size 2560x1440   # ...and a second monitor
agent-hardware screenshot display1 --out ./screen.png   # what the guest shows on it
agent-hardware vm exec vm1 -- lsusb             # exit_code, stdout, stderr
agent-hardware vm screenshot vm1 --out ./console.png
agent-hardware vm stop vm1                      # power off now; its devices are unplugged
```

With `--vm <name>` the same USB device goes into the guest through QEMU's USB redirection, and
the guest's own drivers bind it. A VM is also where a device that would act on this computer
belongs: a critical battery makes the guest hibernate, not the host. Verified with Linux guests;
Windows guests should work the same way but are untested. QEMU guests on Windows hosts run under
WHPX, untested.

In a browser, the website's [unkernel page](https://gkurt.com/agent-hardware/unkernel) boots
Linux compiled to WebAssembly in the tab and plugs the same USB devices into it; its guest has an
`agent-hardware` command for a subset of these commands.

## Platform status

**Linux** (including WSL2): keyboard, mouse (relative, or absolute with `--absolute`), gamepad
(HID, or XInput with `--xinput`), touchscreen, pen, webcam, microphone, speaker, USB storage,
serial port, security key, GPS receiver, sensors, battery and smart card reader, on the host or
in QEMU guests; displays where the kernel has `gud` (in QEMU guests from WSL, whose kernel lacks
it).

**Windows 11**: the same devices, with the backends above, checked with
[agent-hardware-probe](crates/agent-hardware-probe/README.md) in Chrome or a native app (the
DirectShow camera with ffmpeg); QEMU guests there are untested.

**macOS**: keyboards and mice (posted input), serial ports and GPS receivers (pseudo-terminals),
USB sticks (disk images), monitors (CoreGraphics virtual displays), microphones and speakers (an
Audio Server Plug-in), and smart cards (a reader driver). Gamepads, touchscreens, pens, security
keys, sensors and batteries (and keyboards and mice that are devices), and cameras, need an
`AgentHardware.app` signed with a provisioning profile that grants the HID and System Extension
entitlements. A development profile grants both but runs only on the Macs it lists; the
notarized Developer ID build that releases ship runs on any Mac and has the cameras, but not the
HID devices, until Apple grants HID Virtual Device for distribution.

## Install

```sh
npm install -g agent-hardware --allow-scripts=agent-hardware
agent-hardware status
```

Bun, pnpm and Yarn install the same package. It carries the CLI for Linux (x86_64 and arm64),
Windows (x86_64 and arm64) and Macs, where it is the notarized `AgentHardware.app`, universal for
Apple silicon and Intel. The Linux builds are static (musl), so they run on any distribution,
Alpine and old glibc ones included. Its install
script links the native executable in place of the Node launcher, so calls skip Node; without it
(npm blocks install scripts unless allowed, Bun unless trusted) the launcher runs it, about
30 ms slower.

On another OS or CPU the package still installs, so a project that lists it installs
everywhere, and `agent-hardware` says there is no build for it and exits 1; build from source
there.

On Windows on Arm the camera DLLs are Arm64, and Windows loads a DLL only into a process of its
own architecture: the `dshow` camera, which loads into each app, appears in Arm64 apps and not in
x64 ones running under emulation, while the `mf` camera, served by the Frame Server, should
appear in both (untested on Arm hardware). The third-party drivers other backends use need Arm64
builds of their own; com0com publishes none, so `com0com` is not available there.

[Releases](https://github.com/gkurt/agent-hardware/releases) carry the same builds as archives,
with `checksums.txt` and build provenance (`gh attestation verify <file> --repo
gkurt/agent-hardware`); keep the Windows camera DLLs beside the `.exe`. Building from source is
in [CONTRIBUTING.md](CONTRIBUTING.md#build-from-source).

## Setup

`install` and `setup` change the machine, so both take `--print` to show what they would do
first.

```sh
agent-hardware install                     # what backends need, whether it's installed, and how
sudo agent-hardware install ffmpeg qemu    # with the OS's package manager (Windows: winget, no sudo)
sudo agent-hardware setup --print          # agent-hardware's own machine-wide steps
sudo agent-hardware setup                  # Windows: from an elevated PowerShell
```

### Linux

`setup` creates an `agent-hardware` group with access to `/dev/uinput` and the USB/IP virtual
host controller (and to agent-hardware's own devices' nodes, so their input and disks can be
checked), adds you to it, loads the `uinput` and `vhci-hcd` modules now and at boot, and, where
pcscd's libccid is installed, adds the smart card reader to its list of readers (libccid drives
only the readers it lists). Rerun it after upgrading. pcscd serves only users logged in at the
machine; for smart cards from WSL or SSH, `setup --pcsc` adds a polkit rule letting the group
use every reader from any session (setup without it removes the rule). Open a new shell
afterwards (on WSL: `wsl --terminate <distro>` from Windows).

### Windows

```powershell
agent-hardware status          # each backend, and the fix for those that don't work yet
agent-hardware install usbip-win2 ffmpeg qemu   # with winget
agent-hardware setup --print   # the steps, and the script
agent-hardware setup           # from an elevated PowerShell
```

`install` uses winget for what has a package (usbip-win2, ffmpeg, QEMU, and dism for the Windows
Hypervisor Platform). com0com has no package: `install com0com`, elevated, downloads the signed
3.0.0.0 build from its SourceForge project, checks the zip and its installer against SHA-256
hashes pinned in agent-hardware, and runs the installer silently. VB-CABLE's licence does not
let another program install it, so `install` names its site instead.

`setup` wires a com0com pair for agent-hardware, registers the `mf` camera's source DLL, and
installs the display driver once it is built. The display driver is user-mode, so it loads
without test signing; `setup` trusts its test certificate. Once usbip-win2 or the display driver
is there, `setup` also installs the `agent-hardware-broker` service, which attaches USB devices
and creates displays for you, so agent-hardware itself never needs to run elevated. Rerun
`setup` after upgrading, so the service runs the new build.

### macOS

`sudo agent-hardware setup` copies `AgentHardware.app` to /Applications, activates its camera
extension, and installs the audio plug-in and the smart card reader driver. Installing the
audio plug-in restarts coreaudiod, which interrupts sound for a moment.

## Removing it

```sh
agent-hardware stop                        # unplug everything first
sudo agent-hardware teardown               # undo setup (Windows: elevated); --print to review
sudo agent-hardware uninstall all          # remove the packages install added (Windows: no sudo)
```

`install` records only packages that were missing before it ran, so `uninstall` never removes
one you already had; `uninstall` alone lists them. `teardown` removes what `setup` made (the
group, rules and libccid entry; on Windows the broker service, the com0com pair, the camera
registration and the display driver) and leaves test signing as it is.

## Output and errors

Every command prints one JSON envelope:

```json
{ "version": "0.2.0", "ok": true, "command": "plug", "data": { "id": "pad1", "kind": "gamepad", "via": "usb" } }
```

```json
{
  "version": "0.2.0",
  "ok": false,
  "command": "plug",
  "error": {
    "code": "BACKEND_UNAVAILABLE",
    "message": "...",
    "disposition": { "retry": "safe" },
    "fix": "sudo agent-hardware setup"
  }
}
```

Branch on `error.code`, and retry only when `error.disposition.retry` is `safe`. A
`BACKEND_UNAVAILABLE` carries the `fix`. Every code is in
[SKILL.md](skills/agent-hardware/SKILL.md#output-and-errors).

## Sessions, history and scripting

Devices stay plugged in between commands: each session has a daemon that holds them until you
unplug them or `stop`. `--session <name>` (or `AGENT_HARDWARE_SESSION`) keeps separate device
sets, each with its own daemon.

```sh
agent-hardware timeline                    # what the OS and you did, in order: {seq, ms, device, by, ...}
agent-hardware timeline kbd1 --since 42    # one device, after an earlier reply's next
agent-hardware wait kbd1 --until observed.leds.caps_lock=true   # until get shows it
agent-hardware batch '[["press","kbd1","ctrl+l"],["type","kbd1","example.com"],["press","kbd1","enter"]]'
```

`get <id>` shows what a device sent and what the OS told it: the LEDs it set, the line settings
an app opened a serial port with, the mode of a display, whether a camera is streaming.
`timeline` shows each change to that over time, beside each command you gave. Neither can show
what the app did with the input: observe that with agent-desktop, agent-browser or a
screenshot.

## Agents and MCP

The binary carries the guide that matches its version:

```sh
agent-hardware skills get                  # the loop, the commands, backends and errors
agent-hardware skills get devices          # a reference: devices, backends or commands
```

`agent-hardware mcp` serves every command as an MCP tool over stdio. A tool takes the command's
arguments by name (`hold_ms`, not `--hold-ms`; `vm start` is `vm_start`) and returns its
envelope, with `isError` when not ok:

```json
{ "mcpServers": { "agent-hardware": { "command": "agent-hardware", "args": ["mcp"] } } }
```

In Claude Code: `claude mcp add agent-hardware -- agent-hardware mcp`.
