---
packages:
  agent-hardware: patch
---

### QEMU guests boot under WHPX on Windows

`vm start` on a Windows host gave the guest a CPU with VMX, which WHPX cannot run, so the guest stopped before its firmware started. The guest's CPU now leaves VMX and SVM out under WHPX.

### `configure --default` works right after plugging a USB microphone or speaker on Windows

`plug` now returns once Windows has made the device's sound endpoints, so `configure --default` no longer fails with "no endpoint yet". A headset waits for both of its endpoints.

### The headset is verified on Windows

Windows binds a USB headset as a headset: "Headset Earphone" and "Headset Microphone", with its call controls under Windows' own HID telephony driver. The DualSense, DualShock 4 and Switch Pro models work on Windows too. The Xbox Series and Elite 2 models are confirmed not to, and their warning says so.
