---
packages:
  agent-hardware: minor
---

### BLE peripherals

`plug ble` puts a BLE peripheral in range of one of the session's Bluetooth adapters, and the host's scans find it with its name, services, appearance, manufacturer data and signal strength. `--gatt` gives its services: a preset (`heart-rate`, `battery`, `thermometer`, `uart`) or a JSON file. With no adapter plugged, it fails with the new `NO_ADAPTER` error. Unplugging an adapter unplugs its peripherals too. A host connects to a peripheral, discovers its services, reads and writes its characteristics and subscribes to them, and `get` shows what it did. `ble <id>` changes a peripheral while a host uses it: `set` and `notify` a characteristic's value, `fail` its reads and writes with an ATT error, `advertise on|off`, `rssi`, `range out|in` and `disconnect`. A characteristic whose UUID is in several services is named `<service>/<uuid>`. Peripherals do not pair yet.
