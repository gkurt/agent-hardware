---
packages:
  agent-hardware: minor
---

### Gamepads with a battery of their own

`plug gamepad --battery` gives the gamepad its own battery, and `battery pad1 15 --plugged` sets its charge and charging state. The host reads it as a HID Battery Strength report, so Linux shows it as the device's battery (a `power_supply` of scope Device), not the system's. It works over USB, iohid and in a VM; uinput and the Xbox models refuse it.
