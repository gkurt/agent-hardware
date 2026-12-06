# agent-hardware

Virtual hardware for AI agents. Plug emulated keyboards, mice, gamepads and webcams into a
computer, devices the OS treats as real hardware, and drive them from the command line, one
JSON envelope per command.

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
$ agent-hardware unplug pad1
```

With `--via usb` (the default when available) the device is an emulated USB device: the
kernel enumerates it on a virtual host controller and binds its own driver (`usbhid`,
`uvcvideo`), so nothing above the controller can tell it from hardware. `--via uinput` is
the lighter Linux input device.

**Status:** early. Linux only (including WSL2): keyboard, mouse, gamepad and webcam.
Microphones, speakers, storage and serial ports are next; then a VM tier, Windows and macOS.
See [docs/DESIGN.md](docs/DESIGN.md).

Feeding a camera an image or video file needs `ffmpeg` on the PATH; patterns don't.

## Install (from source)

```sh
cargo build --release
install -m 0755 target/release/agent-hardware ~/.local/bin/
sudo ~/.local/bin/agent-hardware setup     # once; review first with: agent-hardware setup --print
```

`setup` creates an `agent-hardware` group with access to `/dev/uinput` and the USB/IP
virtual host controller, adds you to it, and loads the `uinput` and `vhci-hcd` modules now
and at boot. Open a new shell afterwards (on WSL: `wsl --terminate <distro>` from Windows).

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
([skills/agent-hardware/SKILL.md](skills/agent-hardware/SKILL.md)).

## Develop

```sh
cargo test -p agent-hardware-core -p agent-hardware-usb   # any OS
cargo build                                               # the CLI; backends build on Linux
```

On Windows, build and test the Linux backends in WSL2 with a target directory on the Linux
filesystem (much faster than building on the mounted drive):

```sh
CARGO_TARGET_DIR=~/.cache/agent-hardware-target cargo build
```
