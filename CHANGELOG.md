## agent-hardware@0.5.1

### The tunnel after switching builds, and the camera before a restart

`plug network --via tunnel` works after switching between a development build of `AgentHardware.app` and a release. macOS lets only the app that saved the VPN configuration start it, and refused the other's start with "The VPN app used by the VPN configuration is not installed". `plug` now removes that configuration and saves its own, which macOS asks the user to allow again. It also caught that refusal only by chance, since macOS undoes such a start within milliseconds, and otherwise waited out its 30 seconds.

When `setup` has replaced an earlier camera extension, `status` and `plug camera` now say to restart the Mac, not to build the app. Before `setup`, they say to run it if the app carries the extension.

Verified on macOS 27.2 with the notarized v0.5.0 release: once the configuration was replaced, the tunnel plugged, carried ping, and passed the probe's network scenarios.

## agent-hardware@0.5.0

### Network adapters on macOS, as Ethernet adapters of a DriverKit driver

`plug network --via dext` makes the network adapter on macOS what Linux and Windows get: an Ethernet interface, `enN`, of agent-hardware's new DriverKit driver, an `IOUserNetworkEthernet`, which macOS configures as it would a USB adapter's, with DHCP and the router advertisement. `auto` picks it before `tunnel`. `--mac` and `--metered` work, several adapters run at once, `down` makes the link inactive as a pulled cable does, `rate=` sets the medium macOS reports, and the adapter goes when the daemon does, even when killed. `get` names the interface and its addresses, and counts what the driver dropped. macOS lists each adapter in System Settings > Network as an Ethernet service and keeps it after unplug, so without `--mac` an adapter takes the first free one of a few MAC addresses, whatever its id or session, and the services stay one for each adapter plugged at once; while the screen is locked macOS names no interface it has not seen, and a plug that meets that says so; `teardown` forgets the services and interface records of adapters that are gone (alone: `sudo agent-hardware __forget-ethernet`); under `--route domain` it keeps the network's DNS server but uses it for no lookup, since the network has no router. The driver's entitlements are development-only, so it is in development builds of `AgentHardware.app` only: `build-app.sh --ethernet-profile` builds it in (it needs Xcode's DriverKit SDK), and `setup` activates it beside the extensions and reports it as `ethernet_driver`. A new build of the driver takes over from a running one at the next restart, and `status` says so until then. Verified on macOS 27.2 from a development-signed build: the lease, ping, fake hosts and the rules over IPv4 and IPv6, `down` and `up`, two adapters at once, `record`, and the adapter going with the daemon.

### Network adapters on macOS, as a packet tunnel

`plug network --via tunnel` makes the network adapter on macOS a packet tunnel of agent-hardware's new network extension, a NetworkExtension system extension: a VPN, "agent-hardware network", on a `utunN` interface. The network behind it is the same as on Linux and Windows, run by the daemon. The tunnel carries IP packets, so the tunnel's settings give the host its addresses (`.100` and `::100`), and `--route` becomes routes and DNS: the subnet only, `<id>.test` names too, or the default routes and every name. `get` names the interface and the settings. `down` disconnects the VPN and `up` connects it again, and the tunnel goes when the daemon does. `--metered` and `--mac` are UNSUPPORTED there, macOS runs no captive-portal check on a VPN, and one tunnel runs at a time. It needs an `AgentHardware.app` built with `build-app.sh --tunnel-profile`, signed with provisioning profiles that grant Network Extensions, and its `setup`, which now activates the network extension beside the camera extension. It is verified on macOS 27.2 from a development-signed build: addresses, ping, fake hosts and the rules over IPv4 and IPv6, DNS under `--route domain`, `down` and `up`, and the tunnel going with the daemon. `plug` on macOS now also picks a subnet clear of the Mac's own routes.

`plug network --via tunnel` waits for a tunnel that is still disconnecting, such as that of a daemon that just stopped, instead of refusing it as busy. The probe's network scenarios now run on macOS, on `dext` and `tunnel`.

### An app icon

agent-hardware has an icon: the site's coral computer, with a prompt on its screen. `agent-hardware.exe` carries it, so Explorer, the taskbar and Task Manager show it, and so does `AgentHardware.app`, for Finder, System Settings and the prompts macOS shows for the app's camera and extensions. The site uses it for its favicon and for a home screen icon on iOS.

### Network adapters

`plug network` makes a USB Ethernet adapter (CDC NCM) whose cable leads to a small network the agent controls. Its gateway answers DHCP, ARP, ping, IPv6 router advertisements and DNS, on a free /24 of 198.18.0.0/15 and a ULA /64. `network net1 host api` adds a name its DNS answers, `dns` overrides an answer (an address, nxdomain, servfail or no answer at all), and `flow api:443 drop` decides what a connection meets: allow, refuse or drop. `network net1 latency=300 loss=2 rate=1mbit` and `down` change the link. `get` shows the lease and what the host asked for, the queries and connections it made with the rule that decided each, and the traffic. `record net1` captures the cable as pcapng. On the host it offers only addresses by default (`--route link`). `--route domain` adds its DNS, and `--route default` the default route, which needs `--allow-default-route` outside a VM. It works on Linux through `cdc_ncm`, verified in an Ubuntu guest, and on Windows through its in-box `UsbNcm` driver, where `get` shows the adapter as Windows lists it (`os.adapter`). Under `--route domain`, names outside the network that it was not given are answered REFUSED, since Windows asks every adapter's DNS server for every name. On macOS it is a packet tunnel instead (`--via tunnel`, below). Fake hosts answer plain HTTP from routes the agent sets (`network <id> http <url> --status --body --body-file --type --header --delay`), over TCP that the far side ends itself with smoltcp, so the host sees a real peer through the link's conditions; `get` lists the requests and the route that answered each. A new flow action, `reset-after=<bytes>`, breaks a connection partway. `--portal` puts a captive portal in front of the network: plain HTTP is redirected to its page, the OSes' connectivity checks resolve to it, DHCP and the router advertisement point to its API (RFC 8910), and the page's Accept or `network <id> portal open` opens it, after which each check gets the answer its OS expects. `--internet nat` puts the internet behind the network: what the rules let through goes out through the daemon's own sockets, DNS goes to this computer's DNS servers, and the rules and link conditions still apply; on the host with `--route default`, the sockets are pinned to the interface that had the default route. When that interface has no IPv6, IPv6 flows are unreachable and the network offers no IPv6 default router. `--metered` makes DHCP say the network is metered (option 43, `ANDROID_METERED`), which NetworkManager honours and Windows ignores. `dns` rules give CNAME, TXT, MX and SRV records too. `expect net1 <pattern>` waits until the host makes a matching DNS query, flow or HTTP request. On Windows, `get` names the network Windows took the adapter's to be, and whether Windows remembered it from an earlier plug. The gateway answers DNS over TCP too, and an answer too large for a datagram comes truncated so the host asks again there. `flow any:<port>` now means any address, as the docs say; it was taken for a host named "any". The probe gains a network scenario: the lease, getaddrinfo, TCP connections and fetch, under the agent's rules and link conditions.

## agent-hardware@0.4.2

### QEMU guests boot under WHPX on Windows

`vm start` on a Windows host gave the guest a CPU with VMX, which WHPX cannot run, so the guest stopped before its firmware started. The guest's CPU now leaves VMX and SVM out under WHPX.

### `configure --default` works right after plugging a USB microphone or speaker on Windows

`plug` now returns once Windows has made the device's sound endpoints, so `configure --default` no longer fails with "no endpoint yet". A headset waits for both of its endpoints.

### The headset is verified on Windows

Windows binds a USB headset as a headset: "Headset Earphone" and "Headset Microphone", with its call controls under Windows' own HID telephony driver. The DualSense, DualShock 4 and Switch Pro models work on Windows too. The Xbox Series and Elite 2 models are confirmed not to, and their warning says so.

## agent-hardware@0.4.1

### Hardened releases

Every release archive now comes with an SBOM, `<archive>.cdx.json`: the crates it is built from, as CycloneDX, attested to the archive. `checksums.txt` gets a provenance attestation of its own. serde_json moves to 1.0.157, past two advisories, and serde off a yanked release.

Behind the release: every GitHub Action is pinned to a commit SHA, workflows are read-only by default, and publishing waits for a reviewer in a `release` environment that npm's trusted publisher is tied to. CI audits the dependencies with cargo-deny and bun audit, and Dependabot opens security updates only.

## agent-hardware@0.4.0

### Printers

`plug printer` adds a USB printer that is an IPP Everywhere printer over IPP-over-USB. Windows 11 gives it a print queue with its IPP class driver, and on Linux CUPS reaches it through ipp-usb, with no driver either way. A raw interface also becomes `/dev/usb/lp0` on Linux, unless ipp-usb runs: it detaches usblp from a printer it takes, a real one too, and `get` then says so instead of naming a node that is gone. `jobs` lists what the host printed and saves each document as it came, with a PNG of each page of a PWG or Apple Raster job; PDF and PostScript are saved, not rendered. `printer` sets out-of-paper, jam, offline and toner-low, which the host sees as the printer's IPP state and USB port status, and a job sent meanwhile waits until `printer ready`. On macOS a printer is the same IPP printer as a network printer on a localhost port (`--via network`), announced with Bonjour on the Mac only; `plug` adds a print queue for it, which apps list, where the user is an admin (the `_lpadmin` group), and `lp` prints to it either way.

### MIDI devices

`plug midi` makes a USB MIDI 1.0 interface, which apps list as a MIDI port in both directions: DAWs, browsers through Web MIDI, `amidi` and Windows' MIDI APIs. `--ports N` gives it up to 16 ports. `midi midi1 note-on C4` sends one message: notes, control changes, program changes, pitch bend, aftertouch, SysEx and the system messages, or raw bytes. `play midi1 "C4 E4 G4:500 r C4+E4+G4"` plays a score with its timing. What the host plays is decoded into messages with timestamps: `get` shows the latest, `read` takes them, and `expect midi1 "note-on C4"` waits for one. `release midi1` lets go of the notes held. MIDI 2.0 is not spoken. It is verified on Linux through ALSA's rawmidi, and on Windows through WinMM and Chrome's Web MIDI, both ways. The probe has a Web MIDI scenario. On macOS the device is CoreMIDI virtual ports (`--via coremidi`), a source and a destination per port, which needs no setup; it passes the probe's Web MIDI scenario in Chrome.

### Gamepads with a battery of their own

`plug gamepad --battery` gives the gamepad its own battery, and `battery pad1 15 --plugged` sets its charge and charging state. The host reads it as a HID Battery Strength report, so Linux shows it as the device's battery (a `power_supply` of scope Device), not the system's. It works over USB, iohid and in a VM; uinput and the Xbox models refuse it.

### Kernels that can't load modules

`status`, `install` and `setup` now see two more kinds of kernel that can't load modules: one that has switched loading off with `kernel.modules_disabled`, as Vercel Sandbox's does, and one with no `/lib/modules/<release>`, as in gVisor (Modal, Claude Code on the web) or a container. They say it can't load modules, and point to a QEMU guest. Before, they suggested `sudo agent-hardware setup` and a modules package that doesn't exist.

### Gamepads as real controllers

`plug gamepad --model dualsense` (or `dualshock4`, `switch-pro`, `xbox-series`, `xbox-elite2`, `xbox360`) makes the gamepad a real controller over USB. Linux binds `hid-playstation`, `hid-nintendo` or xpad, as it does for the hardware. `--xinput` still works, as `--model xbox360`.

- The DualSense, DualShock 4 and Switch Pro have motion sensors (`sensor pad1 gyro 0 0 90`). The PlayStation pads have a touchpad (`touch`, `tap`, `swipe`, `pinch`).
- Gamepads gain `share`, `mic`, `touchpad` (click) and the paddles `p1` to `p4`, on the models that have them. The generic HID gamepad has all of them, as buttons 17 and up, and so does uinput.
- `get` shows what the host sets: rumble, lightbar, player LEDs, mic LED and the DualSense's adaptive-trigger effects.
- The PlayStation and Switch pads report their battery in their own format, and `battery` sets it.
- On macOS, an entitled `AgentHardware.app` plugs the DualSense, DualShock 4 and Switch Pro over `iohid`, and the GameController framework takes each for the real controller.

### Scanners

`plug scanner` adds a USB scanner that speaks eSCL, the driverless scan protocol of USB multifunction printers, over IPP-over-USB. Windows 11 makes a WIA scanner of it, so Windows Scan and other WIA apps scan from it, and on Linux ipp-usb and sane-airscan reach it. `plug printer --scanner` makes a multifunction printer that prints and scans. `load` puts a PNG, JPEG or PDF on the glass, or a stack of pages in the document feeder with `--adf`; until then the glass holds a test page. Each page is rendered as the app asks: 75 to 600 dpi, colour, grey or black and white, any region, as JPEG, PNG or PDF. `scans` lists what apps scanned and saves each page as they got it. `scanner` sets jam, cover-open and offline, which the host sees in the scanner's status. The CLI now needs Rust 1.92 to build. On macOS the scanner is the same eSCL scanner on a localhost port (`--via network`), announced with Bonjour on the Mac only, and Image Capture and Preview scan from it, from the glass and the feeder.

### Which devices work in which cloud sandbox

API.md has a new section, "Cloud sandboxes". It is a matrix of feature groups (pty, pulse, uinput, USB, USB audio, display and a QEMU guest) against cloud sandboxes such as GitHub Actions, E2B, Modal, Claude Code on the web, Fly.io, Vercel and Cloudflare. Each row says where its answer comes from, and how to check a sandbox yourself. A chart in README and API.md compares the device kinds each platform can plug, your own computer included. The GitHub Actions, Modal, Vercel, Fly.io (Machines and Sprites), Cloudflare and Claude Code on the web rows were run there. Modal's VM runtime has its own row, and uinput works in it. Cloudflare's microVM has KVM, so a QEMU guest runs fast there.

### A shorter agent guide, with references

SKILL.md keeps the loop, the commands, a backend table and the errors; each backend's and device's details moved to `references/` (devices, backends, commands), which `agent-hardware skills get <topic>` also serves.

### Headsets

`plug headset` makes one USB device with a speaker, a microphone and call buttons, which apps treat as a headset. `feed` and `record` drive its two halves. `press hs1 mute` presses phone mute, and `hold hs1 hook` takes it off hook. `get` shows the off-hook, ring and mute LEDs the host sets. `--battery` gives it a battery of its own. It is verified on Linux, but not yet on Windows, and macOS has no backend for it. On macOS a headset is its sound half (`--via hal`): a microphone and a speaker of its name from the audio plug-in, which `feed` and `record` drive; it has no call buttons or battery there, and `plug` says so.

### Data the host drops is sent again

A USB device could lose what it was sending when the host stopped reading at the same moment. The host dropped the data, but the device counted it as delivered. This could lose:

- a press or a release from a keyboard, mouse, gamepad or headset just after it was plugged;
- a smart card's insertion notice;
- part of a printer's or scanner's IPP response;
- bytes on a serial port, or notes on a MIDI port, as an app closed it;
- a security key's response packet;
- a USB stick's data or status.

On Linux, the host stops reading when the last program that has a device open closes it, and it may cancel a read that times out. A device now sends such data again, first, as hardware does with data the host never acknowledged. A camera is the exception: the next frame replaces one that was spoiled.

### Honest advice on kernels that can't load modules

On a Linux kernel built without module support, such as a Firecracker microVM's in a cloud sandbox, `status` and `plug` no longer suggest `sudo agent-hardware setup` for `usb` and `uinput`. They say the kernel lacks the module, and the `fix` points to a QEMU guest (`vm start`, then `plug --vm`). When the kernel has neither `uinput` nor `vhci-hcd`, `setup` refuses with `BACKEND_UNAVAILABLE` before changing anything. Before, it wrote its udev rules and then failed at `modprobe`. `install` no longer offers a `linux-modules-extra` package for such a kernel. The setup script no longer runs `modprobe` for a module built into the kernel.

### WSL: no linux-modules-extra hint for kernel modules

On WSL, `install` and `setup --print` no longer say that Debian and Ubuntu ship the `vhci-hcd` and `gud` modules in linux-modules-extra. WSL runs Microsoft's kernel, and no distribution package adds modules to it. The requirement still says to use a full Linux VM or a custom WSL kernel.

## agent-hardware@0.3.0

### Intel Macs, Windows on Arm, and any Linux distribution

The macOS app is universal, for Apple silicon and Intel; Windows has an Arm64 build, its camera DLLs included; and the Linux builds are static (musl), so they run on Alpine and on distributions with an older glibc. On an OS or CPU with no build, `agent-hardware` says so.

### The guide says Windows' Voice Clarity silences a USB microphone's tone and noise, and to use `--via cable` for them



### Keyboards press F13 to F24

Keys on no ordinary keyboard, for testing without disturbing an app and for the shortcuts macro pads bind; macOS has F13 to F20. A `press` or `hold` that fails part way releases the keys it pressed.

## agent-hardware@0.2.0

### Virtual hardware for AI agents

The first release of agent-hardware: plug emulated devices into this computer or a QEMU guest, as hardware the OS treats as real, and drive them from the command line, one JSON envelope per command. Each session has its own daemon, and `stop` unplugs everything it plugged.

**Devices**

- **Keyboards** that `type` through the layout the OS uses (US, UK, German, French, Spanish, Italian and Turkish Q, AltGr included), with `press`, `hold` and `release` for combinations, and the keyboard LEDs read back.
- **Mice**, relative or absolute (`plug mouse --absolute`, a USB tablet that moves `--to x,y`), with five buttons and both wheels.
- **Gamepads**, HID or an Xbox 360 controller for XInput games (`--xinput`), with sticks and triggers, and rumble read back.
- **Touchscreens** (ten fingers: `tap`, `swipe`, `pinch`, `touch`) and **pens** (hover, pressure, tilt, barrel button, eraser).
- **Webcams** and **microphones** fed a pattern, a tone or a file (`feed`); **speakers** whose output is recorded to WAV (`record`).
- **USB sticks** from a folder or a disk image (`files` reads back what the app left), **serial ports** (`send`, `read`, `expect`, `signal`), **GPS receivers** that drive a route (`position`), **security keys** for passkeys (FIDO2, with `approve`), **smart card readers** with a PIV card (`card`), **sensor hubs** (accelerometer, gyroscope, magnetometer, light) and **batteries**.
- **Monitors** with a mode, position, rotation, scale and primary choice, read back with `screenshot` and `record`, and `host displays` for the layout the OS has.

**Platforms**

- **Linux**, including WSL2: emulated USB devices through USB/IP and the kernel's own drivers, or lighter `uinput`, pseudo-terminal and PipeWire/PulseAudio devices with no setup.
- **Windows 11**: emulated USB devices through usbip-win2, or no driver at all: DirectShow and Media Foundation cameras, virtual audio cables, com0com serial ports, `SendInput` keyboards and mice, and synthetic touch and pen pointers; monitors on agent-hardware's own Indirect Display driver.
- **macOS** (Apple silicon): posted keyboard and mouse input, pseudo-terminal serial ports and GPS, disk-image USB sticks, virtual displays, audio devices and smart cards; HID devices and cameras from the signed `AgentHardware.app`.
- **QEMU guests** (`vm start`, `plug --vm`): the same USB devices in a Linux guest, with `vm exec`.

**For agents**

- `status` lists the backends and how to enable the rest; `install` and `setup` put the requirements in place.
- `get`, `wait --until` and `timeline` show what the OS did with each device; `configure` makes a microphone or speaker the default and puts the old one back.
- `batch` runs several commands in one call, `mcp` serves every command as a Model Context Protocol tool, and `skills get` prints the agent guide.
- Installs from npm (`npm install -g agent-hardware`) for Linux x86_64 and arm64, Windows x86_64 and Apple silicon Macs, and as archives on the GitHub Release.
