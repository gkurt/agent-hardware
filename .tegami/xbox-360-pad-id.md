---
packages:
  agent-hardware: patch
---

### Browsers on Windows see an Xbox 360 gamepad plugged after a HID gamepad

On Windows 11, browsers did not see a gamepad plugged with `--model xbox360` (or `--xinput`) if a plain `plug gamepad` had come before it. Both gamepads had the same USB id. The Xbox 360 controller now has its own, `1209:0017`. If your app or test looks for the old id, `1209:0003`, pass `--product-id 0003`.
