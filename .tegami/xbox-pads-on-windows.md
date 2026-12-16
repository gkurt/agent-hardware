---
packages:
  agent-hardware: minor
---

### The Xbox Series and Elite 2 gamepads work on Windows

`plug gamepad --model xbox-series` and `--model xbox-elite2` now work on Windows, on the computer and in a guest. Windows' own Xbox controller driver starts them, and games and browsers see them as XInput controllers, with rumble. The pads now speak the whole start of the protocol, and list the interface with which a controller for a PC opts out of Xbox authentication, as Microsoft's specification says. Windows' gamepad APIs do not show the Series' share button or the Elite 2's paddles; Linux does.
