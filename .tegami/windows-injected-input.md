---
packages:
  agent-hardware: minor
---

### Driver-free keyboards, mice, touchscreens and pens on Windows

Without usbip-win2, `plug keyboard` and `plug mouse` now inject input with `SendInput` (`--via sendinput`), and `plug touchscreen` and `plug pen` drive a synthetic pointer device (`--via pointer`, Windows 10 1809+): no driver, no administrator. The input is visibly injected (no device appears), elevated windows ignore it unless agent-hardware runs elevated, and `plug` says so in its warning. `usb` still comes first where it is available.
