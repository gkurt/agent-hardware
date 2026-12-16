---
packages:
  agent-hardware: patch
---

### macOS: `plug gamepad --model` with no `--via`

On macOS, `plug gamepad --model dualsense` (or another model with a HID form) with no `--via` lets `auto` choose the backend, so it plugs through `iohid` where the app has the HID entitlement. Before, it asked for a `usb` backend that macOS does not have, and failed saying so. `xbox360` and `switch2-pro`, which have no HID form, still need a VM there.
