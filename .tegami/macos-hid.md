---
packages:
  agent-hardware: minor
---

### Gamepads, security keys and the other HID devices on macOS

Releases now make HID devices on macOS (`--via iohid`), with the entitlement Apple granted for them: gamepads (the PlayStation, Switch Pro, Xbox Series and Elite 2 models too), security keys, pens, touchscreens, sensors and batteries. macOS itself does nothing with a touchscreen or a sensor hub, so those reach only apps that read HID devices.

Keyboards and mice are now devices too, rather than posted input, so apps that read devices directly see them. `--via cgevent` still posts input.

### The macOS headset has call buttons and a battery

`plug headset` on macOS now takes `press`, `hold` and `--battery`. Its buttons and battery are a HID device beside its microphone and speaker.
