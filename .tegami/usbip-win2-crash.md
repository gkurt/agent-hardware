---
packages:
  agent-hardware: patch
---

### A blue screen in usbip-win2 is avoided

usbip-win2 0.9.8.1 has a bug that can crash Windows (`PFN_LIST_CORRUPT`) while any device plugged with `--via usb` sends data. agent-hardware now attaches devices in usbip-win2's low-latency mode, which does not have the bug.

### A USB stick has its drive letter once plug returns

On Windows, `plug storage --via usb` sometimes returned a moment before the disk had its drive letter, so `os.disks` was empty. It now waits for the letter, for up to three seconds.
