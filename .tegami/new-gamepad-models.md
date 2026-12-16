---
packages:
  agent-hardware: minor
---

### DualSense Edge, Switch 2 Pro and Steam Controller

`plug gamepad --model` takes three more controllers. `dualsense-edge` is a DualSense with function buttons (`fn1`, `fn2`) and two paddles. `switch2-pro` has the C button and the GL and GR paddles. `steam-controller` is Valve's 2026 controller, with four paddles, a quick access button and two trackpads: finger 0 of `touch` is on the left one and finger 1 on the right. All three have motion sensors, rumble and a battery that `battery` sets.

Games that use SDL 3 read all three (the Switch 2 Pro where SDL can use libusb), and so do Linux's own drivers. The Steam Controller needs Linux 7.3 for that and the Switch 2 Pro Linux 7.4. Windows has no driver of its own for the last two, so a browser there does not read them.
