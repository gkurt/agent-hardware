---
name: agent-hardware
description: Plug emulated keyboards, mice, gamepads, touchscreens, pens, webcams, microphones, speakers, USB sticks, serial ports, FIDO2 security keys, GPS receivers, motion and light sensors, batteries, smart card readers and monitors into the computer and drive them, to test or operate software that reads real input devices, draws on a second screen, plays sound, imports and exports files on removable drives, takes touch or stylus input, signs in with a passkey, security key or smart card (PIV), talks to a device over a serial port, follows a location, reacts to rotation or ambient light, or handles low battery and power loss; or boot a QEMU virtual machine and plug the same devices into it. Use alongside agent-desktop (accessibility tree) and agent-browser (web pages) when an app needs actual device input, device hotplug, or hardware that has no injection API.
---

# agent-hardware

Virtual peripherals the OS treats as real hardware. A device stays plugged until you unplug
it or stop the session.

## The loop

1. `status`: which backends work here, and the `fix` for any that don't.
2. `plug <kind>`: returns the device's id (`kbd1`, `mouse1`, `pad1`, `touch1`, `pen1`,
   `cam1`, `mic1`, `spk1`, `disk1`, `serial1`, `key1`, `gps1`, `sensors1`, `bat1`, `card1`,
   `display1`).
3. Act on the id (commands below).
4. Observe the app with agent-desktop, agent-browser or a screenshot. `get <id>` shows what
   the device sent and what the OS told it, not what the app did; `timeline` shows both over
   time.
5. `unplug <id>`, or `stop`.

## Commands

Each line is `agent-hardware <command>`.

```
keyboard
  plug keyboard                  # --via usb|uinput|sendinput|cgevent, --id, --name
  press kbd1 ctrl+shift+t
  type kbd1 "hello, world"       # this computer's layout; --layout us|gb|de|fr|es|it|tr; --stdin for secrets
  hold kbd1 shift                # down until release
  release kbd1                   # no target: everything

mouse
  plug mouse
  move mouse1 120 -40            # relative, +y down
  click mouse1 right
  scroll mouse1 3                # notches, +down; --dx horizontal
  plug mouse --absolute          # a tablet: move mouse2 --to 0.5,0.5 (0..1 of the main display)

gamepad
  plug gamepad                   # --xinput: an Xbox 360 controller, what most Windows games read
  press pad1 a                   # a b x y lb rb back start guide ls rs up down left right
  stick pad1 left 0 1            # -1..1, +y up; stays until moved
  trigger pad1 rt 0.5            # 0..1
  release pad1                   # buttons up, sticks centered

touchscreen and pen              # points are x,y in 0..1, 0,0 top left
  plug touchscreen
  tap touch1 0.5,0.5             # --count 2, --hold-ms 800
  swipe touch1 0.5,0.8 0.5,0.2   # any number of points; --ms 300, --fingers 2
  pinch touch1 0.5,0.5 --from 0.1 --to 0.4
  touch touch1 down 0.2,0.3      # move, up; --finger 0..9 stays down
  plug pen
  pen pen1 hover 0.3,0.3         # down --pressure 0.8 --tilt -10,20, move, up, away; --eraser, --barrel
  swipe pen1 0.1,0.1 0.9,0.9 --pressure 0.4

camera
  plug camera                    # --size 1280x720 --fps 30; Windows: --via mf|dshow
  feed cam1 bars                 # or color:#00ff80, ./face.jpg, ./clip.mp4 (ffmpeg)

microphone and speaker           # --via pulse (Linux), cable (Windows), hal (macOS)
  plug microphone                # --default: this computer's default input while plugged
  feed mic1 ./hello.wav          # once, then silence; --loop; or tone:1000, noise, silence
  plug speaker
  record spk1                    # start
  record spk1 --stop             # length, peak, RMS, silent; --out ./played.wav
  configure spk1 --default       # --role (Windows, macOS); --reset puts the old one back
  host audio                     # every input and output, and the defaults

storage
  plug storage --from ./fixtures # a copy; or --size 1G (blank), --image ./stick.img --read-only
  files disk1                    # what is on it; --out ./exported

serial port
  plug serial                    # USB: /dev/ttyACM0, COM3; --via pty|com0com
  expect serial1 "AT\r"          # wait for the app's bytes; --regex, --timeout-ms
  send serial1 "OK\r\n"          # escapes \r \n \t \0 \e \\ \xHH; --hex
  read serial1 --wait-ms 1000    # everything since the last read
  signal serial1 dcd dsr=on ri=off   # also break, framing, parity, overrun

security key
  plug security-key              # --pin 1234, --presence manual
  approve key1                   # touch it for the waiting request; --deny

gps
  plug gps
  position gps1 51.5007,-0.1246 --alt 12
  position gps1 51.5007,-0.1246 51.5033,-0.1196 --speed 14   # a route, m/s
  position gps1 --hdop 6 --satellites 4                      # or --lost

sensors
  plug sensors                   # accelerometer, gyroscope, compass, light, orientation
  sensor sensors1 accel portrait # flat, face-down, portrait, portrait-flipped, landscape-left|right; or x y z m/s²
  sensor sensors1 gyro 0 0 30    # deg/s; magnet x y z µT; light 5 (lux)

battery
  plug battery                   # a UPS to the OS; --vm vm1 for critical levels
  battery bat1 15 --unplugged    # --plugged, --charging false, --minutes

smart card
  plug smartcard                 # PIV, PIN 123456; --algorithm rsa2048 (Windows); --pin, --cert, --key
  card card1 remove              # insert puts it back

display
  plug display                   # --size 2560x1440 --refresh 75; Windows: --via idd
  plug display --position right-of:primary --mode 1280x720
  configure display1 --primary   # --position above:display2 | x,y; --scale 2 (macOS); --rotate
  host displays
  screenshot display1 --out ./screen.png   # --settle-ms 500
  record display1                # --fps 10; record display1 --stop --out ./screen.mp4

virtual machine
  vm start ./ubuntu.img          # --memory 4G --cpus 4 --persist --cdrom x.iso
  vm wait vm1                    # until its guest agent answers
  plug keyboard --vm vm1         # any kind, into the guest
  vm exec vm1 -- lsusb           # exit_code, stdout, stderr
  vm screenshot vm1 --out ./screen.png
  vm get vm1
  vm stop vm1

session
  list
  get kbd1
  unplug --all
  wait kbd1 --until observed.leds.caps_lock=true   # or wait 500 (ms)
  timeline kbd1 --since 42       # what the OS and you did, in order
  batch '[["press","kbd1","ctrl+l"],["type","kbd1","example.com"]]'   # --bail
  mcp                            # every command as an MCP tool over stdio
```

## Backends

`--via` picks one; `status` says which work here.

| OS | `--via` | Kinds |
|---|---|---|
| all | `usb` (default) | every kind: a USB device the OS binds its own driver to |
| all | `vm` (`--vm <name>`) | every kind, into a QEMU guest |
| Linux | `uinput` | keyboard, mouse, gamepad, touchscreen, pen (reports itself as virtual) |
| Linux | `pty`, `pulse` | serial, gps; microphone, speaker (no setup: containers, WSLg) |
| Windows | `sendinput`, `pointer` | keyboard, mouse; touchscreen, pen (injected, no driver) |
| Windows | `dshow`, `mf` | camera |
| Windows | `cable`, `com0com`, `idd` | microphone, speaker; serial, gps; display |
| macOS | `cgevent`, `iohid` | keyboard, mouse; HID kinds (development builds only) |
| macOS | `hal`, `cmio`, `ifd` | microphone, speaker; camera; smart card |
| macOS | `pty`, `diskimage`, `cgvirtual` | serial, gps; storage; display |

`install`, `setup`, `uninstall` and `teardown` change the machine: run them only when the
user asks (`--print` shows what they would do). When `status` or `plug` fails with
`BACKEND_UNAVAILABLE`, show the user the `fix` rather than retrying.

## Output and errors

Every command prints one JSON envelope: `{version, ok, command, data}` or
`{version, ok: false, command, error: {code, message, disposition: {retry}, fix?, details?}}`.
Branch on `error.code`; retry only when `error.disposition.retry` is `safe`.

| code | meaning |
|---|---|
| `INVALID_ARGS` | bad key, button or number; `details.valid` lists the names |
| `UNKNOWN_DEVICE` | no such id in this session; `details.devices` lists them |
| `UNKNOWN_VM` | no such VM in this session; `details.vms` lists them |
| `WRONG_KIND` | the action doesn't apply to that device (`stick` on a keyboard) |
| `BACKEND_UNAVAILABLE` | the backend exists but isn't set up; follow `fix` |
| `UNSUPPORTED` | nothing on this OS can do that yet |
| `PERMISSION_DENIED` | the OS refused (a locked session, the secure desktop, a camera privacy setting) |
| `DAEMON_UNAVAILABLE` | the CLI could not reach or start the session's daemon |
| `DEVICE_GONE` | the OS detached the device; `get`/`list`, then plug a new one |
| `DISRUPTIVE` | it would make this computer act on itself (a critical battery: sleep, hibernate, shut down); `details.policy` says how. Use a VM, or the flag `fix` names only if the user agreed |
| `INSTALL_FAILED` | a package manager command failed; `details.results` has its output. Not safe to retry: run `install` or `uninstall` with no names first |
| `TIMEOUT` | `expect` saw no match (`details.unread`), `approve` found no request, `screenshot` no mode or settled screen, `wait --until` never saw its value (`details.value`) |
| `INTERNAL` | a bug or an unexpected OS answer |

## Before you rely on a device

- A keyboard sends keys, not characters: `type` uses this computer's layout and fails
  `UNSUPPORTED` on one it can't type; `press` names keys by US position.
- A microphone plays only while an app records; a speaker records only what apps play to it,
  and most apps play to the default output (`configure spk1 --default`).
- A stick's files show up once the OS flushes its writes (eject, or `sync`).
- A serial port: you are the device; script it as expect, send, expect.
- A security key forgets its credentials when unplugged.
- On this computer, a battery state the OS would act on is refused (`DISRUPTIVE`): use a VM.

## More

Details are in `references/`, or `agent-hardware skills get <topic>`:

- `devices`: each kind, what `get` shows, OS quirks, display placement, VMs.
- `backends`: each backend's behaviour and limits, and what `install`, `setup`, `uninstall`
  and `teardown` do.
- `commands`: sessions, `batch`, `wait`, `timeline` and `mcp`.
