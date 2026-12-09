# agent-hardware

Virtual hardware for AI agents. Plug emulated keyboards, mice, gamepads, touchscreens, pens,
webcams, microphones, speakers, USB sticks, serial ports, security keys, GPS receivers, motion
and light sensors, batteries, smart card readers and monitors into a computer,
or into a virtual machine, as devices the OS treats as real hardware, and drive them from the command
line, one JSON envelope per command.

It complements [agent-desktop](https://github.com/vercel-labs/agent-desktop) (native UI
through accessibility trees) and [agent-browser](https://github.com/vercel-labs/agent-browser)
(web pages): use it when software reads real devices, or needs hardware that has no
injection API at all.

```sh
$ agent-hardware plug gamepad
{"version":"0.1.0","ok":true,"command":"plug","data":{"id":"pad1","kind":"gamepad","via":"usb",...}}
$ agent-hardware stick pad1 left 0 1
$ agent-hardware press pad1 a
$ agent-hardware plug camera
$ agent-hardware feed cam1 ./clip.mp4      # apps now see a webcam playing the clip
$ agent-hardware plug microphone
$ agent-hardware feed mic1 ./hello.wav     # and hear this through a microphone
$ agent-hardware plug speaker
$ agent-hardware record spk1               # ...an app plays a sound...
$ agent-hardware record spk1 --stop --out ./played.wav
$ agent-hardware timeline                  # what the OS did to each device, and when
$ agent-hardware plug touchscreen
$ agent-hardware pinch touch1 0.5,0.5 --from 0.1 --to 0.4   # two fingers, zooming in
$ agent-hardware plug pen
$ agent-hardware swipe pen1 0.2,0.2 0.8,0.6 --pressure 0.7  # one stroke of a stylus
$ agent-hardware plug security-key --presence manual   # a FIDO2 key for passkeys
$ agent-hardware approve key1                     # ...touched when the site asks
$ agent-hardware plug gps
$ agent-hardware position gps1 48.8584,2.2945 48.8606,2.3376 --speed 12   # drive across Paris
$ agent-hardware plug sensors
$ agent-hardware sensor sensors1 accel landscape-left   # the screen rotates
$ agent-hardware plug battery
$ agent-hardware battery bat1 4 --unplugged       # ...and the low-battery warning shows
$ agent-hardware plug smartcard                   # a PIV card in a CCID reader
$ agent-hardware plug storage --from ./fixtures   # a USB stick with these files on it
$ agent-hardware files disk1 --out ./exported     # what the app left on it
$ agent-hardware plug serial                      # /dev/ttyACM0 to the app
$ agent-hardware expect serial1 "AT\r"            # wait for the app's command...
$ agent-hardware send serial1 "OK\r\n"            # ...and answer it, as a modem would
$ agent-hardware vm start ./ubuntu.img            # a QEMU guest...
$ agent-hardware plug gamepad --vm vm1            # ...with a gamepad in it
$ agent-hardware plug display --vm vm1 --size 2560x1440   # ...and a second monitor
$ agent-hardware screenshot display1 --out ./screen.png   # what the guest shows on it
$ agent-hardware record display1                  # ...or film it...
$ agent-hardware record display1 --stop --out ./screen.mp4
$ agent-hardware vm exec vm1 -- lsusb
$ agent-hardware unplug pad1
```

With `--via usb` (the default when available) the device is an emulated USB device: the
kernel enumerates it on a virtual host controller and binds its own driver (`usbhid`,
`hid-multitouch`, `hid-sensor-hub`, `uvcvideo`, `snd-usb-audio`, `usb-storage`, `cdc_acm`, `gud`;
pcscd for the smart card reader), so nothing above
the controller can tell it from hardware.
`--via uinput` is the lighter Linux input device; `--via pty` makes a serial port or GPS
receiver a pseudo-terminal, and `--via pulse` a microphone or speaker a virtual device in PipeWire or
PulseAudio, none of which needs setup. With `--vm <name>` the same USB device goes
into a QEMU guest (`vm start`) through QEMU's USB redirection, and the guest's own drivers
bind it. Verified with Linux guests; Windows guests should work the same way but are untested.

On Windows, `--via usb` does the same through usbip-win2's virtual host controller, and
Windows binds its in-box class drivers. Lighter ones need nothing signed: `--via dshow` (a
DirectShow camera registered for this user), `--via mf` (a Windows 11 virtual camera every
app sees), `--via cable` (a microphone or speaker on an installed virtual audio cable such as
VB-CABLE), `--via com0com` (a serial port or GPS receiver on a com0com null-modem pair),
`--via sendinput` (a keyboard or mouse as input injected with `SendInput`) and `--via
pointer` (a touchscreen or pen as a synthetic pointer device, Windows 10 1809+); the last two
are what keyboards, mice, touchscreens and pens fall back to without usbip-win2, as Linux
falls back to uinput, and no device appears for them.
`--via idd` is a monitor on agent-hardware's own Indirect Display driver, which needs test
signing. QEMU guests run under WHPX.

**Status:** early. Linux (including WSL2): keyboard, mouse (relative, or absolute, a USB
tablet, with `--absolute`), gamepad (HID, or an Xbox 360 controller for XInput games with
`--xinput`), touchscreen, pen, webcam, microphone, speaker,
USB storage, serial port, security key, GPS receiver, sensors, battery and smart card
reader, on the host or in QEMU guests; displays where the kernel has `gud` (in QEMU guests
from WSL, whose kernel lacks it). Windows 11: the same devices, with the backends above,
checked with [agent-hardware-probe](crates/agent-hardware-probe/README.md) in Chrome or a
native app (the DirectShow camera with ffmpeg); QEMU guests there are untested. macOS: keyboards and mice (posted input),
serial ports and GPS receivers (pseudo-terminals), USB sticks (disk images), monitors (CoreGraphics virtual displays), microphones and
speakers (an Audio Server Plug-in `sudo agent-hardware setup` installs), and smart cards
(in readers of a reader driver setup installs too). Gamepads, touchscreens, pens, security
keys, sensors and batteries (and keyboards and mice that are devices), and cameras (a
camera extension), need an `AgentHardware.app` signed with a provisioning profile that
grants the HID and System Extension entitlements (`packaging/macos/build-app.sh`). A
development profile grants both but runs only on the Macs it lists; a notarized Developer ID
build (`--notarize`) runs on any Mac and has the cameras, but not the HID devices, until Apple
grants HID Virtual Device for distribution.
See [docs/DESIGN.md](docs/DESIGN.md).

Feeding a camera or microphone a file needs `ffmpeg` on the PATH; the built-in patterns and
sounds don't.

## Install

```sh
npm install -g agent-hardware --allow-scripts=agent-hardware
agent-hardware status
```

Bun, pnpm and Yarn install the same package. It carries the CLI for Linux (x86_64, arm64),
Windows x86_64 and Apple silicon Macs, where it is the notarized `AgentHardware.app`. Its
install script links the native executable in place of the Node launcher, so calls skip Node;
without it (npm blocks install scripts unless allowed, Bun unless trusted) the launcher
runs it, about 30 ms slower. On macOS, `sudo agent-hardware setup` then copies the app to
/Applications and activates its camera extension.

[Releases](https://github.com/gkurt/agent-hardware/releases) carry the same builds as archives,
with `checksums.txt` and build provenance (`gh attestation verify <file> --repo
gkurt/agent-hardware`); keep the Windows camera DLLs beside the `.exe`. How releases are
made is in [docs/RELEASING.md](docs/RELEASING.md).

## Install (from source)

```sh
cargo build --release
install -m 0755 target/release/agent-hardware ~/.local/bin/
sudo ~/.local/bin/agent-hardware setup     # once; review first with: agent-hardware setup --print
sudo ~/.local/bin/agent-hardware install ffmpeg qemu   # optional tools; `install` alone lists them
```

`setup` creates an `agent-hardware` group with access to `/dev/uinput` and the USB/IP
virtual host controller (and to agent-hardware's own devices' nodes, so their input and
disks can be checked), adds you to it, loads the `uinput` and `vhci-hcd` modules now and
at boot, and, where pcscd's libccid is installed, adds the smart card reader to its list of
readers (libccid drives only the readers it lists). Rerun it after upgrading. pcscd serves
only users logged in at the machine; for smart cards from WSL or SSH, `setup --pcsc` adds a
polkit rule letting the group use every reader from any session (setup without it removes
the rule). Open a new shell afterwards (on WSL: `wsl --terminate <distro>` from Windows).

On Windows:

```powershell
cargo build --release
# ship target\release\agent-hardware.exe with target\release\agent_hardware_vcam.dll and
# agent_hardware_mfcam.dll beside it (the camera backends' COM servers)
agent-hardware status          # each backend, and the fix for those that don't work yet
agent-hardware install         # what backends need, whether it's installed, and how
agent-hardware install usbip-win2 ffmpeg qemu   # with winget
agent-hardware setup --print   # agent-hardware's own machine-wide steps, and the script
agent-hardware setup           # from an elevated PowerShell
```

`install` uses winget for what has a package (usbip-win2, ffmpeg, QEMU, and dism for the
Windows Hypervisor Platform). com0com has no package: `install com0com`, elevated, downloads
the signed 3.0.0.0 build from its SourceForge project, checks the zip and its installer against
SHA-256 hashes pinned in agent-hardware, and runs the installer silently. VB-CABLE's licence
does not let another program install it, so `install` names its site instead. `setup` wires a com0com pair for agent-hardware, registers the `mf` camera's source
DLL, and test-signs and installs the display driver once it is built
([drivers/idd](drivers/idd)`/build.ps1`, which needs Visual Studio's C++ tools and the WDK).
The display driver is user-mode, so it loads without test signing; `setup` trusts its test
certificate. Once
usbip-win2 or the display driver is there, `setup` also installs the `agent-hardware-broker`
service, which attaches USB devices and creates displays for you, so agent-hardware itself
never needs to run elevated; rerun `setup` after upgrading agent-hardware, so the service runs
the new build.

### Removing it

```sh
agent-hardware stop                        # unplug everything first
sudo agent-hardware teardown               # undo setup (Windows: elevated); --print to review
sudo agent-hardware uninstall all          # remove the packages install added (Windows: no sudo)
```

`install` records only packages that were missing before it ran, so `uninstall` never removes
one you already had; `uninstall` alone lists them. `teardown` removes what `setup` made (the
group, rules and libccid entry; on Windows the broker service, the com0com pair, the camera
registration and the display driver) and leaves test signing as it is.

## Use

```sh
agent-hardware status                       # what works here, and the fix for what doesn't
agent-hardware plug keyboard                # -> kbd1
agent-hardware type kbd1 "hello"
agent-hardware press kbd1 ctrl+s
agent-hardware get kbd1                     # state, OS nodes, and LEDs the OS set
agent-hardware stop                         # unplug everything
```

Agents: run `agent-hardware skills get` for the full guide
([skills/agent-hardware/SKILL.md](skills/agent-hardware/SKILL.md)). For an MCP client,
`agent-hardware mcp` serves every command as a tool over stdio, e.g. in Claude Code:
`claude mcp add agent-hardware -- agent-hardware mcp`.

## Develop

```sh
cargo test -p agent-hardware-core -p agent-hardware-usb   # any OS
cargo build                                               # the CLI with this OS's backends
```

On Windows, `cargo test -p agent-hardware-windows` runs the Windows backends' tests (those
needing ffmpeg or a cable say they skipped without them). Build and test the Linux backends in WSL2 with a target directory on the Linux
filesystem (much faster than building on the mounted drive):

```sh
CARGO_TARGET_DIR=~/.cache/agent-hardware-target cargo build
```

To check devices from an app's side, `agent-hardware-probe run` drives the CLI and checks what
a browser page sees (keys, pointers, touch and pen, gamepads, camera, microphone, speaker,
sensors, battery, WebAuthn) and what a native app sees through the OS's own interfaces (a
COM port or tty, NMEA from a GPS, files on a stick, PC/SC and PIV, display modes). See
[crates/agent-hardware-probe](crates/agent-hardware-probe/README.md).

## License

MIT; see [LICENSE](LICENSE).
