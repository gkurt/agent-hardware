---
name: agent-hardware
description: Plug emulated keyboards, mice, gamepads, touchscreens, pens, webcams, microphones, speakers, headsets, USB sticks, serial ports, FIDO2 security keys, GPS receivers, motion and light sensors, batteries, smart card readers, printers, 3D printers, scanners, MIDI keyboards, network and Bluetooth adapters and monitors into the computer and drive them, with BLE peripherals and Bluetooth keyboards, mice, serial ports and earbuds in range, to test or operate software that reads real input devices, draws on a second screen, plays sound, uses removable drives, takes touch or stylus input, signs in with a passkey, security key or smart card (PIV), prints or scans a document, slices or sends G-code to a 3D printer, plays or listens to MIDI, talks to a device over a serial port or Bluetooth, joins a network the agent controls, follows a location, reacts to rotation or ambient light, or handles low battery and power loss; or boot a QEMU virtual machine and plug the same devices into it. Use it when an app needs real devices, hotplug, or hardware with no injection API.
---

# agent-hardware

agent-hardware plugs virtual devices into the host. The OS treats them as real hardware. A
device stays plugged in until you unplug it or stop the session.

## The loop

1. Run `status`. It lists which backends work on the host. For each one that doesn't, it
   gives a `fix`.
2. Run `plug <kind>`. It returns the new device's id, such as `kbd1`, `mouse1`, `cam1` or
   `display1`.
3. Use that id in the commands below.
4. Check what the app did with a screenshot or your other tools. `get <id>` shows what the
   device sent and what the OS told it, but not what the app did. `timeline` shows the same
   history over time.
5. When you are done, run `unplug <id>`, or `stop` to unplug everything.

## Commands

Each line is `agent-hardware <command>`.

```
keyboard
  plug keyboard                  # --via usb|uinput|sendinput|iohid|cgevent, --id, --name
  press kbd1 ctrl+shift+t
  type kbd1 "hello, world"       # the host's layout; --layout us|gb|de|fr|es|it|tr; --stdin for secrets
  hold kbd1 shift                # down until release
  release kbd1                   # no target: everything

mouse
  plug mouse
  move mouse1 120 -40            # relative, +y down
  click mouse1 right
  scroll mouse1 3                # notches, +down; --dx horizontal
  plug mouse --absolute          # a tablet: move mouse2 --to 0.5,0.5 (0..1 of the main display)

gamepad
  plug gamepad                   # a HID gamepad; --model xbox360 is what most Windows games read
  plug gamepad --model dualsense # or dualsense-edge, dualshock4, switch-pro, switch2-pro,
                                 # steam-controller, xbox-series, xbox-elite2; USB only
  press pad1 a                   # a b x y lb rb back start guide ls rs up down left right
                                 # share mic touchpad p1..p4 fn1 fn2 c qam left-pad right-pad,
                                 # on the models that have them
  stick pad1 left 0 1            # -1..1, +y up; stays until moved
  trigger pad1 rt 0.5            # 0..1
  release pad1                   # buttons up, sticks centered
  plug gamepad --battery         # its own battery, full; not with uinput or an Xbox model
  battery pad2 15 --plugged      # its charge; --plugged is its cable, so it charges
  sensor pad1 gyro 0 0 90        # PlayStation, Switch, Steam models: accel and gyro
  touch pad1 down 0.5,0.5        # PlayStation, Steam models: the touchpad; tap, swipe; fingers 0-1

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
  plug microphone                # --default: the host's default input while plugged
  feed mic1 ./hello.wav          # once, then silence; --loop; or tone:1000, noise, silence
  plug speaker
  record spk1                    # start
  record spk1 --stop             # length, peak, RMS, silent; --out ./played.wav
  configure spk1 --default       # --role (Windows, macOS); --reset puts the old one back
  host audio                     # every input and output, and the defaults

headset                          # USB only: one device with a speaker, a microphone and call buttons
  plug headset                   # --battery: its own battery
  feed hs1 ./caller.wav          # its microphone, as feed mic1
  record hs1                     # its earphones, as record spk1; --stop
  hold hs1 hook                  # off hook, in a call; release hs1 hook hangs up
  press hs1 mute                 # flash volume-up volume-down play-pause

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

printer                          # IPP Everywhere over USB; Linux and Windows
  plug printer
  jobs prn1 --out ./printed      # what apps printed, as received; raster pages also as PNG
  printer prn1 out-of-paper      # jam, offline, toner-low; ready clears them all

3D printer                       # Marlin G-code on a serial port; --via network for slicers
  plug printer3d                 # os.tty_nodes or os.com_ports; network: os.url, os.api_key (OctoPrint)
  printer3d p3d1 speed=1000      # 1 is real time; volume=256x256x256
  jobs p3d1 --out ./printed      # each print's layers, size, filament; its G-code and a picture
  printer3d p3d1 out-of-filament # door-open, jam, thermal-runaway, offline; ready clears them all
  printer3d p3d1 pause           # resume, cancel

scanner                          # eSCL over USB; Linux and Windows; plug printer --scanner for both
  plug scanner
  load scan1 ./letter.pdf        # on the glass; --adf stacks pages in the feeder; test-page, blank
  scans scan1 --out ./scanned    # what apps scanned, as they got it
  scanner scan1 jam              # cover-open, offline; ready clears them all

midi                             # USB MIDI 1.0 (Linux, Windows); CoreMIDI ports (macOS)
  plug midi                      # --ports 2: two ports each way
  midi midi1 note-on C4          # note-off cc program bend aftertouch sysex raw clock start stop ...
                                 # --channel 1..16, --velocity, --port
  play midi1 "C4 E4 G4+B4:500 r" # steps: + chord, @velocity, :ms, r rest; --ms 250
  release midi1                  # note-off for every held note
  expect midi1 "note-on A4"      # what the app sent; read midi1 --wait-ms 500

network                          # a USB Ethernet adapter on a network you control; Linux, Windows, --vm; macOS: tunnel
  plug network                   # --route link|domain|default, --internet nat, --portal, --metered, --subnet, --ip v4|v6|dual
  network net1 host api          # api and api.net1.test resolve; or host api 198.18.0.20
  network net1 dns x.example nxdomain   # servfail, timeout, or addresses
  network net1 flow api:443 drop # allow | refuse | drop | reset-after=<bytes>; to any, a name, an IP or a CIDR
  network net1 latency=200 loss=5 rate=1mbit   # jitter=; down, up; ready clears them all
  record net1                    # record net1 --stop --out ./net1.pcapng
  expect net1 "(api) refused"    # wait for a DNS answer, flow or HTTP request; --regex

bluetooth                        # a USB Bluetooth adapter the OS's own stack drives
  plug bluetooth                 # Linux; Windows only without a radio of its own; --vm
  get bt1                        # what the host set: name, scanning, discoverable, pairing modes

ble                              # a BLE peripheral in range of an adapter; hosts find it, connect, read and write
  plug ble --gatt heart-rate     # or battery, thermometer, uart, or a JSON file; --adapter bt2 with several
  get ble1                       # its services; observed: discovered, connected, subscribed, written
  ble ble1 notify 2a37 0048      # set a value and send it to the subscribed host; result.sent says if it went
  ble ble1 set 2a38 02           # fail <uuid> <error|off>, advertise on|off, rssi -80, range out|in, disconnect
  plug ble --io display          # how it pairs: none, display, yes-no, keyboard, keyboard-display; --legacy
  ble ble1 passkey 012345        # confirm yes|no, pair, forget; observed.pairing says what it waits for
  plug keyboard --via bluetooth  # a BLE keyboard (HID over GATT), mouse too; type once the host pairs
  plug serial --via bluetooth    # a Classic serial port (SPP over RFCOMM); send, read, expect, signal
  plug headset --via bluetooth   # earbuds (A2DP, AVRCP, HFP); record what the host plays, feed the call's microphone, press hook
  wear hs1 out --side left       # plugged --ear-detection: in, out or case, told as AirPods do

display
  plug display                   # --size 2560x1440 --refresh 75; Windows: --via idd
  plug display --position right-of:primary --mode 1280x720
  configure display1 --primary   # --position above:display2 | x,y; --scale 2 (macOS); --rotate
  host displays
  screenshot display1 --out ./screen.png   # --settle-ms 500
  record display1                # --fps 10; record display1 --stop --out ./screen.mp4

virtual machine
  vm start ./ubuntu.img          # --memory 4G --cpus 4 --persist --cdrom x.iso; --os windows for a Windows guest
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

A backend is the way a device is made. `--via` picks one. Without it, you get the best one
that works on the host.

| OS | `--via` | Kinds |
|---|---|---|
| all | `usb` (default) | every kind: a USB device the OS binds its own driver to |
| all | `vm` (`--vm <name>`) | every kind, into a QEMU guest |
| all | `network` | printer3d (a print server on localhost, for slicers) |
| Linux | `uinput` | keyboard, mouse, gamepad, touchscreen, pen (reports itself as virtual) |
| Linux | `pty`, `pulse` | serial, gps, printer3d; microphone, speaker (no setup: containers, WSLg) |
| Windows | `sendinput`, `pointer` | keyboard, mouse; touchscreen, pen (injected, no driver) |
| Windows | `dshow`, `mf` | camera |
| Windows | `cable`, `com0com`, `idd` | microphone, speaker; serial, gps, printer3d; display |
| macOS | `iohid` | keyboard, mouse, gamepad, touchscreen, pen, security-key, sensors, battery |
| macOS | `cgevent` | keyboard, mouse (posted input, where `iohid` is unavailable) |
| macOS | `hal`, `cmio`, `ifd` | microphone, speaker, headset; camera; smart card |
| macOS | `pty`, `diskimage`, `cgvirtual`, `coremidi`, `network` | serial, gps, printer3d; storage; display; midi; printer, scanner |
| macOS | `tunnel` | network (a packet tunnel, a VPN, with Network Extensions) |

`install`, `setup`, `uninstall` and `teardown` change the host. Run them only when the user
asks. Add `--print` to see what they would do without doing it.

If `status` or `plug` fails with `BACKEND_UNAVAILABLE`, don't retry. Show the user the `fix`.

## Output and errors

Every command prints one JSON object. On success it is `{version, ok: true, command, data}`.
On failure it is `{version, ok: false, command, error}`, where `error` has a `code`, a
`message`, `disposition.retry`, and sometimes `fix` and `details`.

Decide what to do from `error.code`, not the message. Retry only when
`error.disposition.retry` is `safe`.

| code | meaning |
|---|---|
| `INVALID_ARGS` | A bad key, button or number. `details.valid` lists the valid names. |
| `UNKNOWN_DEVICE` | No device with that id in this session. `details.devices` lists them. |
| `UNKNOWN_VM` | No VM with that name in this session. `details.vms` lists them. |
| `WRONG_KIND` | The command doesn't work on that kind of device, like `stick` on a keyboard. |
| `BACKEND_UNAVAILABLE` | The backend isn't set up yet. `fix` says how. |
| `UNSUPPORTED` | This OS can't do it. |
| `PERMISSION_DENIED` | The OS said no: a locked screen, or a privacy setting. |
| `DAEMON_UNAVAILABLE` | The CLI couldn't start or reach the session's daemon. |
| `DEVICE_GONE` | The OS removed the device. Check `list`, then plug a new one. |
| `DISRUPTIVE` | The host would sleep, hibernate or shut down, because the battery level is critical; or a network adapter would take this computer's default route (`--route default`); or a Bluetooth adapter on a Windows computer that has a radio of its own. Do it in a VM instead. Use `--allow-critical` or `--allow-default-route` only if the user said so. |
| `NO_ADAPTER` | A BLE peripheral needs a Bluetooth adapter to be in range of, and the session has none. `fix` is `agent-hardware plug bluetooth`. |
| `NOT_CONNECTED` | A Bluetooth keyboard, mouse or pair of earbuds has no host to send to: none is connected, or it has not paired yet. Nothing was sent. Have the host pair, then retry. |
| `INSTALL_FAILED` | The package manager failed. `details.results` has its output. Run `install` or `uninstall` alone to see what is left before trying again. |
| `TIMEOUT` | The wait ran out: `expect` saw no match, `approve` had no request, `screenshot` got no picture, or `wait --until` never saw the value. `details` has the last thing seen. |
| `INTERNAL` | A bug, or an answer from the OS we didn't expect. |

## Before you rely on a device

- `press` names keys by where they are on a US keyboard, whatever the layout.
- A microphone plays only while an app is recording. A speaker records only what apps play to
  it, and most apps play to the default output (`configure spk1 --default`).
- Files saved to a stick show up only after the OS writes them out (eject, or `sync`).
- On a serial port you are the device: wait for what the app sends, then answer.
- A security key forgets its passkeys when unplugged.

## More

The details are in `references/`. You can also print them with
`agent-hardware skills get <topic>`:

- `devices`: how each kind of device behaves, what `get` shows, and OS differences. Also
  display placement and VMs.
- `backends`: how each backend behaves and what it can't do. Also what `install`, `setup`,
  `uninstall` and `teardown` do.
- `commands`: sessions, `batch`, `wait`, `timeline` and `mcp`.
- `development-builds`: the macOS backends that wait on Apple's entitlements, for a
  development build of `AgentHardware.app`.
