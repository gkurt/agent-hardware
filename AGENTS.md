# Agent instructions

agent-hardware: virtual peripherals for AI agents, a sibling of agent-desktop and
agent-browser. Read [docs/DESIGN.md](docs/DESIGN.md) before changing architecture; its
principles (one envelope per command, state in core, daemon per session, honest defaults)
are settled.

## Commands

```bash
cargo clippy --workspace --all-targets -- -D warnings   # must be clean on every OS
cargo test -p agent-hardware-core -p agent-hardware-usb # OS-independent, runs anywhere
bun run lint       # Oxlint + format check (the probe page, scripts/ and site/)
bun run fix        # Lint autofix + format
bun check          # Type check scripts/ (Bun's built-in checker)
bun run --cwd site typecheck   # Type check the site (astro check)
bun run --cwd site test:unkernel   # Every device enumerated by Linux in unkernel (Node 24+)
bun run checks     # Everything above
bun run site       # Serve the homepage at http://localhost:4321/agent-hardware/
bun run tegami     # Write a changelog entry (.tegami/<slug>.md)
```

`bun check` and `bun fmt` are Bun built-ins, not scripts: never add a `check` or `fmt`
script, it would shadow them. Before finishing, run `bun run fix`, then `bun run checks`.
Markdown is left out of `bun fmt`: its layout is by hand.

The homepage (`site/`) is an Astro project in the Bun workspace; each demo device is a folder in
`site/src/devices/` (CONTRIBUTING.md, "The website"). Site code imports parent directories
through its own `#` alias (`#demo/dom.ts`, mapped to `site/src/`).

## Building and testing

- `agent-hardware-core` and `agent-hardware-usb` are OS-independent: `cargo test -p
  agent-hardware-core -p agent-hardware-usb` runs anywhere and must stay green.
- The Linux backends build only on Linux. On the Windows dev machine, use WSL2 (Ubuntu) with
  `CARGO_TARGET_DIR=~/.cache/agent-hardware-target` and `~/.cargo/bin/cargo`.
- Device tests need the one-time `sudo agent-hardware setup` in WSL. Verify a device
  end-to-end through the kernel (`/proc/bus/input/devices`, `lsusb`, reading the
  `event_nodes` that `get` reports), not just through the envelope.
- Check what apps see with `agent-hardware-probe run` (see its README): it drives the CLI
  and checks a browser page's reports, or what a native app sees (serial, GPS, storage,
  smart card, display), the same scenarios on every OS. Keyboard, mouse, touch and pen
  scenarios send real input, and the display scenario extends the desktop, so say so before
  running them.
- The Windows backends (`agent-hardware-windows`, with the camera DLLs `agent-hardware-vcam`
  and `agent-hardware-mfcam`) build natively on Windows: `cargo test -p
  agent-hardware-windows`. Tests that need ffmpeg or a virtual audio cable skip, saying so,
  without them; tests that write HKCU registrations remove them. Never install drivers
  (usbip-win2, com0com, `drivers/idd`), change boot or signing settings, or elevate on
  the user's behalf, and do not run `install`, `uninstall`, `setup` or `teardown` without
  `--print` unasked: say what would verify a backend and let them do it.
- A new requirement of a backend goes into `requirements()` of its OS crate, with how it
  is installed, so `install` and `setup --print` list it.
- `agent-hardware-wasm` builds for `wasm32-unknown-unknown` (`bun run --cwd site wasm`), for the
  site's unkernel page: code in `agent-hardware-core` and `agent-hardware-usb` must keep building
  there, so no threads, files or `std::time` clock in what a device needs (`web-time` instead),
  and no tokio `net` in `agent-hardware-usb`. `bun run --cwd site test:unkernel` has Linux enumerate
  every kind there, byte for byte, on any OS: run it after changing a descriptor.
- A workspace `cargo build` puts the camera DLLs beside `agent-hardware.exe`; `-p
  agent-hardware` alone leaves them in `deps\`, where the backends also look.
- `cargo clippy --workspace` must be clean, on Linux (WSL) and on Windows.
- macOS backends that need entitlements (`iohid`, `cmio`) run only from `AgentHardware.app`,
  which `packaging/macos/build-app.sh` builds: with a development profile for this machine
  (both entitlements), or with Developer ID profiles and `--notarize` for any Mac (cameras
  only, HID being development-only). Releases build the notarized one in CI, universal
  (`--universal`).
- Releases ship static musl Linux builds, Windows x64 and arm64, and the universal macOS app.
  Keep the code free of C dependencies, so musl needs no C toolchain, and check a change to
  the release targets with `cargo clippy --target <triple>` for each (CONTRIBUTING.md,
  "Release builds").

## Conventions

- A new device kind starts in core (`DeviceKind`, `State`, `InputEvent`), then gets a USB
  class in `agent-hardware-usb` where a standard class exists, then native backends.
- Every CLI command returns exactly one `Envelope`. New failure classes get an `ErrorCode`
  and a row in the SKILL.md table.
- Backends map core enums with exhaustive `match`es, with no wildcard arms, so a new key or
  button fails to compile until every backend handles it.
- Comments say why, cite the spec (USB 2.0 ch. 9, HID 1.11, kernel docs) for byte layouts,
  and stay in step with the code.
- Line endings are LF, on every OS (`.gitattributes`). Scripts that write files must write
  LF too: on Windows, Python's text mode writes CRLF unless opened with `newline=''`.
- Check for existing helpers before adding new ones, and remove dead code rather than keeping
  old APIs. When moving code, update every caller instead of leaving a re-export behind.
- Prefer early returns and guard clauses over nested conditionals.

## Releases

- Every change that ships gets a changelog entry, `.tegami/<slug>.md` (the `changelog`
  skill says how). Don't edit `version` in `package.json` or `Cargo.toml` by hand: merging
  the release PR bumps both. Change it yourself only when the user asks.
- The release flow is in [docs/RELEASING.md](docs/RELEASING.md). Releases publish to npm
  (`npm/`, the package with every platform's build) and as GitHub Release archives.

## Commits

Commit after each milestone: once a coherent step works and the checks pass, commit it
before starting the next one. Prefer committing on the currently checked out branch, unless
told otherwise.

## Documentation

When changing user-facing behaviour, update the docs in the same change: README.md (the
overview), API.md (every device, backend and command, and setup), CONTRIBUTING.md (building
and testing), docs/DESIGN.md, skills/agent-hardware/ (SKILL.md, kept short, and references/
for detail), AGENTS.md. Documentation must not go stale. README.md ships in the npm package and
release archives, so its links are absolute GitHub URLs.
