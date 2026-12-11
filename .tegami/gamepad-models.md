---
packages:
  agent-hardware: minor
---

### Gamepads as real controllers

`plug gamepad --model dualsense` (or `dualshock4`, `switch-pro`, `xbox-series`, `xbox-elite2`, `xbox360`) makes the gamepad a real controller over USB. Linux binds `hid-playstation`, `hid-nintendo` or xpad, as it does for the hardware. `--xinput` still works, as `--model xbox360`.

- The DualSense, DualShock 4 and Switch Pro have motion sensors (`sensor pad1 gyro 0 0 90`). The PlayStation pads have a touchpad (`touch`, `tap`, `swipe`, `pinch`).
- Gamepads gain `share`, `mic`, `touchpad` (click) and the paddles `p1` to `p4`, on the models that have them. The generic HID gamepad has all of them, as buttons 17 and up, and so does uinput.
- `get` shows what the host sets: rumble, lightbar, player LEDs, mic LED and the DualSense's adaptive-trigger effects.
- The PlayStation and Switch pads report their battery in their own format, and `battery` sets it.
- On macOS, an entitled `AgentHardware.app` plugs the DualSense, DualShock 4 and Switch Pro over `iohid`, and the GameController framework takes each for the real controller. The Switch Pro's sticks do not reach GameController yet.
