# agent-hardware

Virtual hardware for AI agents. Plug emulated keyboards, mice, gamepads, touchscreens, pens,
webcams, microphones, speakers, USB sticks, serial ports and security keys into a computer,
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
$ agent-hardware plug touchscreen
$ agent-hardware pinch touch1 0.5,0.5 --from 0.1 --to 0.4   # two fingers, zooming in
$ agent-hardware plug pen
$ agent-hardware swipe pen1 0.2,0.2 0.8,0.6 --pressure 0.7  # one stroke of a stylus
$ agent-hardware plug security-key --presence manual   # a FIDO2 key for passkeys
$ agent-hardware approve key1                     # ...touched when the site asks
$ agent-hardware plug storage --from ./fixtures   # a USB stick with these files on it
$ agent-hardware files disk1 --out ./exported     # what the app left on it
$ agent-hardware plug serial                      # /dev/ttyACM0 to the app
$ agent-hardware expect serial1 "AT\r"            # wait for the app's command...
$ agent-hardware send serial1 "OK\r\n"            # ...and answer it, as a modem would
$ agent-hardware vm start ./ubuntu.img            # a QEMU guest...
$ agent-hardware plug gamepad --vm vm1            # ...with a gamepad in it
$ agent-hardware vm exec vm1 -- lsusb
$ agent-hardware unplug pad1
```

With `--via usb` (the default when available) the device is an emulated USB device: the
kernel enumerates it on a virtual host controller and binds its own driver (`usbhid`,
`hid-multitouch`, `uvcvideo`, `snd-usb-audio`, `usb-storage`, `cdc_acm`), so nothing above
the controller can tell it from hardware.
`--via uinput` is the lighter Linux input device. With `--vm <name>` the same USB device goes
into a QEMU guest (`vm start`) through QEMU's USB redirection, and the guest's own drivers
bind it. Verified with Linux guests; Windows guests should work the same way but are untested.

**Status:** early. Linux only (including WSL2): keyboard, mouse, gamepad, touchscreen, pen,
webcam, microphone, speaker, USB storage, serial port and security key, on the host or in
QEMU guests. Next: Windows and macOS.
See [docs/DESIGN.md](docs/DESIGN.md).

Feeding a camera or microphone a file needs `ffmpeg` on the PATH; the built-in patterns and
sounds don't.

## Install (from source)

```sh
cargo build --release
install -m 0755 target/release/agent-hardware ~/.local/bin/
sudo ~/.local/bin/agent-hardware setup     # once; review first with: agent-hardware setup --print
```

`setup` creates an `agent-hardware` group with access to `/dev/uinput` and the USB/IP
virtual host controller (and to agent-hardware's own devices' nodes, so their input and
disks can be checked), adds you to it, and loads the `uinput` and `vhci-hcd` modules now and
at boot. Rerun it after upgrading. Open a new shell afterwards (on WSL: `wsl --terminate <distro>` from Windows).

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
