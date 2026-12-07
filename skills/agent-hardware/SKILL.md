---
name: agent-hardware
description: Plug emulated keyboards, mice, gamepads, webcams, microphones, speakers, USB sticks and serial ports into the computer and drive them, to test or operate software that reads real input devices, plays sound, imports and exports files on removable drives, or talks to a device over a serial port; or boot a QEMU virtual machine and plug the same devices into it. Use alongside agent-desktop (accessibility tree) and agent-browser (web pages) when an app needs actual device input, device hotplug, or hardware that has no injection API.
---

# agent-hardware

`agent-hardware` creates virtual peripherals the OS treats as real hardware, and lets you
drive them command by command. Devices stay plugged in between commands until you unplug
them or stop the session.

## The loop

1. `agent-hardware status`: which backends work here, and the `fix` for any that don't.
2. `agent-hardware plug <kind>`: returns the device's `id` (`kbd1`, `mouse1`, `pad1`, `cam1`,
   `mic1`, `spk1`, `disk1`, `serial1`).
3. Act on the id: `press`, `hold`/`release`, `type`, `move`, `scroll`, `stick`, `trigger`;
   for a camera or microphone, `feed`; for a speaker, `record`; for storage, `files`;
   for a serial port, `send`, `read` and `expect`.
4. Observe the effect with agent-desktop, agent-browser or a screenshot. `get <id>` shows
   what the device *sent* and what the OS told it (keyboard LEDs); it cannot show what the
   app did with the input.
5. `agent-hardware unplug <id>` (or `stop`) when done.

## Commands

```sh
agent-hardware plug keyboard                 # --via usb|uinput, --id, --name
agent-hardware press kbd1 ctrl+shift+t       # tap a combination
agent-hardware type kbd1 "hello, world"      # US layout; --stdin for secrets
agent-hardware hold kbd1 shift               # stays down...
agent-hardware release kbd1                  # ...until released (no target = everything)

agent-hardware plug mouse
agent-hardware move mouse1 120 -40           # relative: +x right, +y down
agent-hardware click mouse1 right
agent-hardware scroll mouse1 3               # notches, +down; --dx for horizontal

agent-hardware plug gamepad
agent-hardware press pad1 a                  # a b x y lb rb back start guide ls rs up down left right
agent-hardware stick pad1 left 0 1           # -1..1, +y up; stays until moved
agent-hardware trigger pad1 rt 0.5           # 0..1
agent-hardware release pad1                  # all buttons up, sticks centered

agent-hardware plug camera                   # --size 1280x720 --fps 30 (default 640x480 at 30)
agent-hardware feed cam1 bars                # moving color bars (the default)
agent-hardware feed cam1 color:#00ff80       # or a name: red, green, blue, white, black, gray
agent-hardware feed cam1 ./face.jpg          # image, letterboxed to the camera size
agent-hardware feed cam1 ./clip.mp4          # video, looped in real time (needs ffmpeg)

agent-hardware plug microphone               # 48 kHz mono
agent-hardware feed mic1 ./hello.wav         # any audio file, played once, then silence
agent-hardware feed mic1 ./noise.mp3 --loop  # played over and over
agent-hardware feed mic1 tone:1000           # or tone (440 Hz), noise, silence (the default)

agent-hardware plug speaker                  # 48 kHz stereo; apps can pick it as an output
agent-hardware record spk1                   # start recording what plays
agent-hardware record spk1 --stop            # length, peak and RMS level, silent or not
agent-hardware record spk1 --stop --out ./played.wav   # ...and keep it as a WAV

agent-hardware plug storage --from ./fixtures  # a USB stick holding a copy of these files
agent-hardware plug storage --size 1G        # blank (default 64M), FAT formatted
agent-hardware plug storage --image ./stick.img --read-only   # an existing disk image
agent-hardware files disk1                   # what is on the stick now
agent-hardware files disk1 --out ./exported  # ...copied out

agent-hardware plug serial                   # a USB serial port: /dev/ttyACM0, COM3, ...
agent-hardware expect serial1 "AT\r"         # wait for what the app writes (--timeout-ms, 10000)
agent-hardware send serial1 "OK\r\n"         # answer; escapes \r \n \t \0 \e \\ \xHH
agent-hardware expect serial1 'ver=(\d+)' --regex   # data.groups holds the captures
agent-hardware send serial1 "02 10 ff" --hex # binary
agent-hardware read serial1 --wait-ms 1000   # everything the app wrote since the last read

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
```

## Backends

- `usb` (default when available): an emulated USB device on a virtual host controller. The
  OS enumerates it and binds its own driver, so apps cannot tell it from hardware.
- `vm`: the same USB device, plugged into a QEMU guest's USB controller with `--vm <name>`.
  The guest's own drivers bind it. Verified with Linux guests; Windows guests are untested.
- `uinput` (Linux): a kernel input device. Lighter, but reports itself as virtual. Input
  devices only: cameras, microphones, speakers, storage and serial
  ports always come `--via usb`.

Both need a one-time `sudo agent-hardware setup`. When `status` or `plug` fails with
`BACKEND_UNAVAILABLE`, show the user the `fix` rather than retrying.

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
| `TIMEOUT` | `expect` saw no match in time; nothing consumed; `details.unread` shows what came |

## Notes

- Sessions: `--session <name>` (or `AGENT_HARDWARE_SESSION`) keeps separate device sets,
  each with its own daemon. Stopping a session unplugs its devices.
- Text typed through a keyboard is subject to the target OS's keyboard layout; `type`
  assumes US. Characters outside it are rejected before anything is typed.
- A camera streams continuously at its own frame rate whenever an app has it open;
  `get cam1` shows `observed.streaming` and `frames_sent`. Feeding files needs `ffmpeg`;
  patterns don't.
- A microphone plays to whatever is recording: a clip starts when an app reads the mic and
  waits while nothing does, so feed it before or after the app starts listening. To know when
  a clip has been heard, poll `get mic1` until `observed.clip.done` is true (`played_ms` and
  `duration_ms` show progress). `observed.volume_db` and `muted` are the capture volume and
  mute the OS or an app set; the microphone applies them, as hardware would. For speech, make
  a file with any text-to-speech tool and feed it.
- A speaker records only between `record` and `record --stop`, and only what the OS sends
  it: time when nothing plays is not in the recording, so a sound's length is its own. To
  check that an app made a sound, start a recording, trigger it, then stop: `silent: false`
  and `duration_ms` say whether and how long. `get spk1` shows `observed.streaming` (an app
  has the speaker open) and `level_dbfs` (the last 100 ms, `null` when quiet) without
  recording. Most apps play to the OS's *default* output: make the speaker the default, or
  pick it in the app, or nothing reaches it. Its `observed.volume_db` and `muted` are the
  OS's volume, applied to what it records, as a speaker's amplifier would.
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
- A VM is a QEMU guest the session owns: `vm start` boots a disk image (cloud images work
  as they are) and returns at once; `vm wait` blocks until the guest agent answers. The
  image is not changed unless `--persist`: the guest writes to a throwaway overlay. By
  default the guest also gets a cloud-init seed that creates an `agent` user and installs
  `qemu-guest-agent` and `usbutils` on first boot (needs the guest to reach the network);
  `--user-data` replaces it, `--no-seed` drops it. `vm exec` runs as root in the guest and
  needs `qemu-guest-agent` there. A `warning` in `vm start` means no KVM: the guest is
  emulated and much slower. Ubuntu's *minimal* images lack most USB class drivers
  (`cdc_acm`, `uvcvideo`, `snd-usb-audio`): `vm exec <vm> -- sh -c 'apt-get install -y
  linux-modules-extra-$(uname -r)'`, or use the standard image. A speaker in a VM records
  about 120 ms of silence after each sound ends (the guest's queued audio), so allow for it
  in `duration_ms`. VMs and their devices go when the session stops.
- Absolute pointing ("click at x, y") is agent-desktop's job; this mouse moves relatively,
  like a real one.
