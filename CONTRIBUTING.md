# Contributing

How to build agent-hardware, test it and check what apps see. [docs/DESIGN.md](docs/DESIGN.md)
is the architecture; read it before changing how devices, backends or the daemon fit together.
[AGENTS.md](AGENTS.md) has the conventions, for people and agents alike.

## Layout

```
crates/
├── agent-hardware/          # the CLI and the per-session daemon
├── agent-hardware-core/     # device kinds, state, input events, the envelope, the daemon protocol (no OS code, no async)
├── agent-hardware-usb/      # USB descriptors and class implementations (OS-independent)
├── agent-hardware-linux/    # usb (vhci-hcd), uinput, pty, pulse
├── agent-hardware-windows/  # usb (usbip-win2), sendinput, pointer, dshow, mf, cable, com0com, idd
├── agent-hardware-macos/    # cgevent, iohid, cmio, hal, ifd, diskimage, cgvirtual, pty
├── agent-hardware-vcam/     # the DirectShow camera's COM server (DLL)
├── agent-hardware-mfcam/    # the Media Foundation camera's source (DLL)
├── agent-hardware-wasm/     # the devices in a web page, for the site's unkernel page (wasm32)
└── agent-hardware-probe/    # checks what a browser page or a native app sees
drivers/idd/                 # the Windows Indirect Display driver (C++, UMDF)
drivers/macos-audio/         # the macOS Audio Server Plug-in (C)
drivers/macos-smartcard/     # the macOS smart card reader driver (an IFD handler)
drivers/macos-camera/        # the macOS camera extension (CoreMediaIO)
packaging/macos/             # AgentHardware.app, signing and notarization
npm/                         # the npm package, with every platform's build
skills/agent-hardware/       # the agent guide and its references/, in the binary (`skills get [topic]`)
site/                        # the homepage (Astro), deployed to GitHub Pages on push (deploy-docs.yml)
```

## Checks

```sh
cargo clippy --workspace --all-targets -- -D warnings   # must be clean on every OS
cargo test -p agent-hardware-core -p agent-hardware-usb # OS-independent, runs anywhere
bun run lint       # Oxlint + format check (the probe page, scripts/ and site/)
bun run fix        # Lint autofix + format
bun check          # Type check scripts/
bun run --cwd site typecheck   # Type check the site (astro check)
bun run checks     # Everything above
```

Before you finish, run `bun run fix`, then `bun run checks`. `bun install` once sets up the
pre-commit hook.

## Build from source

```sh
cargo build --release
install -m 0755 target/release/agent-hardware ~/.local/bin/
sudo ~/.local/bin/agent-hardware setup     # once; review first with --print
```

What `setup` does on each OS is in [API.md](API.md#setup).

### Linux and WSL2

The Linux backends build only on Linux. On Windows, build and test them in WSL2 (Ubuntu) with
a target directory on the Linux filesystem, which is much faster than the mounted drive:

```sh
CARGO_TARGET_DIR=~/.cache/agent-hardware-target ~/.cargo/bin/cargo build
```

Device tests need the one-time `sudo agent-hardware setup` in WSL. Verify a device through
the kernel, not just through the envelope: `/proc/bus/input/devices`, `lsusb`, and reading
the `event_nodes` that `get` reports.

### Windows

```powershell
cargo build --release
cargo test -p agent-hardware-windows
```

A workspace build puts the camera DLLs (`agent_hardware_vcam.dll`, `agent_hardware_mfcam.dll`)
beside `agent-hardware.exe`; ship them together. `-p agent-hardware` alone leaves them in
`deps\`, where the backends also look. Tests that need ffmpeg or a virtual audio cable skip
without them, saying so; tests that write HKCU registrations remove them.

The display driver builds with [drivers/idd](drivers/idd)`/build.ps1`, which needs Visual
Studio's C++ tools and the WDK.

### macOS

The `iohid` and `cmio` backends need entitlements, so they run only from `AgentHardware.app`,
which [packaging/macos/build-app.sh](packaging/macos/build-app.sh) builds: with a development
profile for your Mac (both entitlements), or with Developer ID profiles and `--notarize` for
any Mac (cameras only, as Apple grants HID Virtual Device for development only). Releases
build the notarized one in CI, with `--universal`: the CLI for Apple silicon and Intel in one
binary, which needs `rustup target add aarch64-apple-darwin x86_64-apple-darwin`.

### Release builds

Releases build Linux for `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`, static,
so one binary runs on every distribution. Nothing in agent-hardware is C, so `rustup target add
x86_64-unknown-linux-musl` is all a local one needs (no musl-gcc), and in WSL it plugs devices
as the glibc build does. Windows on Arm is `aarch64-pc-windows-msvc`, which builds on an x64
machine too, given Visual Studio's ARM64 C++ tools.

### Check a published release

Once a release is on npm, check that each way of installing it runs, on each OS you have, with
its install script allowed and blocked. The script only swaps `bin/agent-hardware`, the Node
launcher, for a link to the native executable on Linux and macOS; blocked, the launcher runs
it. Install into temporary folders, so nothing of yours changes:

```sh
npx -y agent-hardware@<version> --version                 # with npm_config_ignore_scripts=true too
npm install -g agent-hardware@<version> --prefix "$tmp" --allow-scripts=agent-hardware   # and --ignore-scripts
npm install agent-hardware@<version> && npx agent-hardware --version   # in an empty project
bunx agent-hardware@<version> --version
bun add -g agent-hardware@<version>                       # blocked; --trust runs the script
```

Run each through what the install made (the global bin, `node_modules/.bin`, and on Windows
its `.cmd` and `.ps1`), then `status` and `stop`. Where the script ran, `bin/agent-hardware`
is a link into `vendor/`; where it was blocked, it is the launcher.

Two behaviours to expect, both from the package managers:

- **npm 11 refuses `--allow-scripts` in a project** (`EALLOWSCRIPTS`); it is for `-g` only. A
  project approves the script with `npm install-scripts approve agent-hardware`, which writes
  `allowScripts` into package.json, then `npm rebuild agent-hardware`. Unapproved, it still
  runs, through the launcher.
- **Bun without Node** blocks the script, as it does for any package it doesn't trust, and the
  launcher's `#!/usr/bin/env node` then finds no `node`: running the installed
  `agent-hardware` directly fails, while `bunx` and `bun run` work, as Bun stands in for
  `node` there. `bun add -g --trust agent-hardware` links the executable instead. The launcher
  can't fall back to Bun itself: npm's Windows shims run whatever its shebang names.

0.3.0 passed all of these on Windows with npm 11 and on Linux (WSL) with Bun 1.4.5. Linux
with npm and macOS were not checked by hand; the release job checks the packed macOS app (its
signature, notarization, both architectures and `--version`).

## Check what apps see

`agent-hardware-probe run` drives the CLI and checks what a browser page sees (keys, pointers,
touch and pen, gamepads, camera, microphone, speaker, sensors, battery, WebAuthn) and what a
native app sees through the OS's own interfaces (a COM port or tty, NMEA from a GPS, files on
a stick, PC/SC and PIV, display modes). It runs the same scenarios on every OS. Keyboard,
mouse, touch and pen scenarios send real input, and the display scenario extends the desktop.
See [crates/agent-hardware-probe](crates/agent-hardware-probe/README.md).

## Adding a device kind

1. Core: `DeviceKind`, its `State` and `InputEvent`s.
2. A USB class in `agent-hardware-usb`, where a standard class exists.
3. Native backends. They map core enums with exhaustive `match`es, without wildcard arms, so a
   new key or button fails to compile until every backend handles it.
4. A new failure class gets an `ErrorCode` and a row in the
   [SKILL.md](skills/agent-hardware/SKILL.md#output-and-errors) table. A new requirement of a
   backend goes into its OS crate's `requirements()`, with how it is installed, so `install`
   and `setup --print` list it.
5. The homepage's demo, if the device should be in it: see [The website](#the-website).

## The website

`site/` is the homepage, an [Astro](https://astro.build) project in the Bun workspace, built to
static files. `bun run site` serves it at http://localhost:4321/agent-hardware/ and reloads on
change; `bun run --cwd site build` writes `site/dist`, which deploy-docs.yml publishes.

```
site/src/
├── pages/index.astro        # the page: hero, demo, how it works, quick start
├── components/              # the page's sections; demo/ holds the scene, laptop and screen
├── demo/                    # the demo's runtime: the console, the screen, the timeline, the tour
└── devices/<kind>/          # one folder per device
    ├── Graphic.astro        # how it looks, in its own coordinates
    ├── App.astro            # the app it opens on the laptop's screen, if any
    └── device.ts            # its id, blurb and commands, and what each does to the scene
```

`pages/unkernel.astro` boots [unkernel](https://github.com/pithings/unkernel), Linux compiled to
WebAssembly, and plugs agent-hardware's devices into it; `src/unkernel/` has the device routing
(`hardware.ts`), the guest's `agent-hardware` command, and each device's demo (`demos.ts`).
Its devices are `agent-hardware-wasm`, which `bun run --cwd site wasm` builds into
`src/unkernel/wasm/` (not committed). `dev`, `build` and `typecheck` run it first, and `bun run lint` reads what it built, so they need
the `wasm32-unknown-unknown` target (`rustup target add wasm32-unknown-unknown`) and
`wasm-bindgen` 0.2.121, the version the crate pins (`cargo install wasm-bindgen-cli --version
0.2.121`). The page needs a browser with WebAssembly JSPI (Chrome or Edge 137+).

`bun run --cwd site test:unkernel` boots the same guest in Node (24+) and plugs every device
kind into it, one at a time: Linux must read the descriptors the device serves byte for byte
(sysfs `descriptors`), set its configuration, make each interface and log no enumeration
error, at the device's own speed. It needs no root, drivers or VM, so CI runs it on Linux,
Windows and macOS; it checks enumeration only, as unkernel's kernel has no class drivers.

To add a device to the demo, add its folder, list it in `devices/index.ts`, place it in
`devices/layout.ts`, and add its `Graphic` (and `App`) to `components/demo/Scene.astro`. A step
for it in `demo/tour.ts` puts it in the tour.

## Docs and changelog

A change to user-facing behaviour updates its docs in the same change: [README.md](README.md),
[API.md](API.md), [docs/DESIGN.md](docs/DESIGN.md),
[skills/agent-hardware/SKILL.md](skills/agent-hardware/SKILL.md) and [AGENTS.md](AGENTS.md).

Every change that ships gets a changelog entry: `bun run tegami` writes `.tegami/<slug>.md`.
Don't edit `version` in `package.json` or `Cargo.toml`: merging the release PR bumps both. How
releases are made is in [docs/RELEASING.md](docs/RELEASING.md).

## License

By contributing, you agree that your contributions are licensed under the [MIT License](LICENSE).
