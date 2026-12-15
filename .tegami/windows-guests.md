---
packages:
  agent-hardware: minor
---

### Windows guests

`vm start --os windows` gives a guest hardware that Windows has drivers for: a SATA disk, an Intel network card, and a serial port for the guest agent. With `--cdrom` and an empty image, its seed disk installs Windows unattended, and `--guest-agent` adds the QEMU guest agent's installer, which `vm wait` and `vm exec` need. The install wipes the image and accepts Windows' licence.
