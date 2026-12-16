---
packages:
  agent-hardware: patch
---

### A Windows guest says which devices it cannot use

`plug display` with `--vm` now carries a `warning` when the guest was started with `--os windows`, as it does on a Windows computer, because Windows has no driver for the display.
