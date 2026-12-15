---
packages:
  agent-hardware: minor
---

### Bluetooth keyboards and mice

`plug keyboard --via bluetooth` and `plug mouse --via bluetooth` are BLE keyboards and mice in range of a Bluetooth adapter, with the HID service (HID over GATT), a Battery service and a PnP ID. A host pairs with them as with any Bluetooth keyboard, and `type`, `press`, `move`, `click` and `scroll` send the USB device's reports to it. Until a host is connected and subscribed, input fails with the new `NOT_CONNECTED` error. A keyboard's `observed.leds` is what the host wrote to its output report. A GATT file's characteristics can have `descriptors` of their own, and where one service has several characteristics of one UUID, the second is named `<service>/<uuid>#2`.
