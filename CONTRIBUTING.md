# Contributing

This guide covers how to build agent-hardware, test it and check what apps see.
[docs/DESIGN.md](docs/DESIGN.md) describes the architecture. Read it before changing how
devices, backends or the daemon fit together. [AGENTS.md](AGENTS.md) has the conventions. They
apply to people and agents alike.

## Layout

```
crates/
├── agent-hardware/          # the CLI and the per-session daemon
├── agent-hardware-core/     # device kinds, state, input events, the envelope, the daemon protocol (no OS code, no async)
├── agent-hardware-usb/      # USB descriptors and class implementations (OS-independent)
├── agent-hardware-linux/    # usb (vhci-hcd), uinput, pty, pulse
├── agent-hardware-windows/  # usb (usbip-win2), sendinput, pointer, dshow, mf, cable, com0com, idd
├── agent-hardware-macos/    # cgevent, iohid, cmio, hal, ifd, diskimage, cgvirtual, pty, coremidi, network, tunnel, dext, usb
├── agent-hardware-vcam/     # the DirectShow camera's COM server (DLL)
├── agent-hardware-mfcam/    # the Media Foundation camera's source (DLL)
├── agent-hardware-wasm/     # the devices in a web page, for the site's unkernel page (wasm32)
└── agent-hardware-probe/    # checks what a browser page or a native app sees
drivers/idd/                 # the Windows Indirect Display driver (C++, UMDF)
drivers/macos-audio/         # the macOS Audio Server Plug-in (C)
drivers/macos-smartcard/     # the macOS smart card reader driver (an IFD handler)
drivers/macos-camera/        # the macOS camera extension (CoreMediaIO)
drivers/macos-network/       # the macOS network extension (a NetworkExtension packet tunnel)
drivers/macos-ethernet/      # the macOS Ethernet driver (DriverKit, an IOUserNetworkEthernet)
packaging/macos/             # AgentHardware.app, signing and notarization
npm/                         # the npm package, with every platform's build
skills/agent-hardware/       # the agent guide and its references/, in the binary (`skills get [topic]`)
site/                        # the homepage (Astro), deployed to GitHub Pages on push (deploy-docs.yml)
```

## Checks

The CLI crate (`agent-hardware`) needs Rust 1.92 or newer, because hayro, which reads the
PDFs a scanner is loaded with, does. The other crates build with 1.85. `rustup update` brings
an older toolchain up to date; a WSL toolchain can lag the Windows one.

```sh
cargo clippy --workspace --all-targets -- -D warnings   # must be clean on every OS
cargo test -p agent-hardware-core -p agent-hardware-usb # OS-independent, runs anywhere
bun run lint       # Oxlint + format check (the probe page, scripts/ and site/), cargo fmt --check
bun run fix        # Lint autofix + format, cargo fmt
bun check          # Type check scripts/
bun run --cwd site typecheck   # Type check the site (astro check)
bun run checks     # Everything above
bun run audit-deps # Known vulnerabilities in the bun dependencies
cargo deny --all-features check   # Advisories, licences and sources of the crates (deny.toml)
```

CI's audit job runs the last two. An advisory goes in the ignore list (`deny.toml`'s `ignore`,
or `audit-deps`'s `--ignore`) only when no fixed version can be used yet, with the reason
beside it in `deny.toml`, or here for bun:

- `css-what` (GHSA-4x64-245j-54h4, GHSA-2xp8-p559-r942, GHSA-9j36-46c5-8qff): the site's
  SVG optimiser pulls it in at build time (astro, svgo, css-select), and both css-select and
  svgo still require css-what 7, while the fix is in 8.1. It reads only our own SVGs and does
  not ship in the npm package. Drop the ignores once svgo moves to css-what 8.
- `domutils` (GHSA-42h4-gpjh-8xhf, GHSA-qx47-vpjg-465w, GHSA-f3vc-4w2g-4762,
  GHSA-5pwf-qwq7-cwxj, GHSA-pvqx-4ghw-x6gp, GHSA-67qx-9g9r-35qr): the same optimiser pulls it
  in (astro, svgo, css-select). svgo requires css-select 6, which requires domutils 3, while
  the fixes are in 4.1. They are about slow or deep documents, and it reads only our own SVGs.
  Drop the ignores once svgo moves to css-select 7.

Before you finish, run `bun run fix`, then `bun run checks`. Run `bun install` once to set up
the pre-commit hook.

## Build from source

```sh
cargo build --release
install -m 0755 target/release/agent-hardware ~/.local/bin/
sudo ~/.local/bin/agent-hardware setup     # once; review first with --print
```

[API.md](API.md#setup) says what `setup` does on each OS.

### Linux and WSL2

The Linux backends build only on Linux. On Windows, build and test them in WSL2 (Ubuntu). Put
the target directory on the Linux filesystem, because that is much faster than the mounted
drive:

```sh
CARGO_TARGET_DIR=~/.cache/agent-hardware-target ~/.cargo/bin/cargo build
```

Device tests need a one-time `sudo agent-hardware setup` in WSL. Verify a device through the
kernel, not just through the envelope. Check `/proc/bus/input/devices` and `lsusb`, and read
the `event_nodes` that `get` reports.

WSL's kernel leaves out some drivers that distribution kernels have: HID battery support
(`CONFIG_HID_BATTERY_STRENGTH`), `hid-multitouch`, `hid-sensor-hub` and `gud`. Verify those
devices in a VM guest instead (`vm start`, then `plug --vm`). `zcat /proc/config.gz` shows
what a kernel has. The VM test's Ubuntu minimal image has all of them.

WSL's kernel has `btusb`, and Ubuntu's BlueZ starts when a controller appears. So verify the
Bluetooth adapter in WSL: `plug bluetooth`, then `bluetoothctl show` (powered, manufacturer
0xffff, version 0x08) and `bluetoothctl --timeout 10 scan on`, with `get bt1` showing
`le_scanning` and `inquiring` by turns, and no `unknown_commands`. Then `plug ble` and
`bluetoothctl --timeout 8 scan le`, which lists it by name; `bluetoothctl info <address>`
shows its UUIDs, appearance and manufacturer data, and its RSSI while a scan runs. Then
`bluetoothctl connect <address>`, which resolves its services, and `bluetoothctl`'s `menu gatt`
to `select-attribute` a characteristic, `read` it, `write` it and turn `notify on`; `get`
shows `connected`, `subscribed` and `written`. With `notify on` still running in that
`bluetoothctl`, `ble ble1 notify 2a37 0050` shows up there as a value change; `ble ble1 fail`
makes a `read` fail, and `ble ble1 disconnect` and `range out` disconnect it. For pairing, plug
a peripheral with `--io display` and a GATT file whose characteristic has `"security":
"authentication"`. Then `bluetoothctl` with `agent KeyboardDisplay` pairs with it (`pair
<address>`), asking for the passkey in `observed.pairing.passkey`. Or a plain `read` of that
characteristic makes BlueZ pair. `--io yes-no` asks the host to confirm a number, and the
agent confirms it with `ble ble1 confirm yes`. `--io keyboard` has the host show a passkey,
which the agent types with `ble ble1 passkey`. Check `get`'s `encrypted` and
`observed.pairing`, and remove the device in BlueZ between plugs.
For a Classic serial port, `plug serial --via bluetooth`, then `bluetoothctl --timeout 10 scan
bredr` finds it, `pair <address>` pairs it, and `sdptool browse <address>` lists its Serial
Port record on channel 1. A Python RFCOMM socket (`socket.BTPROTO_RFCOMM`, to `(address, 1)`)
then carries data both ways with `expect` and `send`, and `get`'s `observed.rfcomm` shows the
channel. `rfcomm connect /dev/rfcomm0 <address> 1` makes it a TTY whose modem lines follow
`signal`, but that needs root.
For earbuds, `plug headset --via bluetooth`, pair it, and `bluetoothctl connect <address>`.
PipeWire then has a `bluez_output.<address>` sink (`wpctl status`; `pactl` in WSL reaches
WSLg's PulseAudio, not PipeWire). `record hs1`, `pw-play --target <node id> <wav>`, and `record
hs1 --stop` should give the file's level. `wpctl set-volume <node id> 0.4` during playback shows
in `observed.avrcp.volume`, and `press hs1 volume-down` moves `wpctl get-volume`. For calls,
plug them with `--battery` and check `bluetoothctl info <address>` shows the Battery
Percentage. Switch the card to `headset-head-unit` with `wpctl set-profile <card id> <index>`
(the profile's index is in `pw-dump <card id>`). Then `feed hs1 tone:1000` and `pw-record
--target bluez_input.<address>.0 --rate 8000 --channels 1 <wav>` should give 1 kHz, and
`record hs1` should get what `pw-play` plays to `bluez_output.<address>.1`.
For ear detection, plug them with `--ear-detection`. `bluetoothctl info` then lists the
service `74ec2172-0bad-4d01-8f77-997b2be0722a`. A Python L2CAP socket
(`socket.BTPROTO_L2CAP`, `SOCK_SEQPACKET`, to `(address, 0x1001)`) sends the handshake and the
notification request in `aap.rs`'s tests, and then gets a message for each `wear`.
To see an app react, build LibrePods' Qt app (`linux/` in its repository) in a throwaway guest
and run it with `--debug` as a user with PipeWire. WirePlumber 0.4 leaves Bluetooth alone in a
guest with no login seat until `bluez_monitor.properties["with-logind"]` is false. The app
pauses MPRIS players, so play something with mpv and its `mpv-mpris` plugin. Start the player
before the app, and use a real one: Qt keeps the first description of a player it sees.
`agent-hardware-probe run --only ble` runs all of this through BlueZ's D-Bus API, and on
Windows through WinRT. `--only ble-hid` pairs a keyboard and a mouse `--via bluetooth` and
reads what they type and move through evdev. It needs uhid, so it skips WSL: run it as root
on a Linux machine whose kernel has uhid. In an Ubuntu guest, uhid and btusb are in the
`linux-modules-extra` of the kernel it runs: after a kernel upgrade, install it again.
`btmon`
decodes every HCI packet, but it needs root, which `vm exec` has in a guest. To check the
adapter in a Linux guest, use the persisted copy with `linux-modules-extra` described below
for the gamepads, and install `bluez` and `libglib2.0-bin` in it. Never plug the adapter on a
Windows host with a radio of its own: use a Windows guest.

To check it in a Windows guest, run `agent-hardware-probe guest <image> --only ble` ("Check what
apps see", below). When Windows does not take something, look for
BTHUSB's events in the System log and at `observed.unknown_commands`: Windows gives up at the
first command or feature it misses, without saying which.

WSL's `cdc_ncm` binds the network adapter and makes `usb0`, but leaves it down, and bringing
it up takes root. Verify it in a guest instead. There `vm exec` runs as root, so give
systemd-networkd a `.network` file that matches the adapter's MAC with `DHCP=yes`, run
`networkctl reload`, and check `ip addr`, `resolvectl status` and `curl` against the rules
you set. The minimal image's kernel has no `cdc_ncm`: it is in `linux-modules-extra`, so use
the persisted copy described below for the gamepads. To check `--internet nat`, plug with it
and take the guest's own QEMU network down (`ip link set enp0s2 down`), so the adapter is its
only way out; then `apt-get update` and `curl https://…` go through the daemon's sockets.
On Windows, check `Get-NetAdapter` (the link speed, and `down` and `up`), `Get-NetIPAddress`
(the lease) and `Get-NetConnectionProfile` (the network's category, and NCSI under
`--portal`).

The gamepad models need their own drivers: xpad, `hid-playstation`, `hid-nintendo` and
`hid-steam`. WSL's kernel has none of them, and neither has the Ubuntu minimal image, whose
kernel keeps them in `linux-modules-extra`. Make a copy of the image, start it once with `vm start <copy>
--persist`, and install `linux-modules-extra-$(uname -r)` (and `evtest` and `joystick`, to
read events and play rumble with `fftest`) through `vm exec`. Then plug each model with `--vm`
into that copy.

`steam-controller` needs Linux 7.3 and `switch2-pro` 7.4, and the DualSense Edge's extra
buttons 7.2, all newer than Ubuntu 24.04's 6.8. Ubuntu's mainline builds
(<https://kernel.ubuntu.com/mainline/>) have them. In the copy, install the `linux-modules`
package. If `dpkg` refuses the `linux-image-unsigned` one, because 24.04's `run-parts` is too
old for it, unpack it with `dpkg-deb -x <package> /`. Then run `depmod <version>` and
`update-grub`, and restart. Check these models with SDL 3 too, since games read them through it:
build it in the guest with `libusb-1.0-0-dev` installed, which the Switch 2 pad needs, and read
the pad with `SDL_OpenGamepad`.

### Windows

```powershell
cargo build --release
cargo test -p agent-hardware-windows
```

A workspace build puts the camera DLLs beside `agent-hardware.exe`. They are
`agent_hardware_vcam.dll` and `agent_hardware_mfcam.dll`. Ship them together with the `.exe`.
Building with `-p agent-hardware` alone leaves them in `deps\`. The backends look there too.

Tests that need ffmpeg or a virtual audio cable skip without them, and say so. Tests that
write HKCU registrations remove them afterwards.

The display driver builds with [drivers/idd](drivers/idd)`/build.ps1`. It needs Visual
Studio's C++ tools and the WDK.

### macOS

The `iohid`, `cmio`, `tunnel`, `dext` and `usb` backends need entitlements. So they run only from
`AgentHardware.app`, which [packaging/macos/build-app.sh](packaging/macos/build-app.sh) builds.
It can build the app in two ways:

- With a development profile for your Mac.
- With Developer ID profiles and `--notarize`, for any Mac.

Either gives `iohid` and `cmio`, where the app's profile grants HID Virtual Device and System
Extensions. Any team's development profile can have HID Virtual Device. For Developer ID,
Apple grants it on request, and has granted it to agent-hardware's app id.

`tunnel` needs Network Extensions as well, either way. Give the app's id the Network
Extensions capability, register its id + `.tunnel` with Network Extensions too, and make a
profile for each. Then pass the extension's with `--tunnel-profile`. Without it, the app is
built without the network extension, and the script says so. The extension is compiled on
every `cargo build`, as the camera extension is, so a change to it is checked without
signing.

To verify `tunnel`, run the app's `sudo ... setup`, allow the extension in System Settings,
and plug a network adapter from the app's CLI. Check it through macOS: `scutil --nc list`,
`ifconfig utunN`, `scutil --dns` and `dscacheutil -q host` under `--route domain`, `curl`
against the rules, and the tunnel going with `down` and with the daemon.

`dext` is agent-hardware's Ethernet driver ([drivers/macos-ethernet](drivers/macos-ethernet)),
a DriverKit extension. Its `build.sh` builds it with Xcode's DriverKit SDK (iig, then clang
for DriverKit, per architecture), and `cargo build` runs it for the host's architecture when
the SDK is there, so a change to it is checked without signing. Its entitlements are
development-only: register the app's id + `.ethernet` with DriverKit, DriverKit Family
Networking and DriverKit Allow Any UserClient, make a development profile for it, and pass it
with `--ethernet-profile`. Then run the app's `sudo ... setup` and allow the driver in System
Settings > General > Login Items & Extensions > Driver Extensions. A new build of the driver
replaces a running one only at the next restart, and `status` says so until then. Check it
through macOS: `ifconfig enN` (the lease, the medium, `status: active`), `ipconfig getpacket
enN`, `ping` to the gateway on both IP versions, `curl` against the rules, `down` and `up`,
and the interface going with the daemon. Plug it under
`timeout`, with a watchdog that stops the daemon if the Mac loses the internet.

`usb` is a USB host controller of agent-hardware's own (`IOUSBHostControllerInterface`). It
needs `com.apple.developer.usb.host-controller-interface`, which Apple grants on request
through Feedback Assistant (macOS > USB), not in the developer portal. Once the app's id has
it, `build-app.sh` claims it from the profile. Never turn off SIP to try it without one. To
verify it, plug a gamepad and a stick `--via usb` from the app's CLI, and check them through
macOS: `system_profiler SPUSBDataType` or `ioreg -p IOUSB` for the device, `hidutil list` and
a GameController client for the pad, and `diskutil list` and Finder for the stick.

Releases build the notarized app in CI, with `--universal`. That puts the CLI for Apple
silicon and Intel in one binary. It needs
`rustup target add aarch64-apple-darwin x86_64-apple-darwin`.

### Release builds

Releases build Linux for `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`. These
builds are static, so one binary runs on every distribution. Nothing in agent-hardware is C.
So a local musl build needs only `rustup target add x86_64-unknown-linux-musl`, with no
musl-gcc. In WSL, the musl build plugs devices just as the glibc build does.

Windows on Arm is `aarch64-pc-windows-msvc`. It builds on an x64 machine too, given Visual
Studio's ARM64 C++ tools.

### Check a published release

Once a release is on npm, check that each way of installing it runs. Do this on each OS you
have, once with its install script allowed and once with it blocked.

On Linux and macOS, the script only does one thing. It swaps `bin/agent-hardware`, the Node
launcher, for a link to the native executable. When the script is blocked, the launcher runs
the executable instead.

Install into temporary folders, so nothing of yours changes:

```sh
npx -y agent-hardware@<version> --version                 # with npm_config_ignore_scripts=true too
npm install -g agent-hardware@<version> --prefix "$tmp" --allow-scripts=agent-hardware   # and --ignore-scripts
npm install agent-hardware@<version> && npx agent-hardware --version   # in an empty project
bunx agent-hardware@<version> --version
bun add -g agent-hardware@<version>                       # blocked; --trust runs the script
```

Run each one through what the install made. That means the global bin and
`node_modules/.bin`, and on Windows also the `.cmd` and `.ps1` files. Then run `status` and
`stop`. Where the script ran, `bin/agent-hardware` is a link into `vendor/`. Where it was
blocked, `bin/agent-hardware` is the launcher.

Expect two behaviours. Both come from the package managers:

- **npm 11 refuses `--allow-scripts` in a project.** It fails with `EALLOWSCRIPTS`, because
  the flag is for `-g` only. A project approves the script with
  `npm install-scripts approve agent-hardware`. That writes `allowScripts` into package.json.
  Then run `npm rebuild agent-hardware`. If the script is not approved, agent-hardware still
  runs, through the launcher.
- **Bun without Node blocks the script.** It does this for any package it doesn't trust. The
  launcher starts with `#!/usr/bin/env node`, which then finds no `node`. So running the
  installed `agent-hardware` directly fails. `bunx` and `bun run` work, because Bun stands in
  for `node` there. `bun add -g --trust agent-hardware` links the executable instead. The
  launcher can't fall back to Bun itself, because npm's Windows shims run whatever its shebang
  names.

0.3.0 passed all of these checks on Windows with npm 11, and on Linux (WSL) with Bun 1.4.5.
Linux with npm and macOS were not checked by hand. The release job does check the packed macOS
app: its signature, its notarization, both architectures and `--version`.

## Check what apps see

`agent-hardware-probe run` drives the CLI and checks what apps see. It runs the same scenarios
on every OS.

- It checks what a browser page sees: keys, pointers, touch and pen, gamepads, camera,
  microphone, speaker, headset audio, sensors, battery, WebAuthn and Web MIDI.
- It checks what a native app sees through the OS's own interfaces: a COM port or tty, NMEA
  from a GPS, files on a stick, PC/SC and PIV, a print queue, a 3D printer's port and print server, a
  scan through WIA or SANE, and display modes.

The keyboard, mouse, touch and pen scenarios send real input. The display scenario extends the
desktop. The printer and scanner scenarios leave a print queue on Windows. The network
scenario adds a network adapter. On macOS, run it with `--cli` pointing at the app's CLI. See [crates/agent-hardware-probe](crates/agent-hardware-probe/README.md).

`agent-hardware-probe guest <image>` runs the scenarios in a throwaway Windows guest instead, so
nothing touches the computer itself. Run it before a release, and after changing what Windows
sees of a device. It needs an image with the guest agent (API.md, "Virtual machines") and a
static Windows build of the probe:

```sh
# on Windows
RUSTFLAGS="-C target-feature=+crt-static" cargo build -p agent-hardware-probe --target-dir target/static
# on the VM's host, here WSL
agent-hardware-probe guest ~/windows.qcow2 --probe target/static/debug/agent-hardware-probe.exe > report.json
```

CI does not run it: a runner has no such image, and an evaluation edition of Windows expires.

## Adding a device kind

1. Core: `DeviceKind`, its `State` and its `InputEvent`s.
2. A USB class in `agent-hardware-usb`, where a standard class exists.
3. Native backends. They map core enums with exhaustive `match`es, without wildcard arms. That
   way a new key or button fails to compile until every backend handles it.
4. A new failure class gets an `ErrorCode` and a row in the
   [SKILL.md](skills/agent-hardware/SKILL.md#output-and-errors) table. A new requirement of a
   backend goes into `requirements()` in its OS crate, with how it is installed. Then `install`
   and `setup --print` list it.
5. The homepage's demo, if the device should be in it. See [The website](#the-website).

## The website

`site/` is the homepage. It is an [Astro](https://astro.build) project in the Bun workspace,
built to static files. `bun run site` serves it at http://localhost:4321/agent-hardware/ and
reloads on change. `bun run --cwd site build` writes `site/dist`, and deploy-docs.yml
publishes that.

```
site/src/
├── pages/index.astro        # the page: hero, demo, how it works, quick start
├── components/              # the page's sections; demo/ holds the scene, computer and screen
├── demo/                    # the demo's runtime: the console, what is plugged in (session.ts),
│                            # the screen, the timeline, the tour, the computer's cords (arms.ts)
│                            # and its face (face.ts)
├── og/card.astro            # the card a link to the site shows where it is shared
├── video/                   # the videos: their pages, their scripts, and the clock a render steps
└── devices/<kind>/          # one folder per device
    ├── Graphic.astro        # how it looks, in its own coordinates
    ├── App.astro            # the app it opens on the computer's screen, if any
    └── device.ts            # its id, blurb and commands, and what each does to the scene
```

The demo is one drawing. The computer in the middle is a character: its eyes follow the
pointer, and plugging a device in makes it reach a cord out to that device. An unplugged
device is drawn pale, and a plugged one in full colour.

A `Graphic` takes its colours from classes, not from values of its own. `sh` is the shell,
`tn` the device's tone, `dk` a dark part, `gl` a glass screen and `ln` a line. The rules for
these classes are in `components/demo/Scene.astro`, and the palette is in
`styles/global.css`. So a new graphic follows the pale and coloured states, and both
themes, without any code of its own.

`public/og.png` is the card that a link to the site shows where it is shared. Every page names
it in its Open Graph tags (`layouts/Base.astro`). It is a picture of `og/card.astro`, which
draws the demo's scene with some devices plugged in, beside the wordmark and the tagline.
Only the dev server has that page, at http://localhost:4321/agent-hardware/og. After changing
how the scene, the wordmark or the tagline looks, take the picture again and commit it:

```bash
bun run --cwd site og
```

This runs `site/scripts/og.ts` in Node (24+). The script starts a dev server of its own, so
it also works while `bun run site` is running. It opens the card in a headless Chrome,
Chromium or Edge, and writes the PNG at 1200 × 630, in the light palette. It uses the first
of those browsers that it finds where the OS installs them, or the one `CHROME_PATH` names.
The card's text is set in the machine's own fonts, as the page's is. So a picture taken on
another OS differs a little. Two pictures of the same card can also differ by the shade of a
pixel or two, so a changed `og.png` alone does not mean that the card changed.

The app icon is the demo's computer, with a prompt on its screen. Its sources are two SVGs in
`packaging/icons/`: `icon.svg`, drawn on Apple's icon grid, and `icon-small.svg`, the same for
16 to 32 pixels, which is also the site's favicon. After changing either, draw the icon's
files again and commit them:

```bash
bun run --cwd site icons
```

This runs `site/scripts/icons.ts` in Node (24+), with the same browser as the card. It writes
`packaging/icons/AgentHardware.icns`, which `build-app.sh` puts in `AgentHardware.app`, and
`packaging/icons/agent-hardware.ico`, which `crates/agent-hardware/build.rs` links into
`agent-hardware.exe`. It also writes `site/public/favicon.svg` and
`site/public/apple-touch-icon.png`. Both icon files hold PNGs, which Windows reads in an `.ico`
since Vista and macOS in an `.icns` since 10.7. `build.rs` writes the resource file (`.res`)
itself, so the Windows build needs no resource compiler. A `windows-gnu` build has no icon,
since GNU ld takes no `.res`.

The intro video is the demo's scene, played by a script. `video/intro.astro` is its page, and
`video/script.ts` says what happens in it, in order. It starts on the name over the computer
and its devices. That first frame is what a site shows before the video plays. Then the
agent's commands plug devices in and use them, and it ends on every cord out and the install
command. The script calls the demo's own code: `plug` in `demo/session.ts`, and each device's
commands. So the video follows the drawings and their motion as they change. Only the dev
server has the page, at http://localhost:4321/agent-hardware/video. In a browser it plays as
a page does. Add `?cut=readme` for the short cut, `?at=12` to start 12 seconds in, and `&hold`
to stay on that frame. To render it:

```bash
bun run --cwd site video          # every cut
bun run --cwd site video readme   # one of them: full, readme, network, gamepads or bluetooth
```

This runs `site/scripts/video.ts` in Node (24+). It needs `ffmpeg` on the PATH, and the same
browser as the card. It writes these files:

- `site/video/intro.mp4` is the whole video: 1920 × 1080, 60 frames a second, H.264. It is for
  posting, and it is not committed.
- `site/public/intro.webp` is the short cut, as a picture that loops: 960 × 540, 20 frames a
  second. The README shows it, because GitHub plays such a picture in a README, but not a
  video file from the repository. It has no title, and it keeps one view of the whole scene,
  so that nothing jumps when it starts again.

- `site/video/network.mp4`, `site/video/gamepads.mp4` and `site/video/bluetooth.mp4` are
  announcements of 10 to 15 seconds each, at the same size as `intro.mp4`, and not committed
  either. Each is one shot, with nothing moving the view: the app icon on the left, and a
  cord out to what is plugged in. `network` plugs in v0.5.0's network adapter. `bluetooth`
  plugs in v0.6.0's Bluetooth adapter, and then a heart-rate monitor, a keyboard, a mouse,
  earbuds and a serial port in its range, each with a link through the air. `gamepads` plugs a DualSense in large,
  moves it to its row while three more pads plug in, turns some into other models so that
  every model shows, and has the four race on the computer's screen. Each pad has a badge of
  its family's face buttons for its vendor, not the vendor's logo, which is a trademark.
  Their pages are `video/network.astro`, `video/gamepads.astro` and `video/bluetooth.astro`,
  at `/video/network`, `/video/gamepads` and `/video/bluetooth`, and their scripts are
  `network.ts`, `gamepads.ts` and `bluetooth.ts`. `shot.css` is the layout they share, and
  `icon.ts` reads the app icon for the network and Bluetooth videos. `models.ts` says what each gamepad model is, from
  `references/devices.md`, and `Pads.astro` draws them and their badges.

`video/page.ts` starts every video page, and `video/line.ts` and `video/video.css` are the
command line and the title they share. `intro.webp` is committed. After changing what the short cut shows, render it again and commit
it. As with `og.png`, two renders differ by the shade of a pixel here and there, so a changed
`intro.webp` alone does not mean that the video changed.

The script renders a frame at a time. The page holds its own clock (`video/clock.ts`): its
timers, animation frames, CSS transitions and animations move only when the script moves the
clock on by one frame's time. So each frame shows the page at exactly that frame's time,
however long the browser took to draw it. A render takes a few minutes. Code that the video
plays must tell the time as the demo's does: by `setTimeout`, `requestAnimationFrame`,
`performance.now()`, CSS, or `element.animate()`. The text is set in the machine's own fonts,
so a render on another OS differs a little.

`pages/unkernel.astro` boots [unkernel](https://github.com/pithings/unkernel), which is Linux
compiled to WebAssembly. It plugs agent-hardware's devices into it. `src/unkernel/` holds:

- the device routing (`hardware.ts`),
- the guest's `agent-hardware` command,
- each device's demo (`demos.ts`).

The page's devices come from `agent-hardware-wasm`. `bun run --cwd site wasm` builds it into
`src/unkernel/wasm/`, which is not committed. `dev`, `build` and `typecheck` run that build
first, and `bun run lint` reads what it built. So all of these need:

- the `wasm32-unknown-unknown` target (`rustup target add wasm32-unknown-unknown`),
- `wasm-bindgen` 0.2.121, the version the crate pins (`cargo install wasm-bindgen-cli
  --version 0.2.121`).

The page needs a browser with WebAssembly JSPI, such as Chrome or Edge 137+.

`bun run --cwd site test:unkernel` boots the same guest in Node (24+). It plugs every device
kind into it, one at a time. For each device, Linux must do all of this at the device's own
speed:

- read the descriptors the device serves, byte for byte (sysfs `descriptors`),
- set its configuration,
- make each interface,
- log no enumeration error.

The test needs no root, drivers or VM, so CI runs it on Linux, Windows and macOS. It checks
enumeration only, because unkernel's kernel has no class drivers.

To add a device to the demo:

1. Add its folder.
2. List it in `devices/index.ts`.
3. Place it in `devices/layout.ts`. A placement gives its corner and size, its tone, where its
   label goes, the port its cord plugs into, and where on the computer the cord leaves from.
   Keep the sizes roughly true to each other, keep the device clear of the others, and route
   its cord so that it crosses no device, label or other cord.
4. Add its `Graphic` (and `App`) to `components/demo/Scene.astro`.

To put it in the tour, add a step for it in `demo/tour.ts`.

## Docs and changelog

A change to user-facing behaviour updates its docs in the same change. The docs are
[README.md](README.md), [API.md](API.md), [docs/DESIGN.md](docs/DESIGN.md),
[skills/agent-hardware/SKILL.md](skills/agent-hardware/SKILL.md) and [AGENTS.md](AGENTS.md).

`docs/images/platform-support.svg`, the chart in README and API.md, is drawn by
`bun scripts/platform-chart.ts` from the numbers at its top. When "Platform status" or "Cloud
sandboxes" in API.md changes, update them and rerun it.

Every change that ships gets a changelog entry. `bun run tegami` writes `.tegami/<slug>.md`.
Don't edit `version` in `package.json` or `Cargo.toml`. Merging the release PR bumps both.
[docs/RELEASING.md](docs/RELEASING.md) says how releases are made.

## License

By contributing, you agree that your contributions are licensed under the [MIT License](LICENSE).
