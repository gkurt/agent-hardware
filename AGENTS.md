# Agent instructions

agent-hardware gives AI agents virtual peripherals. Read [docs/DESIGN.md](docs/DESIGN.md)
before changing the architecture. Its principles are settled: one envelope per command, state
in core, a daemon per session, and honest defaults.

## Commands

```bash
cargo clippy --workspace --all-targets -- -D warnings   # must be clean on every OS
cargo test -p agent-hardware-core -p agent-hardware-usb # OS-independent, runs anywhere
bun run lint       # Oxlint + format check (the probe page, scripts/ and site/), cargo fmt --check
bun run fix        # Lint autofix + format, cargo fmt
bun check          # Type check scripts/ (Bun's built-in checker)
bun run --cwd site typecheck   # Type check the site (astro check)
bun run --cwd site test:unkernel   # Every device enumerated by Linux in unkernel (Node 24+)
bun run checks     # Everything above
bun run audit-deps # Known vulnerabilities in the bun dependencies (CI's audit job)
cargo deny --all-features check   # Crate advisories, licences, sources (deny.toml; CI's audit job)
bun run site       # Serve the homepage at http://localhost:4321/agent-hardware/
bun run tegami     # Write a changelog entry (.tegami/<slug>.md)
```

`bun check` and `bun fmt` are Bun built-ins, not scripts. Never add a `check` or `fmt`
script, because it would shadow them. Before finishing, run `bun run fix`, then
`bun run checks`. Markdown is left out of `bun fmt`, because its layout is done by hand.

The homepage (`site/`) is an Astro project in the Bun workspace. Each demo device is a folder
in `site/src/devices/`. CONTRIBUTING.md explains this under "The website". Site code imports
parent directories through its own `#` alias, as in `#demo/dom.ts`. The alias maps to
`site/src/`.

## Building and testing

- `agent-hardware-core` and `agent-hardware-usb` are OS-independent. `cargo test -p
  agent-hardware-core -p agent-hardware-usb` runs anywhere, and it must stay green.
- The Linux backends build only on Linux. On the Windows dev machine, use WSL2 (Ubuntu).
  Set `CARGO_TARGET_DIR=~/.cache/agent-hardware-target` and use `~/.cargo/bin/cargo`.
- Device tests need a one-time `sudo agent-hardware setup` in WSL. Verify a device end to
  end through the kernel, not just through the envelope. Check `/proc/bus/input/devices` and
  `lsusb`, and read the `event_nodes` that `get` reports.
- WSL's kernel lacks HID battery support, `hid-multitouch`, `hid-sensor-hub` and `gud`. Verify
  those in a VM guest (`plug --vm`), as CONTRIBUTING.md says.
- WSL's `cdc_ncm` binds the network adapter, but its interface stays down, and bringing it up
  takes root. Verify the network adapter in a VM guest, where `vm exec` runs as root. The
  guest needs `cdc_ncm`, which the Ubuntu minimal image keeps in `linux-modules-extra`, as
  for the gamepads below. Verify `--internet nat` there too, not with `--route default` on
  this computer.
- WSL's kernel has `btusb` and its Ubuntu has BlueZ, so verify the Bluetooth adapter there,
  with `bluetoothctl show` and `scan on`, and BLE peripherals with `scan le` and `info`. Never
  plug the adapter on a Windows host that has a radio of its own: Windows uses one radio at a
  time, and the user's keyboards and headsets are paired to theirs. The backend refuses it
  there; use a Windows guest (`vm start --os windows`). After changing the controller
  (`hci.rs`), check both: Windows needs features and commands that BlueZ does not.
- WSL's kernel has no uhid, so a keyboard or mouse `--via bluetooth` pairs there but makes no
  input device. Verify those in a VM guest, with `plug bluetooth --vm`.
- WSL's kernel has RFCOMM, so verify a serial port `--via bluetooth` there: `bluetoothctl scan
  bredr` and `pair`, `sdptool browse`, and an RFCOMM socket or `rfcomm connect`, which needs
  root. The Ubuntu minimal guest image has no `rfcomm` module until `linux-modules-extra` is
  installed.
- WSL's Ubuntu runs PipeWire with its Bluetooth plugin, which is the A2DP source for headsets
  `--via bluetooth`. There, `pactl` talks to WSLg's PulseAudio instead: use `wpctl`,
  `pw-play` and `pw-dump`. Playing to the earbuds' sink stays inside WSL.
- The gamepad models (`--model`) need xpad, `hid-playstation`, `hid-nintendo` or `hid-steam`.
  WSL lacks them, and so does the Ubuntu minimal image until `linux-modules-extra` is installed
  in a persisted copy. `switch2-pro` needs Linux 7.4 and `steam-controller` 7.3, newer than
  Ubuntu 24.04's. CONTRIBUTING.md says how.
- Check what apps see with `agent-hardware-probe run`. Its README explains it. It drives the
  CLI and checks the reports of a browser page, Web MIDI included. It also checks what a
  native app sees: serial, GPS, storage, smart card, printer, 3D printer, scanner, display and network. It
  runs the same scenarios on every OS.
- `agent-hardware-probe guest <image>` runs those scenarios in a throwaway Windows guest, so
  nothing touches this computer. Prefer it for what Windows sees. CONTRIBUTING.md says what it
  needs.
- The keyboard, mouse, touch and pen scenarios send real input. The display scenario extends
  the desktop. The printer and scanner scenarios leave a print queue on Windows. The network
  scenarios (`network`, `network-portal`) add a network adapter, and on Linux give
  systemd-networkd a file for it. Say so before running them.
- The CLI crate needs Rust 1.92 (hayro, the PDF reader). In WSL, `rustup update` if the
  toolchain is older.
- The Windows backends build natively on Windows. They are `agent-hardware-windows` and the
  camera DLLs `agent-hardware-vcam` and `agent-hardware-mfcam`. Test them with `cargo test -p
  agent-hardware-windows`.
- Tests that need ffmpeg or a virtual audio cable skip without them, and say so. Tests that
  write HKCU registrations remove them afterwards.
- Never install drivers on the user's behalf. This covers usbip-win2, com0com and
  `drivers/idd`. Never change boot or signing settings, and never elevate on the user's
  behalf.
- Do not run `install`, `uninstall`, `setup` or `teardown` without `--print` unless asked.
  Instead, say what would verify a backend and let the user do it.
- When a backend gains a new requirement, add it to `requirements()` in its OS crate. Say how
  it is installed, so that `install` and `setup --print` list it.
- `agent-hardware-wasm` builds for `wasm32-unknown-unknown` with `bun run --cwd site wasm`.
  It serves the site's unkernel page. So the code in `agent-hardware-core` and
  `agent-hardware-usb` must keep building for that target:
  - Use no threads, no files and no `std::time` clock in what a device needs. Use `web-time`
    instead.
  - Use no tokio `net` in `agent-hardware-usb`.
- `bun run --cwd site test:unkernel` has Linux enumerate every kind there, byte for byte. It
  works on any OS. Run it after changing a descriptor.
- A workspace `cargo build` puts the camera DLLs beside `agent-hardware.exe`. Building with
  `-p agent-hardware` alone leaves them in `deps\`. The backends look there too.
- `cargo clippy --workspace` must be clean on Linux (WSL) and on Windows.
- Some macOS backends need entitlements: `iohid`, `cmio`, `tunnel`, `dext` and `usb`. They
  run only from `AgentHardware.app`, which `packaging/macos/build-app.sh` builds. It builds it one of two
  ways:
  - With a development profile for the host.
  - With Developer ID profiles and `--notarize`, for any Mac, as releases are.
  - Either gives `iohid` and `cmio`. Apple granted HID Virtual Device for Developer ID in
    December 2026, to the app's id only. The `iohid` backend is always registered, and
    `status` says why it is unavailable in a build without the entitlement.
  - `tunnel` also needs Network Extensions in the app's profile, and the network extension's
    own profile (`--tunnel-profile`), either way. It is verified from a development build.
  - `dext` needs the Ethernet driver's own profile (`--ethernet-profile`), whose DriverKit
    entitlements are development-only, and Xcode's DriverKit SDK. Verified from a
    development build. A new build of a running driver takes over at the next restart, so
    the user restarts the Mac after `setup` replaces it. A test of it can take the Mac off
    its network if something goes wrong: run plugs under `timeout`, behind a watchdog that
    stops the daemon if the internet goes, and never with `--route default` unasked.
  - `usb` (`IOUSBHostControllerInterface`) needs
    `com.apple.developer.usb.host-controller-interface`, which Apple grants on request. Until
    the app's profile has it, the backend is unverified. Never turn off SIP or AMFI to try it,
    and never ask the user to.
  - A backend that needs an entitlement Apple has not granted for releases (`dext`, `usb`)
    is a developer's. Register it only where the build has what it needs, and keep it
    out of `requirements()`. The user documents (README.md, API.md, the skill) give it a
    short hint, pointing to the skill's references/development-builds.md, where its notes
    are. DESIGN.md, CONTRIBUTING.md and this file cover it in full.
- Releases build the notarized app in CI, as a universal build (`--universal`).
- Releases ship static musl Linux builds, Windows x64 and arm64 builds, and the universal
  macOS app. Keep the code free of C dependencies, so that musl needs no C toolchain.
- Check a change to the release targets with `cargo clippy --target <triple>` for each
  target. CONTRIBUTING.md explains this under "Release builds".

## Conventions

- A new device kind starts in core, with `DeviceKind`, `State` and `InputEvent`. Next it
  gets a USB class in `agent-hardware-usb`, where a standard class exists. Then it gets
  native backends.
- Every CLI command returns exactly one `Envelope`. A new failure class gets an `ErrorCode`
  and a row in the SKILL.md table.
- Backends map core enums with exhaustive `match`es and no wildcard arms. That way a new key
  or button fails to compile until every backend handles it.
- Comments say why. For byte layouts, they cite the spec, such as USB 2.0 ch. 9, HID 1.11 or
  the kernel docs. Comments stay in step with the code.
- The app icon's files (`.icns`, `.ico`, the favicon) are drawn from `packaging/icons/*.svg`
  by `bun run --cwd site icons`. Edit the SVGs, never the drawn files.
- Line endings are LF on every OS (`.gitattributes`). Scripts that write files must write LF
  too. On Windows, Python's text mode writes CRLF unless the file is opened with
  `newline=''`.
- Check for existing helpers before adding new ones. Remove dead code rather than keeping old
  APIs. When moving code, update every caller instead of leaving a re-export behind.
- Prefer early returns and guard clauses over nested conditionals.

## Releases

- Every change that ships gets a changelog entry, `.tegami/<slug>.md`. RELEASING.md, step 1,
  says how to write one.
- Don't edit `version` in `package.json` or `Cargo.toml` by hand. Merging the release PR
  bumps both. Change it yourself only when the user asks.
- The release flow is in [docs/RELEASING.md](docs/RELEASING.md). Releases publish to npm and
  as GitHub Release archives. The npm package (`npm/`) has every platform's build. Then the
  release workflow writes the Homebrew cask in gkurt/homebrew-tap from
  `scripts/homebrew-cask.ts`. Change the cask there, never in the tap.

## Commits

Commit after each milestone. Once a coherent step works and the checks pass, commit it
before starting the next one. Prefer committing on the currently checked out branch, unless
told otherwise.

## Documentation

When changing user-facing behaviour, update the docs in the same change:

- README.md, the overview.
- API.md, which covers every device, backend and command, and setup.
- CONTRIBUTING.md, which covers building and testing.
- docs/DESIGN.md.
- skills/agent-hardware/. Keep SKILL.md short, and put detail in references/. A new device
  gets its notes in references/devices.md, not in SKILL.md's "Before you rely on a device".
- AGENTS.md.

Documentation must not go stale. README.md ships in the npm package and the release
archives, so its links are absolute GitHub URLs.
