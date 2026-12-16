---
packages:
  agent-hardware: minor
---

### Xbox Series and Elite 2 pads on macOS

`plug gamepad --via iohid --model xbox-series` and `--model xbox-elite2` work on macOS, from an entitled `AgentHardware.app`. A wired Xbox pad is not a HID device, so each is what the real one is over Bluetooth: the Series pad 045e:0b13 and the Elite 2 045e:0b05, with the real pads' report descriptors, and `get` shows the protocol `xbox-bluetooth-hid`. The GameController framework takes each for the real controller. On macOS 27.2 a GameController app read every button, both sticks and triggers, the Series' share button and the Elite's paddles, and rumbled both grips and both triggers, which `get` shows. Chrome gives the pads the standard mapping. The Xbox button opens the Games app, as a real one's does, and apps do not see it. `--model xbox360` is still refused there, since that pad was never HID.
