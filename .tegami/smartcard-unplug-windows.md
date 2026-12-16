---
packages:
  agent-hardware: patch
---

### Unplugging a smart card reader no longer blocks other devices on Windows

With `--via usb` on Windows, unplugging a smart card reader while Windows was still reading its card kept every other USB device from working for a minute: `plug` failed with "Windows did not configure the device". `unplug` now takes the card out first and waits until Windows has finished with it, which takes about a quarter of a second.
