---
packages:
  agent-hardware: patch
---

### Input from a just-plugged device is no longer lost

A USB keyboard, mouse, gamepad, headset or other HID device could lose a press or a release sent while the host was still opening it. The host had dropped the report, but the device counted it as delivered. On Linux this happened when the host stopped polling the device just as the report went out, which can happen while programs open and close it after a plug. The device now sends such a report again, so the host sees every press and its release in order.
