---
packages:
  agent-hardware: patch
---

### A Windows guest says which devices it cannot use

`plug display` and `plug gamepad --model xbox-series` or `xbox-elite2` with `--vm` now carry a `warning` when the guest was started with `--os windows`, as they do on a Windows computer: Windows has no driver for the display, and gives apps these gamepads only once they have authenticated themselves as licensed hardware. The gamepads' warning now gives that reason.
