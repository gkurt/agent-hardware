# API

This page lists every device, backend and command, and says how to set up a machine. The
[README](README.md) has the short version.

The agent guide is [skills/agent-hardware/SKILL.md](skills/agent-hardware/SKILL.md). You can
also read it with `agent-hardware skills get`. Its details are in
[references/](skills/agent-hardware/references). Every flag of every command is in
`agent-hardware <command> --help`.

- [Devices](#devices)
- [Commands](#commands)
- [Backends](#backends)
- [Virtual machines](#virtual-machines)
- [Platform status](#platform-status)
- [Cloud sandboxes](#cloud-sandboxes)
- [Install](#install)
- [Setup](#setup)
- [Removing it](#removing-it)
- [Output and errors](#output-and-errors)
- [Sessions, history and scripting](#sessions-history-and-scripting)
- [Agents and MCP](#agents-and-mcp)

## Devices

`plug <kind>` returns the device's id. Every other command acts on that id.

| Kind | Id | What apps see |
|---|---|---|
| `keyboard` | `kbd1` | a keyboard. `get` shows the LEDs the OS set |
| `mouse` | `mouse1` | a relative mouse. With `--absolute`, a USB tablet that moves to a point |
| `gamepad` | `pad1` | a HID gamepad. With `--model`, a DualSense, DualSense Edge, DualShock 4, Switch Pro, Switch 2 Pro, Steam (2026), Xbox Series, Xbox Elite 2 or Xbox 360 controller, which its own driver binds. `get` shows rumble and the lights the host sets. With `--battery`, it has a battery of its own |
| `touchscreen` | `touch1` | a ten-finger touchscreen |
| `pen` | `pen1` | a stylus with pressure, tilt, hover, barrel button and eraser |
| `camera` | `cam1` | a webcam playing a pattern, a color, an image or a video |
| `microphone` | `mic1` | a microphone playing a sound file, a tone, noise or silence |
| `speaker` | `spk1` | an output whose sound can be recorded |
| `headset` | `hs1` | a USB headset: a speaker and a microphone in one device, with call buttons. `get` shows the off-hook, ring and mute LEDs. With `--battery`, it has a battery of its own. `--via bluetooth`, it is wireless earbuds |
| `storage` | `disk1` | a USB stick, blank or holding files or a disk image |
| `serial` | `serial1` | a serial port (`/dev/ttyACM0`, `COM3`) with modem lines |
| `security-key` | `key1` | a FIDO2 key for passkeys and 2FA |
| `gps` | `gps1` | a GPS receiver sending NMEA |
| `sensors` | `sensors1` | an accelerometer, gyroscope, compass, ambient light and orientation sensor |
| `battery` | `bat1` | a battery. The OS sees it as a UPS |
| `smartcard` | `card1` | a CCID reader with a PIV card in it |
| `printer` | `prn1` | an IPP Everywhere printer over USB. `jobs` reads back what apps printed. With `--scanner`, it scans too |
| `scanner` | `scan1` | an eSCL scanner over USB, with a glass and a document feeder. `load` puts paper in, and `scans` reads back what apps scanned |
| `printer3d` | `p3d1` | a filament 3D printer that speaks Marlin's G-code over a serial port. `--via network`, it is a print server that slicers upload to, with OctoPrint's API. `jobs` reads back what was printed |
| `midi` | `midi1` | a USB MIDI interface. Apps see a MIDI port both ways: `midi` and `play` send to them, and `read` and `expect` take what they send |
| `network` | `net1` | a USB Ethernet adapter. Its cable leads to a small network the agent controls: DHCP, DNS, fake hosts, flow rules and link conditions. `record` captures it as pcapng. Linux and Windows |
| `bluetooth` | `bt1` | a USB Bluetooth adapter, Bluetooth 4.2, which the OS's own Bluetooth stack drives. `get` shows what the host set it to. BLE peripherals plugged with `plug ble` are in range of it. Linux, and Windows without a radio of its own |
| `ble` | `ble1` | a BLE peripheral, in range of one of the session's Bluetooth adapters. It advertises the GATT services of a preset or a JSON file, and the host's scans find it. A host connects, discovers its services, reads and writes them, subscribes, and pairs and bonds with it |
| `display` | `display1` | a monitor the OS extends its desktop onto |

## Commands

```sh
agent-hardware status                       # what works here, and the fix for what doesn't
agent-hardware plug keyboard                # -> kbd1; --via, --id, --name, --vm
agent-hardware type kbd1 "hello"            # through the host's layout; --stdin for secrets
agent-hardware press kbd1 ctrl+s
agent-hardware hold kbd1 shift              # stays down until release
agent-hardware get kbd1                     # state, OS nodes, and what the OS told it
agent-hardware list
agent-hardware unplug kbd1                  # or --all
agent-hardware stop                         # unplug everything, end the session's daemon
```

`stop` returns once every device is unplugged and every VM is off, so the next command starts
a new daemon.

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
agent-hardware configure spk1 --default     # the host's default output until unplugged
agent-hardware host audio                   # every input and output the OS lists
```

Headsets:

```sh
agent-hardware plug headset                 # -> hs1; --via bluetooth for earbuds
agent-hardware feed hs1 ./caller.wav        # what its microphone hears
agent-hardware record hs1                   # what the host plays to its earphones
agent-hardware hold hs1 hook                # off hook: take the call
agent-hardware press hs1 mute               # the phone mute button; or flash, volume-up,
                                            # volume-down, play-pause
agent-hardware release hs1 hook             # back on hook: hang up
agent-hardware get hs1                      # observed.leds: off_hook, ring, mute, hold
```

A headset is one USB device, so apps pair its microphone with its speaker and take its
buttons as call controls. The hook switch is a level: held is off hook. `--default` is not
offered for headsets, because a default sound device has one direction.

Feeding a file needs `ffmpeg` on the PATH. The built-in patterns and sounds don't need it.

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

agent-hardware plug gamepad --battery           # a gamepad with its own battery
agent-hardware plug gamepad --model dualsense   # a DualSense: motion, touchpad, lightbar, battery
agent-hardware battery pad1 15 --plugged        # its charge, charging on its cable
agent-hardware plug headset --battery           # a headset can have one too
```

Printing:

```sh
agent-hardware plug printer                     # the OS adds a print queue for it
agent-hardware wait prn1 --until observed.jobs=1 --timeout-ms 60000   # an app printed
agent-hardware jobs prn1 --out ./printed        # each job as received, and raster pages as PNG
agent-hardware printer prn1 out-of-paper        # jam, offline, toner-low; ready clears them
```

`jobs` lists every job: its id, name, user, format, pages, size and state. `--job <id>` picks
one. `--out` saves each job as `job-<id>.<ext>`, byte for byte as the host sent it. What it
converts:

- PWG Raster (`image/pwg-raster`) and Apple Raster (`image/urf`) pages are also saved as
  `job-<id>-page-<n>.png`. These are what CUPS's driverless queues send.
- PDF, PostScript and PCL are saved as they came, and are not rendered. Windows's IPP class
  driver sends PDF. A PDF's page count is counted from its page objects, so it can be wrong for
  unusual files.

While the printer is stopped (out of paper, jammed or offline), a job it gets waits as
`processing-stopped`. It completes when `printer prn1 ready` clears the condition. The host
sees the conditions as IPP's `printer-state-reasons` and the USB port status.

3D printing:

```sh
agent-hardware plug printer3d                   # a Marlin printer on a serial port: os.tty_nodes, os.com_ports
agent-hardware plug printer3d --via network     # a print server for slicers: os.url and os.api_key
agent-hardware printer3d p3d1 speed=1000        # 1000 printer seconds in one; 1 is real time
agent-hardware wait p3d1 --until observed.print.state=completed --timeout-ms 600000
agent-hardware jobs p3d1 --out ./printed        # each print's G-code, and a picture of what it laid
agent-hardware printer3d p3d1 out-of-filament   # door-open, jam, thermal-runaway, offline; ready clears them
agent-hardware printer3d p3d1 pause             # resume, cancel: the printer's own buttons
```

Print to it in one of two ways:

- **Over the serial port**, as Pronterface, Cura and OctoPrint do. The printer answers as Marlin
  does: `ok` for each line, temperatures, checksums and resends, pauses, and printing from its
  SD card. Any baud rate works over USB; use 115200 on macOS.
- **Over the network**, as PrusaSlicer and OrcaSlicer do. Add a physical printer of host type
  OctoPrint, with the `url` and `api_key` that `get` shows. The server is on 127.0.0.1 only. It
  takes sliced G-code (`.gcode`, `.gco`, `.g`), and refuses a model such as a `.3mf` or `.stl`
  with status 415, as OctoPrint does. A slicer turns a model into G-code. Binary G-code
  (`.bgcode`), which Prusa's own profiles export, is refused too: turn off "Supports binary
  G-code" in the slicer's printer settings.

`jobs` lists every print: its name, state, lines, layers, size, filament and printer time.
`size_mm` is measured to the middle of the outer lines, so a part is about a line's width larger.
It is the model's alone where the slicer's comments tell it from the skirt and supports
(`size_of` says `model`). Hosts strip comments as they send, so a print over serial is measured
whole. `--out` saves each print as `print-<id>.gcode`, and draws what it laid as
`print-<id>.png`: from the front and above, and straight down on the bed.

- Out of filament or with the door open, a print pauses until the condition is cleared, and the
  host is told.
- A jam is not noticed, as on most printers: the print goes on and lays nothing.
  `not_laid.jammed_mm` counts what is missing.
- `thermal-runaway` halts the printer and `offline` cuts its power. Either loses the print.
  `ready` starts the printer again. It also does after a host's emergency stop (M112).

The print space is 220 x 220 x 250 mm. `printer3d p3d1 volume=256x256x256` changes it. The
simulation has no acceleration, so prints take somewhat less printer time than a slicer
estimates (3 to 6% in PrusaSlicer), and it does not know if a part would warp, sag or come loose.

Scanning:

```sh
agent-hardware plug scanner                     # an eSCL scanner; plug printer --scanner for both in one
agent-hardware load scan1 ./letter.pdf          # on the glass (a PDF's first page; PNG, JPEG, test-page, blank)
agent-hardware load scan1 ./a.pdf ./b.png --adf # stacked in the document feeder, first on top
agent-hardware wait scan1 --until observed.scans=1 --timeout-ms 60000   # an app scanned
agent-hardware scans scan1 --out ./scanned      # each page as the host got it
agent-hardware scanner scan1 jam                # cover-open, offline; ready clears them
```

The scanner is an eSCL scanner (Mopria's driverless scan protocol) behind IPP-over-USB
interfaces, like a USB multifunction printer's. Windows 11 makes a WIA scanner of it, and on
Linux ipp-usb and sane-airscan reach it. It starts with a test page on the glass: colour bars,
grey steps, an inch grid and corner marks. A page on the glass stays there; pages in the
feeder are used up, and an empty feeder refuses a scan. A picture fills as much of the glass
as it can, keeping its shape, and a PDF page keeps its own size.

Each page is rendered when the host fetches it, as the host asked: 75 to 600 dpi, in colour,
grey or black and white, cut to its region, as JPEG, PNG or PDF. `scans` lists each scan with
those settings and the pages delivered. `--out` saves each page as
`scan-<id>-page-<n>.<ext>`, byte for byte as the host got it.

A jam or an open cover stops the feeder, and the glass still scans. Offline stops both. The
host sees them in the scanner's eSCL status. On a multifunction printer, `printer` and
`scanner` set their own conditions, and `get` shows the scanner under `observed.scanner`.

MIDI:

```sh
agent-hardware plug midi --ports 2              # a USB MIDI interface with two ports each way
agent-hardware midi midi1 note-on C4 --velocity 90   # into the host: what a DAW hears
agent-hardware midi midi1 cc 64 127 --channel 2      # a sustain pedal, on channel 2
agent-hardware midi midi1 sysex 7e 7f 06 01 --port 2 # F0 and F7 are added
agent-hardware play midi1 "C4 E4 G4 C4+E4+G4:1000" --ms 250   # notes in time; r is a rest
agent-hardware release midi1                    # note-off for every note still held
agent-hardware expect midi1 "note-on A4"        # out of the host: wait for what the app sent
agent-hardware read midi1 --wait-ms 500         # every message since the last read
```

`midi` sends one message per command: `note-on`, `note-off`, `cc`, `program`, `bend` (-8192
to 8191), `aftertouch` (channel pressure, or poly pressure with a note), `sysex`, the system
common and real-time messages (`clock`, `start`, `stop`, `song-position` and others), and
`raw` for whole messages written as hex bytes. Notes are names (`C4` is 60, `F#3`, `Bb5`) or
numbers. Channels are 1 to 16 and ports are 1 to `--ports`; both default to 1.

A `play` score is steps separated by spaces. `+` joins the notes of a chord, `@` gives a note
its velocity and `:` gives a step its length in milliseconds, which is `--ms` otherwise. Each
note is let go at the end of its step.

What the host sends is decoded into messages, with running status and SysEx split across
packets put back together. `read` and `expect` work as for serial ports. `expect` matches a
line such as `note-on E4 100 channel=2` or `sysex f0 7d 01 f7`, and `--regex` takes a
pattern. `get` shows the notes held, the last messages and the counts both ways.

It is a USB MIDI 1.0 device (USB Device Class Definition for MIDI Devices 1.0), so it carries
MIDI 1.0 messages. On macOS it is CoreMIDI virtual ports, which carry the same messages.
MIDI 2.0 and its Universal MIDI Packets are not offered.

Network adapters:

```sh
agent-hardware plug network                     # -> net1, on a network of its own
agent-hardware plug network --vm vm1            # in a guest, where it is the default route
agent-hardware network net1 host api            # api and api.net1.test resolve, to .10
agent-hardware network net1 dns cdn.example.com nxdomain   # or servfail, timeout, addresses
agent-hardware network net1 dns mail.example.com mx 10 mx1.example.com   # or cname, txt, srv
agent-hardware network net1 portal open         # under --portal; or closed
agent-hardware network net1 http http://api/v1/* --body-file ./users.json --header Access-Control-Allow-Origin:*
agent-hardware network net1 http http://api/slow --status 503 --delay 2000
agent-hardware network net1 flow api:443 drop   # allow | refuse | drop | reset-after=<bytes>; * or any, a name, an IP, a CIDR
agent-hardware network net1 latency=300 jitter=50 loss=2 rate=1mbit
agent-hardware network net1 down                # the cable pulled; up plugs it back
agent-hardware network net1 ready               # clears every condition
agent-hardware record net1                      # capture the cable, both ways
agent-hardware record net1 --stop --out /tmp/net1.pcapng
agent-hardware expect net1 "flow tcp 198.18.0.10:443"   # wait until the app connects there
```

It is a USB Ethernet adapter (USB CDC NCM 1.0). On macOS, which has no USB/IP client, it is
a packet tunnel (`--via tunnel`), below. The network at the other end of its cable
is the daemon's. A gateway at `.1` answers DHCP (leases from `.100`), ARP, ping, IPv6 router
and neighbour discovery on a ULA /64, and DNS. Fake hosts answer plain HTTP from the routes
the agent sets. By default nothing goes past it. `--internet nat` puts the internet behind
it, through the daemon's own sockets.

`--route` says what the host takes from the network:

- `link`, the default on this computer: its addresses only. The computer's own traffic and
  DNS stay as they were.
- `domain`: the DNS server too, with the search domain `<id>.test`. Windows asks every
  adapter's DNS server for every name, so `get` then lists all the names the computer looks
  up. Names outside `<id>.test` that no `host` or `dns` gave are answered REFUSED, and
  Windows takes the real network's answer.
- `default`: the default route too. It is the default in a VM. On this computer it is
  DISRUPTIVE without `--allow-default-route`, because the computer's own traffic would go to
  the adapter, to a network with no internet unless it has `--internet nat`.

`--internet nat` relays what the rules let through to addresses that are not the network's
own: TCP and UDP out through the daemon's own sockets, as slirp and passt do. The far side
ends the host's TCP itself, so the link's conditions and the rules (`drop`, `refuse`,
`reset-after`) apply to the internet too, and a connection the far end refuses is reset.
DNS for names the network does not answer goes to the DNS servers this computer used before
the plug, as it came, so every record type works; an answer too large for a datagram comes
truncated, and the host asks again over TCP, which the gateway answers too. Flows to this
computer's loopback, link-local, multicast or broadcast addresses do not go out. A ping to
anywhere else is answered by the far
side itself, since unprivileged ICMP sockets are not to be had everywhere. On this computer
with `--route default`, the NAT's sockets are pinned to the interface that held the default
route before the plug, so they do not go into the adapter: SO_BINDTODEVICE on Linux,
IP_UNICAST_IF on Windows, IP_BOUND_IF on macOS. `observed.uplink` shows the interface it is
pinned to, the DNS servers, the open TCP connections and UDP flows, and `looped`, those that
went into the adapter all the same and were closed. In a guest, nothing needs pinning. When
the interface it is pinned to has no IPv6, an IPv6 flow is unreachable, and the network
offers no IPv6 default router, as a router with IPv4-only internet does not.

The subnet is the first /24 of 198.18.0.0/15 (RFC 2544's test range) that the host does not
route already. `--subnet` picks one, a /16 to a /24. `--ip v4|v6|dual` (default dual),
`--mac` and `--seed` (which frames `loss=` drops) are fixed at plug too.

`--metered` adds DHCP option 43 with `ANDROID_METERED`, as a phone's hotspot does.
NetworkManager then treats the network as metered (`nmcli` shows `GENERAL.METERED: yes`).
Windows ignores it and rates the network Unrestricted, as any wired one.

`--portal` puts a captive portal in front of the network, as a café's or a hotel's, closed at
first. Its DNS answers the OSes' connectivity checks (Windows' `www.msftconnecttest.com`,
`captive.apple.com`, Android's `connectivitycheck.gstatic.com`, NetworkManager's
`nmcheck.gnome.org` and `connectivity-check.ubuntu.com`, Firefox's
`detectportal.firefox.com`, and others) and `portal.<id>.test` with the gateway. DHCP option
114 and the router advertisement's option 37 point to its API (RFC 8910). While it is closed,
every plain-HTTP request is redirected (302) to `http://portal.<id>.test/`, and every other
flow is refused. The page has an Accept button, which opens the portal as a user would.
`network <id> portal open` and `portal closed` set it, and forget what the host accepted.
Once it is open, each check gets the answer its OS expects, even with no internet behind the
network, and flows follow the rules. Under `--route link` the host has no name for it, so its
URL is the gateway's address. `observed.portal` has its `state`, `accepted_by_host` and
`url`, and its requests are in `observed.http` with the route `portal`.

Under `--route default` on Windows 11, NCSI finds the portal ("Hotspot detected") and opens
the default browser at `http://www.msftconnecttest.com/redirect`. Whether that page reaches
the portal depends on the browser: Chrome's "always use secure connections" stops at a
warning, and on a computer with another network up, Chrome may resolve the name through
that network and never see the portal. In a Windows 11 guest whose own network is down, the
browser that Windows opens, Edge, reaches the portal, and its Accept button puts Windows online.

In a Windows guest, `--route default` adds a default route beside the guest's own, and Windows
gives both the same metric. It then sends some destinations through one and some through the
other. For all of the guest's traffic to go through the adapter, disable the guest's own
network card. `link` and `domain` leave the guest's traffic on its own card.

`host` adds a name the network's DNS answers, under its domain too. Without addresses it
gets the next free one from `.10`, and one on the IPv6 prefix. `dns` overrides what a name
answers. `timeout` sends no answer. `dns <name> cname <name>`, `txt <text>...` (each word a
record), `mx <preference> <name>...` and `srv <priority> <weight> <port> <name>...` give the
name records of that kind, replacing only that kind's earlier ones; addresses are a kind
too. A CNAME stands alone, and comes with its target's records when the network has
them (a `dns` rule or a fake host).

`expect net1 <pattern>` waits until the host does something on the network whose line
matches: `dns A api.net1.test -> 198.18.0.10`, `flow tcp 198.18.0.10:443 (api) refused`,
`http GET http://api/x -> 200`. It ignores case, or takes a regular expression with
`--regex`, and consumes through the match, as for MIDI. Each query, flow and request is one
event, a repeat too, and the far side keeps the last 1024 not consumed.
`observed.events` counts them.

`http <url>` makes a fake host answer plain HTTP at that URL: `http://<host>[:port]/<path>`,
where the host is a fake host's name or one of its addresses. A path ending in `*` matches
every path that starts with what comes before it. `--status` (default 200), `--body` or
`--body-file` (at most 16 MiB), `--type` (the content type; by default from the file's
extension, or text), `--header <name>:<value>` (repeatable) and `--delay <ms>` set the
answer. A route for the same URL replaces the old one. A request no route matches gets 404.
HEAD gets the headers. The far side ends the TCP connection itself (smoltcp), so the host
sees a real peer that retransmits and closes properly, through the link's conditions.
`https://` is refused: a fake host has no certificate it could honestly present. A web page
can read an answer only if the route allows it, as a real API must: add
`--header Access-Control-Allow-Origin:*`.

`flow` decides what happens to a TCP connection, a UDP datagram or a ping. The newest rule
that matches wins. `drop` answers nothing, so the app waits for its timeout. `refuse`
answers with a TCP reset, or port unreachable for UDP. `allow` lets it reach whatever listens
there: an HTTP route's port, or else it is refused as a closed port is. `reset-after=<bytes>`
lets a connection work until the host has acknowledged that many bytes, then resets it, a
quarter second later so the app has read them: a download that breaks partway. With no
rule, a port an HTTP route listens on connects, the gateway's and fake hosts' other ports
refuse, and an address off the network gets ICMP unreachable, or goes out under
`--internet nat`. There, a connection's outcome is the far end's: `connected`, `refused`,
`unreachable` or `timeout`, and a UDP datagram's is `relayed`. An address on the subnet
that no host has gets no ARP answer, as on a real network. A DNS name nobody gave is NXDOMAIN
under `<id>.test`, and under `--route default`, where the network is all the DNS there is.
Elsewhere it is REFUSED.

The conditions apply to every frame, each way. `latency` delays each way, so a round trip
takes twice as long. `jitter` varies it. `loss` drops a share of frames, ARP and neighbour
discovery included. `rate` paces frames at that many bits a second, and the host is told
that link speed. `down` pulls the cable: the host sees no carrier.

`get` shows the lease and what the host asked for in it (its host name, vendor class and
parameter list), the IPv6 addresses it claimed, the multicast groups it joined, the last DNS
queries and flows with the rule that decided each, the last HTTP requests with the status
and route that answered each (`observed.http`), the connections open (`connections`), and
frame counts both ways. On Linux,
`os.interfaces` is the interface's name (`enx` and the MAC, or `usb0` without udev's naming).
On Windows, `os.adapter` is the adapter as Windows lists it: its alias (`Ethernet 2`),
interface index, addresses, gateways and DNS servers. Windows' `UsbNcm` driver binds it.
`os.network` is the network Windows took it to be: its `name`, `id`, `category` (`public`,
`private`, `domain`), `first_seen_unix`, and `remembered`, whether Windows knew it from an
earlier plug. Windows knows a network by its default gateway's MAC, which follows the
subnet; under `--route link` and `domain` DHCP gives no router, so the network is the
shared "Unidentified network".
`record` captures every frame in both directions as pcapng, which Wireshark reads. A
capture keeps its last 64 MiB.

Bluetooth adapters:

```sh
agent-hardware plug bluetooth                   # -> bt1; the host's Bluetooth stack takes it
agent-hardware plug bluetooth --vm vm1          # in a guest
agent-hardware get bt1                          # what the host set: name, scanning, pairing modes
```

It is a USB Bluetooth adapter (Bluetooth Core 5.4, Vol 4 Part B: HCI over USB), whose
controller is the daemon's. It says it is a Bluetooth 4.2 dual-mode controller, with legacy
advertising, and its company identifier is 0xFFFF, the one the Bluetooth SIG keeps for
testing. Its public address comes from its serial, so the same id in the same session gets the
same address each time. `os.address` shows it. On Linux, `btusb` binds it and BlueZ powers it
on; `os.controllers` is its name, `hci0`. On Windows, BthUSB binds it.

The Bluetooth devices the session plugged are in range of it (see below). A scan finds the
BLE ones, and an inquiry finds the Classic ones, such as a serial port. `observed` shows what the host set the controller to: its `name` and
`class_of_device`, `inquiry_scan` and `page_scan` (discoverable and connectable),
`simple_pairing`, `le`, whether it is `inquiring`, `le_scanning` or `advertising`, the
`random_address` it scans from, how many `resets` and `commands` it had, and
`unknown_commands`, any command it does not know.

Windows' Bluetooth stack uses one radio at a time. On a Windows computer that has a radio
already, `plug bluetooth` is DISRUPTIVE: the adapter would go unused, and could unsettle the
devices paired to the radio there. Plug it into a VM instead.

`uart` is Nordic's UART Service (`6e400001-b5a3-f393-e0a9-e50e24dcca9e`), which many devices
carry serial data over. The host writes to its RX characteristic (`…0002`), with or without a
response, and `observed.written` shows the last write; `ble <id> notify <TX uuid> <hex>`
(`…0003`) sends data back.

Unplugging an adapter unplugs its peripherals too, and `unplugged` lists them all.

BLE peripherals:

```sh
agent-hardware plug ble                         # -> ble1, a heart rate sensor, in range of bt1
agent-hardware plug ble --gatt battery          # a preset: heart-rate (default), battery, thermometer, uart
agent-hardware plug ble --gatt ./thermo.json    # services of your own
agent-hardware plug ble --adapter bt2           # with more than one adapter, which one
agent-hardware get ble1                         # its address, what it advertises, whether a scan found it
```

A BLE peripheral is not attached to the computer. It is on the air, in range of one of the
session's Bluetooth adapters, whose controller reports it to the host's scans. Without an
adapter, `plug ble` fails with NO_ADAPTER, whose `fix` is `agent-hardware plug bluetooth`.
`--adapter` names the adapter, and can be left out when the session has only one. A
peripheral in range of an adapter in a guest is in range of that guest.

It advertises every 100 ms from a random static address, made from its serial, so the same id
in the same session gets the same address each time. Its advertising data holds its flags, its
service UUIDs, its appearance and its manufacturer data. Its scan response holds its name, so
an active scan gets it and a passive one does not. Its name is `--name`, or else the name in
its GATT file or preset. `os` shows its `address`, its `adapter`, and the `advertising_data`
and `scan_response` bytes, and its `services` with each characteristic's handle. `observed`
shows its `rssi` (-50 dBm), whether a scan has `discovered` it, and how many advertising
reports the host had (`reports_delivered`).

A GATT file names the services:

```json
{
  "name": "Lab Thermo",
  "appearance": "0x0300",
  "advertise": { "services": ["1809"], "manufacturer": "ffff:0102" },
  "services": [
    { "uuid": "1809", "characteristics": [
      { "uuid": "2a1c", "properties": ["indicate"], "value": "00 6e 01 00 ff" }
    ] },
    { "uuid": "12345678-1234-5678-9abc-def012345678", "characteristics": [
      { "uuid": "12345679-1234-5678-9abc-def012345678", "properties": ["read", "write"], "value": "00",
        "security": "encryption" }
    ] }
  ]
}
```

- Every field is optional. UUIDs are 16-bit (`180d`), 32-bit or 128-bit.
- Properties are `read`, `write`, `write-without-response`, `notify` and `indicate`. A value is
  hex, at most 512 bytes. A host writes one longer than a packet in parts, as BlueZ and Windows
  do by themselves.
- `security` is what the link must be for the host to read or write the value, or to
  subscribe: `none` (the default), `encryption`, or `authentication`, an encrypted link whose
  key was had by passkey entry or numeric comparison, not Just Works. A peripheral whose
  characteristics need `authentication` needs an `--io` other than `none`, and is refused
  without one.
- A characteristic's `descriptors` are more of its descriptors, each a `uuid` and a hex
  `value`, which hosts read: `[{ "uuid": "2901", "value": "48656c6c6f" }]` gives it a
  User Description. The Client Characteristic Configuration (`2902`) is the peripheral's own,
  so a file may not name it.
- `advertise.services` defaults to every service, and `advertise.manufacturer` to company
  0xFFFF (testing) with the bytes `AH`.
- Generic Access (`1800`) and Generic Attribute (`1801`) are added for it, so a file may not
  name them.
- Advertising holds 31 bytes. A file that advertises more is refused with the bytes it would
  send. Two 128-bit UUIDs are already too many, so list fewer in `advertise.services`.

A host connects to it as an app or `bluetoothctl connect` does. The connection is made at its
next advertising event, within 100 ms, and it stops advertising while connected. Its GATT
server has Generic Access (its name and appearance), Generic Attribute (Service Changed),
Device Information (manufacturer "agent-hardware" and the firmware revision, the
agent-hardware version) unless the file has its own, and then the file's services. The handles
follow that order, so the same file gets the same handles each time. The ATT MTU goes up to
247.

While connected, `observed` also shows `connected`, the `mtu`, the `interval_ms` and
`supervision_timeout_ms` the host chose, the characteristics the host `subscribed` to (by
UUID: `notify` or `indicate`), and the last value the host `written` to each. A write needs the
`write` property, and a write without response `write-without-response`. A value the host
writes is read back until it is unplugged. Subscriptions end with the connection, unless the
peripheral has a bond with the host. The adapter's `observed.connections` lists its connected
peripherals. Unplugging a connected peripheral ends the connection as a device going out of
range does: the host sees a connection timeout.

A host pairs with it as `bluetoothctl pair` or an app's pairing request does, by LE Secure
Connections, or by legacy pairing with `--legacy`. How depends on `--io`, the input and output
the peripheral has, and on the host's (Core 5.4, Vol 3 Part H, Table 2.8):

| `--io` | The peripheral | With a host that has a keyboard and a display |
| --- | --- | --- |
| `none` (default) | has neither | Just Works: no one is asked anything |
| `display` | shows a passkey | the host's user types the passkey in `observed.pairing.passkey` |
| `yes-no` | shows a number and takes yes or no | numeric comparison: both show `observed.pairing.number`, and both confirm; legacy pairing has none, so the host types a passkey |
| `keyboard` | takes a passkey | the host shows a passkey, and the agent types it with `ble <id> passkey` |
| `keyboard-display` | has both | numeric comparison; legacy, the agent types the host's passkey |

The agent plays the peripheral's user with `ble`. A bonding host keeps the key, and the
peripheral keeps it until it is unplugged or told to `forget`, so the host encrypts its next
connections with it. While connected, `observed` shows whether the link is `encrypted`, and
if so whether it is `authenticated` and its `key_size`. `observed.pairing` shows:

- `io` and `secure_connections`, as plugged;
- `state`: `none`; `pairing`; `waiting-for-passkey` (type it with `ble <id> passkey`);
  `waiting-for-confirmation` (answer with `ble <id> confirm`); `waiting-for-encryption`;
  `waiting-for-keys`; `paired`; or `failed`, with its `failure`, such as
  `confirm-value-failed` (a wrong passkey) or `disconnected`;
- while pairing, the `method` (`just-works`, `passkey` or `numeric-comparison`), and the
  `passkey` or `number` the peripheral shows;
- `bonded`, and the `bond`: whether it is `authenticated`, by `secure_connections`, its
  `key_size`, and the `host`'s address;
- `pairings`, how many it completed.

A characteristic with a `security` it does not have is refused with the ATT error a real
device gives: Insufficient Authentication on an unencrypted link to a host with no bond, which
has BlueZ pair; Insufficient Encryption to a bonded host, which has BlueZ encrypt with its key;
and Insufficient Authentication on a link encrypted by Just Works when it needs
`authentication`. A host that encrypts with a key the peripheral does not have (after
`forget`, or a new plug) gets "PIN or Key Missing"; with a different key, the connection ends
with "MIC Failure", as a real link's does.

`ble` changes a peripheral while a host uses it. Each call is one command, and its envelope has
the `result` and the `device`:

```sh
agent-hardware ble ble1 set 2a38 02             # a new value, which the host reads from now on
agent-hardware ble ble1 notify 2a37 0048        # set it, then send it to the subscribed host
agent-hardware ble ble1 notify 2a37             # send the value it has
agent-hardware ble ble1 fail 2a38 read-not-permitted   # the host's reads and writes of it fail
agent-hardware ble ble1 fail 2a38 off
agent-hardware ble ble1 advertise off           # or on
agent-hardware ble ble1 rssi -80                # what scans report, -127 to 20 dBm
agent-hardware ble ble1 range out               # gone: the connection times out; range in brings it back
agent-hardware ble ble1 disconnect              # the peripheral ends the connection
agent-hardware ble ble1 pair                    # ask the host to pair, or to encrypt with its bond
agent-hardware ble ble1 passkey 012345          # type the passkey the host shows
agent-hardware ble ble1 confirm yes             # the number matches; no fails the pairing
agent-hardware ble ble1 forget                  # drop the bond, as a device reset does
```

- A characteristic is named by its UUID. Where several services have a characteristic of that
  UUID, as two Battery services each have a Battery Level, it is named `<service>/<uuid>`
  (`180f/2a19`), and `observed` names it so too. Where one service has several, as a HID
  service has a Report for each report, the second is `<service>/<uuid>#2` (`1812/2a4d#2`),
  counting from 1 in handle order. A bare UUID that matches several is INVALID_ARGS, and its
  `details.characteristics` lists the names.
- Values are hex, at most 512 bytes. A notification is cut to the ATT MTU less 3.
- `notify` sends a notification, or an indication, as the host subscribed. `result.sent` is
  `notification` or `indication`. When nothing can be sent, it is null and `result.why` says
  why: no host is connected, the host has not subscribed, or it has not confirmed the last
  indication. The value is set all the same. A characteristic with neither property is
  refused.
- `fail` takes `read-not-permitted`, `write-not-permitted`, `insufficient-authentication`,
  `insufficient-authorization`, `insufficient-encryption`, `request-not-supported`,
  `unlikely-error`, `insufficient-resources`, or a code in hex, such as an application error
  (`80` to `9f`). BlueZ answers an authentication or encryption error by pairing. To test a
  characteristic that needs pairing, give it a `security` in the file instead.
- `disconnect` with no host connected is INVALID_ARGS. The host sees "Remote User Terminated
  Connection".
- `pair` sends a Security Request. With no host connected, it is INVALID_ARGS. `passkey` and
  `confirm` are INVALID_ARGS when no pairing waits for them, and the message says what it
  waits for. `result.forgot` says whether there was a bond.
- `observed` adds `in_range`, the characteristics that are `failing`, `notifications_sent`
  and `indications_confirmed`.

Displays:

```sh
agent-hardware plug display --size 2560x1440 --position right-of:primary
agent-hardware configure display1 --primary
agent-hardware host displays                    # every display: where, its mode, which are yours
agent-hardware screenshot display1 --out ./screen.png --settle-ms 500
agent-hardware record display1                  # start filming what it shows
agent-hardware record display1 --stop --out ./screen.mp4
```


### Bluetooth keyboards and mice

```sh
agent-hardware plug keyboard --via bluetooth    # -> kbd1, a BLE keyboard in range of bt1
agent-hardware plug mouse --via bluetooth       # a BLE mouse; --absolute too
agent-hardware type kbd1 "hello"                # once a host has paired and subscribed
```

A keyboard or mouse plugged `--via bluetooth` is a BLE peripheral with the HID service (HID
over GATT Profile 1.0, HID Service 1.0), as a Bluetooth keyboard or mouse is. Its reports and
report descriptor are the USB device's, with report ID 1 in the descriptor, so `type`, `press`, `hold`, `move`, `click` and
`scroll` send the same reports, as notifications of its input Report. It takes `--adapter`,
`--io` and `--legacy` as `plug ble` does, and `ble <id>` changes it as it changes any
peripheral. Its GATT server has:

- the HID service (`1812`): the Report Map, HID Information, the HID Control Point, the input
  Report, and for a keyboard the output Report the host writes its LEDs to. Each needs an
  encrypted link, as HOGP asks, so a host pairs before it uses them;
- a Battery service (`180f`) at 100%, which `ble kbd1 notify 2a19 32` changes to 50%. So
  `--battery` is refused;
- Device Information with its PnP ID: the USB device's vendor and product ids.

It advertises the HID service and the keyboard or mouse appearance, so a host's Bluetooth
settings show it as one. A host pairs with it as with any peripheral (`bluetoothctl pair`).
BlueZ then makes it an input device through uhid, with bus `0005` (Bluetooth) in
`/proc/bus/input/devices`.

Input waits for a host: until one is connected and subscribed to the input Report, `type` and
the rest fail with NOT_CONNECTED, and nothing is sent. `observed` shows the peripheral's
`connected`, `encrypted` and `subscribed`. A keyboard's `observed.output_report` is the last
output report the host wrote, and `observed.leds` reads it as a USB keyboard's `leds` does.

### Bluetooth serial ports

```sh
agent-hardware plug serial --via bluetooth      # -> serial1, a Classic device in range of bt1
agent-hardware expect serial1 "AT\r"            # once a host has opened its RFCOMM channel
agent-hardware send serial1 "OK\r\n"
```

A serial port plugged `--via bluetooth` is a Bluetooth Classic (BR/EDR) device with the
Serial Port Profile, as a Bluetooth module such as an HC-05 is. It is a serial port in every
other way: `send`, `read`, `expect` and `signal` work on it as on a USB one.

- An inquiry finds it, with its name, its class (uncategorised) and the Serial Port service in
  its extended inquiry response.
- A host pairs with it by Secure Simple Pairing: Just Works, numeric comparison or passkey
  entry, as `--io` and the host's own capabilities choose. `ble serial1 passkey`, `confirm`,
  `pair` and `forget` act as they do on a BLE peripheral, and `observed.pairing` says what it
  waits for. Legacy PIN pairing is not offered, so `--legacy` is refused.
- Its SDP server has one record, the Serial Port service on RFCOMM channel 1. So
  `sdptool browse` and a host's own service search find it.
- A host opens the channel over an encrypted link, as `rfcomm connect` or an RFCOMM socket
  does. What the host writes lands in the port's buffer, and `send` goes back as the host's
  credits allow. Windows gives credits even while no program reads the COM port, and drops what
  its buffer cannot hold, without an error. Have the app read before you send more than a few
  kilobytes.
- `signal serial1 dcd dsr ri` sets the modem lines the host sees, and `signal serial1 break`
  sends a break. `observed.rfcomm` shows the host's own `dtr` and `rts`, whether the channel is
  `connected`, and the bytes `pending` for want of credits.
- `ble serial1 advertise off` makes it undiscoverable, and `rssi`, `range` and `disconnect`
  work as on a BLE peripheral. `set`, `notify` and `fail` are refused: it has no GATT.

`observed` shows whether it was `discovered`, whether it is `connected`, `encrypted` and
`authenticated`, its `rssi`, how many `sdp_requests` it answered, and its port's `received`
and `unread` bytes.

### Bluetooth earbuds

```sh
agent-hardware plug headset --via bluetooth     # -> hs1, earbuds in range of bt1
agent-hardware record hs1                       # once a host has connected them...
agent-hardware record hs1 --stop --out ./played.wav
agent-hardware press hs1 play-pause             # or volume-up, volume-down
agent-hardware feed hs1 tone:1000               # what the microphone hears in a call
agent-hardware press hs1 hook                   # answer, or hang up
agent-hardware battery hs1 40                   # plugged with --battery
agent-hardware wear hs1 out --side left         # plugged with --ear-detection
```

A headset plugged `--via bluetooth` is a pair of wireless earbuds: a Bluetooth Classic device
with the Advanced Audio Distribution Profile (A2DP), as a sink, AVRCP for its buttons and
volume, and the Hands-Free Profile (HFP) for calls. A host pairs with it and connects it as it
would any Bluetooth earbuds, plays to it, and makes calls through it.

- An inquiry finds it with its name, the class of a wearable headset, and its Audio Sink and
  remote control and Handsfree services. It pairs as a serial port `--via bluetooth` does, and takes
  `--adapter` and `--io`.
- It takes SBC, the codec every A2DP device has, at 44.1 or 48 kHz, in any channel mode, with a
  bitpool up to 53. `record` gets what the host plays, decoded, at 48 kHz in stereo, as a USB
  speaker's does. `observed.a2dp` shows the stream's `state` (`idle`, `configured`, `open`,
  `streaming`), the `codec` the host chose, and the SBC `frames` decoded.
- `press hs1 play-pause` sends AVRCP's PLAY while nothing streams and PAUSE while something
  does, as one-button earbuds do. `volume-up` and `volume-down` change the earbuds' own volume
  when the host keeps it there (absolute volume), and tell the host, whose volume follows.
  Otherwise they ask the host to change its volume. `observed.avrcp.volume` is the volume the
  host set, in percent. Buttons fail with NOT_CONNECTED until a host has connected AVRCP.
- As a hands-free unit, they set up HFP's service level connection when the host opens it, as
  earbuds do. `observed.hfp` shows its `state`, the host's call `indicators`, the speaker and
  microphone gains the host set, `rings`, and the `caller` of an incoming call. In a call, the
  host's voice link carries 8 kHz voice (CVSD) both ways: `record` gets the call's audio,
  resampled to 48 kHz, and the microphone hears what `feed` gives it, as a USB headset's does.
  `observed.hfp.voice` shows whether the link is up.
- `press hs1 hook` answers an incoming call; in a call, its release hangs up, and with no
  call, it redials. `hold hs1 hook` keeps the call going until `release`. `mute` mutes the
  microphone, and `flash` swaps an active and a held call. In a call, `volume-up` and
  `volume-down` step the call's speaker gain. These fail with NOT_CONNECTED until the host has
  connected HFP. `get` shows the `leds`: off hook in a call, ring while a call comes in, mute.
  A host with no telephony behind it answers hook and flash with ERROR, which
  `observed.hfp.refused` shows.
- With `--battery`, they report their charge to the host over HFP: by the Battery Level HF
  indicator where the host has HF indicators, as BlueZ does, and else by Apple's
  `AT+IPHONEACCEV`. `battery hs1 <percent>` changes it.
- With `--ear-detection`, they know where each earbud is and tell the host. `wear hs1
  in|out|case` moves both, and `--side left|right` moves one. Both start in the ears, and
  `state.wear` shows them. No Bluetooth profile has this, so they speak AirPods' protocol: a
  host that knows AirPods takes them for AirPods. They answer its handshake and send their
  name, ear detection and battery, and nothing else AirPods do, such as noise control. Their
  model and maker read `agent-hardware`. The host decides
  what to do, such as pausing what plays. `observed.ear_detection` shows whether it asked to
  be told (`notifying`), the messages `sent`, and the opcodes it sent that got no answer
  (`unanswered`).
- `ble hs1` changes what the host hears of them, as for a serial port.

## Backends

`--via` picks how a device is made. `status` lists the backends that work on the host. For
those that don't, it gives the fix. Without `--via`, a device gets the most faithful backend
available.

### Linux

`--via usb` is the default when it is available. With it, the device is an emulated USB
device. The kernel enumerates it on a virtual host controller (vhci-hcd). Then the kernel binds
its own driver: `usbhid`, `hid-multitouch`, `hid-sensor-hub`, `uvcvideo`, `snd-usb-audio`,
`usb-storage`, `cdc_acm`, `usblp`, `gud`, `cdc_ncm` or `btusb`. A MIDI device gets `snd-usb-audio` too. The smart card reader is driven by pcscd, and the
printer by ipp-usb and CUPS. So nothing above the controller can tell the device from hardware.

Lighter backends need less setup, or none:

| `--via` | Kinds | What it is |
|---|---|---|
| `uinput` | keyboard, mouse, gamepad, touchscreen, pen | a kernel input device. It reports itself as virtual |
| `pty` | serial, gps, printer3d | a pseudo-terminal, `/dev/pts/N`, like the ones socat makes. It has no modem lines |
| `pulse` | microphone, speaker | a virtual device in PipeWire or PulseAudio |
| `network` | printer3d | a print server on a localhost port, with OctoPrint's API |

`pty`, `pulse` and `network` need no setup, so they work in containers and under WSLg.

### Windows

`--via usb` works the same way, through usbip-win2's virtual host controller. Windows binds
its in-box class drivers. The lighter backends need nothing signed:

| `--via` | Kinds | What it is |
|---|---|---|
| `sendinput` | keyboard, mouse | input injected with `SendInput`. No device appears |
| `pointer` | touchscreen, pen | a synthetic pointer device (Windows 10 1809+). No device appears |
| `dshow` | camera | a DirectShow camera registered for the current user |
| `mf` | camera | a Windows 11 virtual camera every app sees |
| `cable` | microphone, speaker | an endpoint of an installed virtual audio cable such as VB-CABLE |
| `com0com` | serial, gps, printer3d | one end of a com0com null-modem pair |
| `idd` | display | a monitor on agent-hardware's own Indirect Display driver |
| `network` | printer3d | a print server on a localhost port, with OctoPrint's API |

Without usbip-win2, keyboards and mice fall back to `sendinput`, and touchscreens and pens
fall back to `pointer`. This is like Linux falling back to uinput. `plug` warns how their input
differs from a real device's.

### macOS

| `--via` | Kinds | What it is |
|---|---|---|
| `iohid` | keyboard, mouse, gamepad, touchscreen, pen, security-key, sensors, battery | a HID device. Needs a signed `AgentHardware.app`, which releases are |
| `cgevent` | keyboard, mouse | input posted into the event stream, where `iohid` is unavailable. Needs the Accessibility permission |
| `cmio` | camera | a camera extension. Needs a signed `AgentHardware.app` |
| `hal` | microphone, speaker, headset | an Audio Server Plug-in that `setup` installs. A headset's call buttons and battery are a HID device beside it, as `iohid` makes |
| `ifd` | smartcard | a reader of a reader driver that `setup` installs |
| `diskimage` | storage | a disk image attached as a removable disk |
| `cgvirtual` | display | a CoreGraphics virtual display. Needs the Screen Recording permission |
| `pty` | serial, gps, printer3d | a pseudo-terminal, `/dev/ttysNNN` |
| `coremidi` | midi | a CoreMIDI virtual source and destination for each port |
| `network` | printer, scanner | an IPP Everywhere printer or eSCL scanner on a localhost port, announced with Bonjour. Adding a printer's queue takes the `_lpadmin` group |
| `network` | printer3d | a print server on a localhost port, with OctoPrint's API |
| `tunnel` | network | a packet tunnel (a VPN, `utunN`) of agent-hardware's network extension. Needs a signed `AgentHardware.app` with Network Extensions |

[references/backends.md](skills/agent-hardware/references/backends.md) says what each
backend reports in `get`, and its limits.
[references/devices.md](skills/agent-hardware/references/devices.md) does the same for each
device, with its OS quirks.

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

With `--vm <name>`, the same USB device goes into the guest through QEMU's USB redirection.
The guest's own drivers bind it.

A VM is also the place for a device that would act on the host. For example, a critical
battery then makes the guest hibernate, not the host.

This is verified with Linux and Windows 11 guests, on Linux hosts under KVM and on Windows hosts
under WHPX. Every device works in a Windows guest except displays, for which Windows has no
driver. `plug` warns of that.

A Windows guest needs `--os windows`. It then gets hardware that Windows has drivers for: a
SATA disk, an Intel network card, and a serial port for the guest agent, with 4 GB of memory
unless `--memory` says otherwise. To install Windows, give it an empty image and the ISO:

```sh
qemu-img create -f qcow2 ./windows.qcow2 64G
agent-hardware vm start ./windows.qcow2 --os windows --persist --cdrom ./windows.iso --guest-agent ./qemu-ga-x86_64.msi
```

The seed disk then has an answer file, so the install asks nothing. It **wipes the image**,
accepts Windows' licence for you, and leaves an administrator `agent`, with no password,
signed in. `--user-data` replaces the answer file with your own. `--guest-agent` is the QEMU
guest agent's installer, which `vm wait` and `vm exec` need. The guest has a BIOS and no TPM,
so use an edition that takes that, such as Windows 11 IoT Enterprise LTSC. Once Windows is
installed, start the image with `--os windows`, and `--persist` to keep changes. Until an
evaluation edition has activated itself online, it says its licence has expired. This is
verified with Windows 11 IoT Enterprise LTSC 2024 under KVM, with `--guest-agent` too: the
guest answers `vm wait` about ten minutes after it starts, and `vm exec` runs programs there as
SYSTEM. The installed image also boots under WHPX on a Windows host.

The website's [unkernel page](https://gkurt.com/agent-hardware/unkernel) works in a browser. It
boots Linux compiled to WebAssembly in the tab and plugs the same USB devices into it. Its
guest has an `agent-hardware` command that runs a subset of these commands.

## Platform status

**Linux** (including WSL2) and **Windows 11**: every device works. Each was checked with
[agent-hardware-probe](crates/agent-hardware-probe/README.md) in Chrome or a native app.
The scanner is checked on Windows through WIA, and on Linux through
ipp-usb and sane-airscan's `scanimage`.

- On Linux, displays need the kernel's `gud` driver. WSL's kernel lacks it, so plug displays
  into a QEMU guest there.
- On Linux, apps print to the printer through CUPS and ipp-usb. WSL has neither until you
  install them. Without them, `/dev/usb/lp0` still takes raw jobs. ipp-usb detaches usblp
  from a printer it takes, as it does from a real one. So with ipp-usb running there is no
  `/dev/usb/lp0`, and `get` says why in `lp_note`.
- On Linux, apps scan through ipp-usb, SANE and sane-airscan. WSL has none of them until you
  install them (`setup --print` lists them). sane-airscan finds scanners through Avahi, which
  ipp-usb announces them to. Without Avahi, list the scanner in `/etc/sane.d/airscan.conf`.
- On Linux, the MIDI device is an ALSA rawmidi port, `/dev/snd/midiC<n>D0`, with one
  subdevice per port. Apps that use the ALSA sequencer (aconnect, most DAWs) also need the
  kernel's `snd-seq`, which WSL's lacks. There the rawmidi port is verified, and the
  sequencer is not.
- On Windows, `usbaudio.sys` binds the MIDI device and WinMM lists its ports. WinMM cuts a
  port name to 31 characters.
- On Linux, the network adapter is verified in an Ubuntu 24.04 guest, through
  systemd-networkd and resolved. WSL's `cdc_ncm` binds it too, but WSL leaves its interface
  down, and bringing it up takes root.
- On Linux, the Bluetooth adapter is verified in WSL, whose kernel has `btusb`: BlueZ 5.72
  powers it on and runs discovery on it, and its scans find BLE peripherals with their names,
  services, appearance, manufacturer data and RSSI. They connect to them, read them and
  receive their notifications, and so does BlueZ in an Ubuntu 24.04 guest.
- On Windows, the Bluetooth adapter is verified in a Windows 11 LTSC 2024 guest, with BLE
  peripherals, a keyboard, a mouse, a serial port, and earbuds with music and calls. Over
  usbip-win2 it is verified in such a guest too, with agent-hardware running inside it, also
  without administrator rights: every pairing method, BLE peripherals, a keyboard, a mouse, a
  serial port, music and calls. It is refused where the computer has a
  radio of its own.
- QEMU guests are verified on Linux hosts and on Windows hosts (WHPX).

**macOS**: every device works, with these limits:

- Keyboards, mice, gamepads, touchscreens, pens, security keys, sensors and batteries are HID
  devices (`iohid`), which macOS makes only for an app Apple has entitled. Releases are
  (npm, Homebrew and `AgentHardware.app`). A build of your own without the entitlement has
  only keyboards and mice, as posted input (`cgevent`).
- macOS has no touchscreen support and no sensor API, so a touchscreen or a sensor hub
  reaches only apps that read HID devices directly. It passes on no pen pressure or tilt. It
  takes the battery for a UPS.
- The `xbox360` and `switch2-pro` gamepad models are not HID devices, so they need a VM.
- A headset is a microphone, a speaker and a HID device with its call buttons and battery,
  all of one name.

The Bluetooth adapter and BLE peripherals do not work on a Mac itself. macOS has no USB/IP
client to plug the adapter into, and its Bluetooth stack takes no other controller. A guest
(`--vm`) should work, but on a Mac QEMU runs without hardware acceleration, and that is
untested.

The network adapter is a packet tunnel (`tunnel`) of agent-hardware's network extension, which
needs an `AgentHardware.app` built with Network Extensions (`build-app.sh --tunnel-profile`).
The first plug asks the user to allow its VPN configuration, once.
macOS shows it as a VPN, "agent-hardware network", not as Ethernet:

- There is no DHCP or router advertisement. The tunnel's settings give the host `.100` and
  `::100`, and map `--route` onto routes and DNS: `domain` sends only `<id>.test` names to
  the network's DNS server, and `default` sends every name and the default routes.
- macOS runs no captive-portal check on a VPN.
- `down` disconnects the VPN, and `up` connects it again.
- `--metered` and `--mac` are UNSUPPORTED.
- One tunnel runs at a time on the Mac. The first plug asks once to add the VPN
  configuration.
- When the daemon goes, the tunnel goes with it.
- A recording shows an Ethernet header on each packet, which the far side adds.

The printer and the scanner are network ones on a localhost port (`network`), which macOS
prints to and scans from driverless. Image Capture and Preview scan from the scanner. For the
printer, `plug` adds a print queue for it, which takes the `_lpadmin` group that every
admin has. Without it, the printer is announced with Bonjour, and `lp` prints to it, but apps
list no queue.

The 3D printer's serial port is a pseudo-terminal, which programs that look for USB serial ports
do not list: name its path (`os.tty_nodes`) instead. In OctoPrint that is "Additional serial
ports". Programs that set non-standard baud rates with macOS's own call (IOSSIOSPEED), as
pyserial does for 250000, fail on it, so use 115200. Slicers upload to it `--via network`.

The MIDI device is CoreMIDI virtual ports (`coremidi`), not a USB device. Apps list them as
they list an instrument's ports. A message sent while no app has the port open is lost, as
on a cable with nothing at its other end: there is no USB buffer to hold it.

Cameras need an `AgentHardware.app` signed with a provisioning profile. The notarized app
that releases ship has one.

## Cloud sandboxes

Cloud sandboxes for agents run your code on a kernel you can't change. Some are microVMs
whose kernel is built without module support, and others are containers or gVisor, where no
device module can be loaded at all. So what works depends on what the provider built in.

The chart sums the matrix up, with your own computer for comparison: how many of the 24 kinds
plug in on the computer itself, and how many only in a QEMU guest, with KVM or emulated.

![Which devices agent-hardware supports, by platform: how many of its 24 kinds plug in on the computer itself, and how many only in a VM](docs/images/platform-support.svg)

Each column is a group of features, by the kernel support it needs:

- **pty**: `serial`, `gps` and `printer3d` as a pseudo-terminal. It needs nothing from the
  kernel. The 3D printer's print server (`network`) works wherever `pty` does.
- **pulse**: `microphone` and `speaker` in PipeWire or PulseAudio. It needs no sound card,
  so it works on a kernel without sound support.
- **uinput**: `keyboard`, `mouse`, `gamepad`, `touchscreen` and `pen` as kernel input
  devices. It needs `uinput` and root once, for `setup`.
- **USB**: every kind as an emulated USB device. It needs `vhci-hcd`, and the class driver
  of each kind (`usbhid`, `uvcvideo`, `usb-storage`, `cdc_acm`, `usblp`, ...). The table's
  next two columns are the class drivers that are most often missing.
- **USB audio**: `microphone`, `speaker`, `headset` and `midi` over USB. They need
  `snd-usb-audio`, and MIDI's sequencer needs `snd-seq`.
- **Display**: `display`, which needs `gud`.
- **QEMU guest**: `vm start`, then `plug --vm`. Every kind works in the guest, because the
  guest runs its own kernel. Without `/dev/kvm` it is emulated, and it runs many times slower.

| Sandbox | Isolation | pty | pulse | uinput | USB | USB audio | Display | QEMU guest |
|---|---|---|---|---|---|---|---|---|
| GitHub Actions, `ubuntu-24.04` (x64) [^gha] | full VM, Ubuntu `linux-azure` 7.0 | yes | yes | yes | yes | no | yes | fast (KVM) |
| E2B [^e2b] | Firecracker, Linux 6.1 without modules | yes | yes | yes | no | no | no | emulated |
| Modal, gVisor runtime [^gvisor] | gVisor | yes | yes | no | no | no | no | emulated |
| Modal, VM runtime [^modalvm] | microVM, Linux 7.3 without module support | yes | yes | yes | no | no | no | emulated |
| Claude Code on the web [^ccweb] | Firecracker, Linux 6.18 without module support | yes | yes | no | no | no | no | emulated |
| Codex cloud, Replit, CodeSandbox, Google Cloud Shell [^container] | unprivileged container | yes | likely | no | no | no | no | emulated |
| Fly.io Machines [^fly] | microVM, Linux 6.12 without USB, uinput or sound | yes | yes | no | no | no | no | emulated |
| Fly.io Sprites [^sprites] | container in a Fly microVM, Linux 6.12 | yes | yes | no | no | no | no | emulated |
| Vercel Sandbox [^vercel] | Firecracker, Linux 6.18 with module loading off | yes | yes | no | no | no | no | emulated |
| Cloudflare Sandbox [^cloudflare] | microVM, Linux 6.18 without module support | yes | yes | no | no | no | no | fast (KVM) |
| Full VM with a stock Ubuntu cloud kernel [^cloudvm] | full VM, `linux-azure` or `linux-aws` | yes | yes | yes | yes | no | yes | where nested KVM is on |

"yes" in the GitHub Actions row is tested: this repository's CI runs every
[probe](crates/agent-hardware-probe/README.md) scenario there. "yes" and "no" in the E2B row
come from E2B's published kernel config. The Modal, Vercel, Fly.io (Machines and Sprites),
Cloudflare and Claude Code on the web rows were run: their kernels were read in a sandbox,
and agent-hardware 0.3.0 plugged a serial port, and passed a tone through a microphone and a
speaker. In Modal's VM runtime, a keyboard and a mouse were plugged over uinput too, and the
keys typed reached evdev. The other rows come from the providers' docs and from reports by
their users, as the notes say. "likely" means the feature needs only user space, but nobody
has run it there yet.

These sandboxes are unknown: Daytona, GitHub Codespaces, Ona (Gitpod),
Morph Cloud, Runloop, Northflank and Blaxel. Most are VMs with root, so a run of
`agent-hardware status` in one would settle its row.

To check a sandbox yourself, run `agent-hardware status`. It lists the backends that work, and
for those that don't, it says which module is missing. On a kernel that can't load modules,
its `fix` points to a QEMU guest. To see every option at once where the kernel exposes its
config:

```sh
zcat /proc/config.gz | grep -E 'CONFIG_(MODULES|INPUT_UINPUT|USBIP_VHCI_HCD|USB_HID|SND_USB_AUDIO|DRM_GUD|KVM)='
ls -l /dev/kvm /dev/uinput
```

Checked in December 2026. Providers change their kernels, so treat a row as a starting point.

[^gha]: Kernel `7.0.0-1020-azure`. The `probe-linux` CI job lists the modules it finds and
    runs every scenario. Ubuntu's `linux-azure` kernel is built without sound
    (`CONFIG_SOUND` is off), so USB audio can't work there. `pulse` still does. GitHub
    documents `/dev/kvm` on its x64 Linux runners. On the arm64 runners it is unreliable.
[^e2b]: E2B publishes its Firecracker kernel configs in
    [e2b-dev/fc-kernels](https://github.com/e2b-dev/fc-kernels). The 6.1 configs have
    `CONFIG_INPUT_UINPUT=y`, and no `CONFIG_MODULES`, `CONFIG_USB`, `CONFIG_SOUND`,
    `CONFIG_DRM` or `CONFIG_VIRTUALIZATION`. Its default user has passwordless sudo, so
    `sudo agent-hardware setup` can give it `/dev/uinput`.
[^gvisor]: gVisor implements its own kernel in user space. It has no device modules, and it
    can't use KVM ([gVisor compatibility](https://gvisor.dev/docs/user_guide/compatibility/)).
    It shows an empty `/proc/modules`. Modal runs as root, and PulseAudio refuses root unless
    it runs with `--system`, so run `pulse` as another user.
[^modalvm]: `Sandbox.create(runtime="vm")`. Kernel `7.3.4`, with no `/proc/modules`. It has
    `CONFIG_INPUT_UINPUT=y`, so `/dev/uinput` is there, and none of `CONFIG_USB_SUPPORT`,
    `CONFIG_SOUND` or `CONFIG_DRM`. It has `CONFIG_KVM`, but the CPU shows no `vmx` or `svm`,
    and there is no `/dev/kvm`. Modal offers nested virtualization to some Enterprise
    customers. It runs as root, so uinput needs no `setup`, and `pulse` runs as another user.
[^ccweb]: Kernel `6.18.44-fc-v1523`, in a Firecracker microVM on KVM, booted with
    `nomodule` and built without `CONFIG_MODULES`. Its config has no `CONFIG_INPUT_UINPUT`,
    `CONFIG_USB`, `CONFIG_SOUND` or `CONFIG_DRM`, and the vCPU shows no `vmx` or `svm`.
    `systemd-detect-virt` says `docker`, which is wrong. Sessions run as root, and PulseAudio
    isn't installed: installing it needs the environment to allow package registries. A
    user's report from October 2025 found a gVisor container instead, so this has changed.
[^container]: A container shares its host's kernel, and without privileges it can't load a
    module or create a device node. Codex cloud runs as root, but unprivileged. Replit gives no
    root. CodeSandbox runs a rootless container inside a Firecracker VM. Cloud Shell's
    container is unprivileged.
[^fly]: Kernel `6.12.119-fly`. It loads modules, but ships only NFS and block storage ones,
    and its config has no `CONFIG_USB_SUPPORT`, `CONFIG_INPUT_UINPUT` or `CONFIG_SOUND`, so
    no module could add them. It has `CONFIG_KVM`, but the CPU shows no `vmx`, and there is
    no `/dev/kvm`. A Machine runs as root, and PulseAudio refuses root unless it runs with
    `--system`, so run `pulse` as another user.
[^sprites]: The same `6.12.119-fly` kernel as a Machine, so the same gaps, with a container
    between your code and it: no `/lib/modules`, and no `CAP_SYS_MODULE`. You are the
    `sprite` user, with sudo. As on Vercel, apt can't run `gpgv` from its sandbox user, so
    `apt-get` needs `-o APT::Sandbox::User=root`.
[^vercel]: Kernel `6.18.56`, booted with `nomodule` and `kernel.modules_disabled=1`, so it
    loads no modules, and it ships none. Its config has no `CONFIG_INPUT_UINPUT`,
    `CONFIG_USB`, `CONFIG_SOUND`, `CONFIG_DRM` or `CONFIG_VIRTUALIZATION`. Sandboxes have
    sudo. The image has no `gpgv` that apt can run, so `apt-get` needs
    `-o APT::Sandbox::User=root` to verify Ubuntu's archive.
[^cloudflare]: Kernel `6.18.66-cloudflare-microvm`, booted with `nomodule`, with no
    `/proc/modules` and no `/proc/config.gz`. It has no `/dev/uinput`, USB bus, sound or DRM.
    It has `/dev/kvm`, with AMD's `svm`, and QEMU reports KVM enabled. A guest needs more
    memory than the default `lite` instance's 400 MB, so pick a larger instance type for
    `vm start`. Nobody has booted a guest there yet. The container runs as root, so run
    `pulse` as another user.
[^cloudvm]: For example an EC2, Azure or GCE VM. Ubuntu's 7.0 cloud kernels ship every module
    above in `linux-modules`, except sound. Older ones keep some in `linux-modules-extra`,
    which `agent-hardware install` offers. EC2 has nested virtualization on some Intel instance
    types, and on bare metal.

## Install

```sh
npm install -g agent-hardware --allow-scripts=agent-hardware
agent-hardware status
```

Bun, pnpm and Yarn install the same package. It carries the CLI for:

- Linux, x86_64 and arm64.
- Windows, x86_64 and arm64.
- Macs. There it is the notarized `AgentHardware.app`, universal for Apple silicon and Intel.

The Linux builds are static (musl), so they run on any distribution. That includes Alpine and
old glibc distributions.

On macOS and Linux, Homebrew installs the same builds, with no Node:

```sh
brew install gkurt/tap/agent-hardware
```

It is a cask on both. On macOS it puts `AgentHardware.app` in /Applications and links the CLI
inside it, whose entitlements need the bundle around it. `setup` then activates the
extensions from that copy. On Linux it links the static binary. Run `sudo agent-hardware
teardown` before `brew uninstall`: teardown removes the app from /Applications on macOS, and
brew then only unlinks it.

The package's install script links the native executable in place of the Node launcher. Calls
then skip Node. npm blocks install scripts unless they are allowed, and Bun blocks them unless
the package is trusted. Without the script, the launcher runs the executable. That is about
30 ms slower.

On another OS or CPU, the package still installs. So a project that lists it installs
everywhere. There, `agent-hardware` says there is no build for it and exits 1. Build from
source on those machines.

On Windows on Arm, the camera DLLs are Arm64. Windows loads a DLL only into a process of its
own architecture.

- The `dshow` camera loads into each app. So it appears in Arm64 apps, but not in x64 apps
  running under emulation.
- The `mf` camera is served by the Frame Server. So it should appear in both. This is untested
  on Arm hardware.

The third-party drivers that other backends use need Arm64 builds of their own. com0com
publishes none, so `com0com` is not available on Windows on Arm.

[Releases](https://github.com/gkurt/agent-hardware/releases) carry the same builds as
archives. They come with `checksums.txt`, build provenance, and an SBOM (`.cdx.json`, the crates
each archive is built from). Verify the provenance with `gh attestation verify <file> --repo
gkurt/agent-hardware`. Keep the Windows camera DLLs beside
the `.exe`. [CONTRIBUTING.md](CONTRIBUTING.md#build-from-source) says how to build from
source.

## Setup

Two commands get a machine ready, and they do different jobs:

- `install` installs other programs that some backends need, such as ffmpeg and QEMU. It uses
  the OS's package manager.
- `setup` makes agent-hardware's own changes to the machine, such as giving you access to the
  virtual device drivers. You run it once, and again after upgrading.

Both change the machine. So both take `--print`, which shows what they would do without doing
it.

1. See what is missing. This lists each program a backend needs, whether this machine has it,
   and how it would be installed. It changes nothing.

   ```sh
   agent-hardware install
   ```

2. Install the programs you need, by the names the list gives. `all` installs every missing
   one.

   ```sh
   sudo agent-hardware install ffmpeg qemu
   ```

   On Windows, leave out `sudo`, because winget asks for permission itself. Add `usbip-win2`
   to the names if you want devices plugged as real USB devices (`--via usb`).

3. Review what `setup` would do, then run it.

   ```sh
   agent-hardware setup --print
   sudo agent-hardware setup
   ```

   On Windows, run `setup` from an elevated PowerShell instead of with `sudo`.

The sections below say what `setup` does on each OS.

### Linux

`setup` does the following:

- It creates an `agent-hardware` group. The group has access to `/dev/uinput` and the USB/IP
  virtual host controller. It also has access to the nodes of agent-hardware's own devices, so
  their input and disks can be checked.
- It adds you to that group.
- It loads the `uinput` and `vhci-hcd` modules, now and at boot. A module built into the
  kernel needs no loading.
- Where pcscd's libccid is installed, it adds the smart card reader to libccid's list of
  readers. libccid drives only the readers it lists.
- It gives the group the printer's raw node, `/dev/usb/lpN`.

Rerun `setup` after upgrading.

Some kernels can't load modules at all, such as a Firecracker microVM's in a cloud sandbox.
Such a kernel is built without module support, or has switched loading off for good
(`kernel.modules_disabled`), or has no modules to load (no `/lib/modules/<release>`, as in
gVisor or a container). It has only the drivers built into it. When it has neither `uinput`
nor `vhci-hcd`, `setup` refuses before changing anything, and `status` and `install` say so
instead of suggesting `setup`. `pty` and `pulse` still work there. For every other kind, plug
the devices into a QEMU guest (see [Virtual machines](#virtual-machines)). Without
`/dev/kvm`, the guest is emulated, and it runs many times slower.

pcscd serves only users logged in at the machine. To use smart cards from WSL or SSH, run
`setup --pcsc`. It adds a polkit rule that lets the group use every reader from any session.
Running `setup` without `--pcsc` removes the rule.

Open a new shell afterwards. On WSL, run `wsl --terminate <distro>` from Windows.

### Windows

`install` uses winget for whatever has a package: usbip-win2, ffmpeg and QEMU. It uses dism
for the Windows Hypervisor Platform.

com0com has no package. Run `install com0com` elevated. It then does three things:

1. It downloads the signed 3.0.0.0 build from com0com's SourceForge project.
2. It checks the zip and its installer against SHA-256 hashes pinned in agent-hardware.
3. It runs the installer silently.

VB-CABLE's licence does not let another program install it. So `install` names its site
instead.

`setup` does the following:

- It wires a com0com pair for agent-hardware.
- It registers the `mf` camera's source DLL.
- It signs and installs the display driver, where it has been built. Releases do not include it:
  [drivers/idd](drivers/idd)`/build.ps1` builds it, and signing it needs the WDK. The display
  driver is user-mode, so it loads without test signing. `setup` trusts its test certificate.
- Once usbip-win2 or the display driver is there, it also installs the `agent-hardware-broker`
  service. The service attaches USB devices and creates displays for you. So agent-hardware
  itself never needs to run elevated.

Rerun `setup` after upgrading, so that the service runs the new build.

### macOS

`sudo agent-hardware setup` does the following:

- It copies `AgentHardware.app` to /Applications.
- It activates the app's camera extension, and its network extension and Ethernet driver
  where the app has them. `teardown` deactivates them, and forgets the network services and
  interface records macOS kept for the Ethernet adapters (`ethernet_services`). Its envelope reports each (`camera_extension`,
  `network_extension`, `ethernet_driver`). A new build of the Ethernet driver takes over
  from a running one at the next restart.
- It installs the audio plug-in and the smart card reader driver.
- It restarts macOS's smart card reader service if the driver changed, or if a reader is not
  listening. `card_readers_listening` says whether the readers listen afterwards. While they
  do not, `plug smartcard` fails with `BACKEND_UNAVAILABLE`.

Installing the audio plug-in restarts coreaudiod. That interrupts sound for a moment.

## Removing it

```sh
agent-hardware stop                        # unplug everything first
sudo agent-hardware teardown               # undo setup (Windows: elevated); --print to review
sudo agent-hardware uninstall all          # remove the packages install added (Windows: no sudo)
```

`install` records only the packages that were missing before it ran. So `uninstall` never
removes a package you already had. Run `uninstall` with no names to list them.

`teardown` removes what `setup` made. On Linux, that is the group, the rules and the libccid
entry. On Windows, it is the broker service, the com0com pair, the camera registration and the
display driver. `teardown` leaves test signing as it is.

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

Branch on `error.code`. Retry only when `error.disposition.retry` is `safe`. A
`BACKEND_UNAVAILABLE` error carries the `fix`. Every code is listed in
[SKILL.md](skills/agent-hardware/SKILL.md#output-and-errors).

## Sessions, history and scripting

Devices stay plugged in between commands. Each session has a daemon that holds them until you
unplug them or run `stop`. Use `--session <name>`, or set `AGENT_HARDWARE_SESSION`, to keep
separate sets of devices. Each set has its own daemon.

```sh
agent-hardware timeline                    # what the OS and you did, in order: {seq, ms, device, by, ...}
agent-hardware timeline kbd1 --since 42    # one device, after an earlier reply's next
agent-hardware wait kbd1 --until observed.leds.caps_lock=true   # until get shows it
agent-hardware batch '[["press","kbd1","ctrl+l"],["type","kbd1","example.com"],["press","kbd1","enter"]]'
```

`get <id>` shows what a device sent and what the OS told it. For example:

- the LEDs the OS set,
- the line settings an app opened a serial port with,
- the mode of a display,
- whether a camera is streaming.

`timeline` shows each change to that over time, beside each command you gave. Neither one can
show what the app did with the input. To see that, use a screenshot or the agent's other
tools.

## Agents and MCP

The binary carries the guide that matches its version:

```sh
agent-hardware skills get                  # the loop, the commands, backends and errors
agent-hardware skills get devices          # a reference: devices, backends or commands
```

`agent-hardware mcp` serves every command as an MCP tool over stdio. A tool takes the
command's arguments by name, such as `hold_ms` rather than `--hold-ms`. The tool for
`vm start` is `vm_start`. A tool returns the command's envelope. It sets
`isError` when the envelope is not ok:

```json
{ "mcpServers": { "agent-hardware": { "command": "agent-hardware", "args": ["mcp"] } } }
```

In Claude Code: `claude mcp add agent-hardware -- agent-hardware mcp`.
