# Agent instructions

agent-hardware: virtual peripherals for AI agents, a sibling of agent-desktop and
agent-browser. Read [docs/DESIGN.md](docs/DESIGN.md) before changing architecture; its
principles (one envelope per command, state in core, daemon per session, honest defaults)
are settled.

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
- A workspace `cargo build` puts the camera DLLs beside `agent-hardware.exe`; `-p
  agent-hardware` alone leaves them in `deps\`, where the backends also look.
- `cargo clippy --workspace` must be clean, on Linux (WSL) and on Windows.

## Conventions

- A new device kind starts in core (`DeviceKind`, `State`, `InputEvent`), then gets a USB
  class in `agent-hardware-usb` where a standard class exists, then native backends.
- Every CLI command returns exactly one `Envelope`. New failure classes get an `ErrorCode`
  and a row in the SKILL.md table.
- Backends map core enums with exhaustive `match`es, with no wildcard arms, so a new key or
  button fails to compile until every backend handles it.
- Comments say why, cite the spec (USB 2.0 ch. 9, HID 1.11, kernel docs) for byte layouts,
  and stay in step with the code.
