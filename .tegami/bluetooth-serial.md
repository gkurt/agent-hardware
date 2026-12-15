---
packages:
  agent-hardware: minor
---

### Bluetooth serial ports

`plug serial --via bluetooth` is a Bluetooth Classic device with the Serial Port Profile, in range of a Bluetooth adapter, as an HC-05 module is. A host finds it by inquiry, pairs by Secure Simple Pairing (Just Works, numeric comparison or passkey entry, as `--io` chooses), finds its service through SDP and opens RFCOMM channel 1. `send`, `read`, `expect` and `signal` then work as on any serial port, and `ble <id>` changes what the host hears of it, as it does for a BLE peripheral.
