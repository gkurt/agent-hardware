---
packages:
  agent-hardware: minor
---

### BLE peripherals

`plug ble` puts a BLE peripheral in range of one of the session's Bluetooth adapters, and the host's scans find it with its name, services, appearance, manufacturer data and signal strength. `--gatt` gives its services: a preset (`heart-rate`, `battery`, `thermometer`) or a JSON file. With no adapter plugged, it fails with the new `NO_ADAPTER` error. Unplugging an adapter unplugs its peripherals too. A host connects to a peripheral, discovers its services, reads and writes its characteristics and subscribes to them, and `get` shows what it did. Peripherals do not pair, and send no notifications yet.
