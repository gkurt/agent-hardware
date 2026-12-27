<p align="center"><img src="https://raw.githubusercontent.com/gkurt/agent-hardware/main/packaging/icons/icon.svg" width="128" height="128" alt=""></p>

<h1 align="center">agent-hardware</h1>

<p align="center">Virtual hardware for AI agents: keyboards, cameras, displays and more that the OS treats as real.</p>

<p align="center">
  <a href="https://www.npmjs.com/package/agent-hardware"><img src="https://img.shields.io/npm/v/agent-hardware?color=2f6feb" alt="npm version"></a>
  <a href="https://www.npmjs.com/package/agent-hardware"><img src="https://img.shields.io/npm/dm/agent-hardware?color=2f6feb" alt="npm downloads"></a>
  <a href="https://github.com/gkurt/agent-hardware/actions/workflows/ci.yml"><img src="https://github.com/gkurt/agent-hardware/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/gkurt/agent-hardware/blob/main/LICENSE"><img src="https://img.shields.io/github/license/gkurt/agent-hardware?color=2f6feb" alt="MIT license"></a>
  <img src="https://img.shields.io/badge/platform-Linux%20%7C%20Windows%20%7C%20macOS-2f6feb" alt="Linux, Windows and macOS">
</p>

<p align="center">
  <a href="https://gkurt.com/agent-hardware/">Website</a> ·
  <a href="https://gkurt.com/agent-hardware/unkernel">Try it in Linux in your browser</a> ·
  <a href="https://github.com/gkurt/agent-hardware/blob/main/API.md">API</a> ·
  <a href="https://github.com/gkurt/agent-hardware/blob/main/skills/agent-hardware/SKILL.md">Agent guide</a> ·
  <a href="https://github.com/gkurt/agent-hardware/blob/main/docs/DESIGN.md">Design</a> ·
  <a href="https://github.com/gkurt/agent-hardware/blob/main/CHANGELOG.md">Changelog</a> ·
  <a href="https://github.com/gkurt/agent-hardware/releases">Releases</a>
</p>

<p align="center">
  <a href="https://gkurt.com/agent-hardware/"><img src="https://raw.githubusercontent.com/gkurt/agent-hardware/main/site/public/intro.webp" alt="An agent's commands plug a keyboard into a computer and type on it. Then every other kind of device plugs in."></a>
</p>

agent-hardware plugs emulated keyboards, mice, gamepads, touchscreens, pens, webcams,
microphones, speakers, headsets, USB sticks, serial ports, security keys, GPS receivers, motion
and light sensors, batteries, smart card readers, printers, 3D printers, scanners, MIDI keyboards, network
adapters, Bluetooth adapters and monitors into a computer, or into a virtual machine. In range
of a Bluetooth adapter, it puts BLE peripherals and Bluetooth keyboards, mice, serial ports and
earbuds, which the OS's own Bluetooth stack finds and pairs with.
The OS enumerates them and binds its own drivers, so apps can't tell them from hardware. A
gamepad can be a PlayStation, Xbox, Switch, Switch 2 or Steam controller, with its motion
sensors, touchpad, lights and battery. An
agent drives them from the command line, one JSON envelope per command. There is no model
inside: the loop lives in your agent.

Use it when software reads real devices, or needs hardware that has no injection API at all.

## Install

```sh
npm install -g agent-hardware --allow-scripts=agent-hardware
agent-hardware status                      # what works here, and the fix for what doesn't
```

Bun, pnpm and Yarn install the same package, for Linux (x86_64 and arm64, any distribution),
Windows (x86_64 and arm64) and Macs (Apple silicon and Intel). On macOS and Linux, Homebrew
installs it too: `brew install gkurt/tap/agent-hardware`. The most faithful backends need
a one-time `sudo agent-hardware setup` (`--print` shows what it would do); the lighter ones
need none. [API.md](https://github.com/gkurt/agent-hardware/blob/main/API.md#setup) says what
each OS needs.

## Quick start

```sh
agent-hardware plug keyboard               # -> kbd1
agent-hardware type kbd1 "hello"
agent-hardware press kbd1 ctrl+s
agent-hardware get kbd1                    # state, OS nodes, and the LEDs the OS set
agent-hardware stop                        # unplug everything
```

Each command prints one JSON envelope:

```json
{"version":"0.2.0","ok":true,"command":"plug","data":{"id":"kbd1","kind":"keyboard","via":"usb",...}}
```

A few more:

```sh
agent-hardware feed cam1 ./clip.mp4        # apps now see a webcam playing the clip
agent-hardware feed mic1 ./hello.wav       # and hear this through a microphone
agent-hardware pinch touch1 0.5,0.5 --from 0.1 --to 0.4   # two fingers, zooming in
agent-hardware approve key1                # touch a FIDO2 key when the site asks for a passkey
agent-hardware position gps1 48.8584,2.2945 48.8606,2.3376 --speed 12   # drive across Paris
agent-hardware battery bat1 4 --unplugged  # ...and the low-battery warning shows
agent-hardware expect serial1 "AT\r"       # wait for the app's command...
agent-hardware send serial1 "OK\r\n"       # ...and answer it, as a modem would
agent-hardware play midi1 "C4 E4 G4:500"   # a DAW hears three notes on its MIDI input
agent-hardware plug bluetooth              # a Bluetooth adapter the OS drives...
agent-hardware plug ble --gatt heart-rate  # ...and a heart-rate monitor its scans find
agent-hardware ble ble1 notify 2a37 0048   # the app hears 72 bpm
agent-hardware plug display --vm vm1       # a second monitor in a QEMU guest
agent-hardware timeline                    # what the OS did to each device, and when
```

- **Devices persist.** Each session has a daemon that keeps its devices plugged in between
  commands, until `unplug` or `stop`. `--session <name>` keeps separate sets.
- **Honest defaults.** Without setup, a device falls back to a lighter backend (uinput,
  SendInput, a pseudo-terminal, PipeWire) and `plug` warns what apps will see differently.
  `status` gives the `fix` for every backend that doesn't work yet.
- **Into a VM too.** `vm start` boots a QEMU guest, and `--vm <name>` plugs any device into it.
- **See what the OS did.** `get` shows what a device sent and what the OS told it; `timeline`
  shows the same over time. What the app did with it is for a screenshot, or the agent's other
  tools, to see.

## Devices

| Device | Linux | Windows | macOS |
|---|---|---|---|
| Keyboard, mouse | usb, uinput | usb, sendinput | iohid, cgevent |
| Gamepad, touchscreen, pen | usb, uinput | usb, pointer² | iohid¹ |
| Webcam | usb | usb, mf, dshow | cmio |
| Microphone, speaker | usb, pulse | usb, cable | hal |
| Headset | usb | usb | hal, iohid⁴ |
| USB stick | usb | usb | diskimage |
| Serial port, GPS receiver | usb, pty | usb, com0com | pty |
| Security key, sensors, battery | usb | usb | iohid¹ |
| Smart card reader | usb | usb | ifd |
| Printer, scanner | usb | usb | network |
| MIDI | usb | usb | coremidi |
| Network adapter | usb | usb | tunnel⁵, vm |
| Bluetooth adapter | usb | usb⁶, vm | vm |
| BLE peripheral; keyboard, mouse, serial port or earbuds over Bluetooth | bluetooth⁷ | bluetooth⁷ | bluetooth⁷ |
| Monitor | usb³ | idd | cgvirtual |

¹ HID devices. macOS itself has no touchscreen support and no sensor API, so those two reach only apps that read HID devices. The `xbox360` and `switch2-pro` gamepad models need a VM.
² Touchscreens and pens; gamepads need usbip-win2.
³ Where the kernel has the `gud` driver, which WSL's lacks.
⁴ Three devices of one name: a microphone, a speaker, and a HID device with its call buttons and battery.
⁵ A packet tunnel (a VPN), with an `AgentHardware.app` signed with Network Extensions.
⁶ Only on a computer with no Bluetooth radio of its own, since Windows uses one radio at a time.
⁷ In range of a Bluetooth adapter the session plugged, wherever that adapter is.

Linux (including WSL2) and Windows 11 are verified with
[agent-hardware-probe](https://github.com/gkurt/agent-hardware/blob/main/crates/agent-hardware-probe/README.md),
which checks what a browser page or a native app sees. QEMU guests are verified on Linux and
Windows hosts with Linux guests, and on Linux hosts with Windows 11. Every backend, and what it can't do, is in
[API.md](https://github.com/gkurt/agent-hardware/blob/main/API.md#backends).

Cloud sandboxes such as E2B, Modal or Vercel run a kernel you can't change, so some devices
work there and others don't.
[API.md](https://github.com/gkurt/agent-hardware/blob/main/API.md#cloud-sandboxes) has a
matrix of what works in which.

![Which devices agent-hardware supports, by platform: how many of its 24 kinds plug in on the computer itself, and how many only in a VM](https://raw.githubusercontent.com/gkurt/agent-hardware/main/docs/images/platform-support.svg)

## For AI agents

The binary carries the guide that matches its version:

```sh
agent-hardware skills get                  # the loop, the commands, backends and errors
```

Install the skill into an agent harness:

```sh
npx skills add gkurt/agent-hardware
```

Or add this to your `AGENTS.md`:

```markdown
Use `agent-hardware` when an app needs real devices. Before the first use, run
`agent-hardware skills get` and follow it.
```

### MCP

`agent-hardware mcp` serves every command as an MCP tool over stdio, taking the command's
arguments and returning its envelope:

```json
{ "mcpServers": { "agent-hardware": { "command": "agent-hardware", "args": ["mcp"] } } }
```

## Commands

| Group | Commands |
|---|---|
| Devices | `plug`, `unplug`, `list`, `get`, `configure` |
| Input | `press`, `hold`, `release`, `type`, `move`, `click`, `scroll`, `stick`, `trigger`, `tap`, `swipe`, `pinch`, `touch`, `pen` |
| Media | `feed`, `record`, `screenshot` |
| Storage, serial, printing and scanning | `files`, `send`, `read`, `expect`, `signal`, `jobs`, `printer`, `printer3d`, `load`, `scans`, `scanner` |
| MIDI | `midi`, `play` |
| Network | `network`, `record` |
| Bluetooth | `ble`, `wear` |
| Security, sensors, power | `approve`, `card`, `position`, `sensor`, `battery` |
| Virtual machines | `vm start`, `vm list`, `vm wait`, `vm exec`, `vm screenshot`, `vm get`, `vm stop` |
| Observe and script | `timeline`, `wait`, `batch` |
| Host | `host audio`, `host displays` |
| System | `status`, `install`, `setup`, `teardown`, `uninstall`, `stop`, `skills`, `mcp` |

[API.md](https://github.com/gkurt/agent-hardware/blob/main/API.md) has examples of each, and
`agent-hardware <command> --help` every flag.

## Contributing

See [CONTRIBUTING.md](https://github.com/gkurt/agent-hardware/blob/main/CONTRIBUTING.md).

## License

[MIT](https://github.com/gkurt/agent-hardware/blob/main/LICENSE)
