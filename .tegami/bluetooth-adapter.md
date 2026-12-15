---
packages:
  agent-hardware: minor
---

### A Bluetooth adapter

`plug bluetooth` plugs a USB Bluetooth adapter that the OS's own Bluetooth stack drives: BlueZ through `btusb` on Linux, BthUSB on Windows. It is a Bluetooth 4.2 dual-mode controller, and `get` shows what the host set it to. Windows 11 and BlueZ both take it. On Windows it is refused while the computer has a radio of its own, since Windows uses one at a time. It works in QEMU guests too (`--vm`): an event that ends on a full USB packet is followed by a zero-length one, which QEMU's USB redirection waits for.
