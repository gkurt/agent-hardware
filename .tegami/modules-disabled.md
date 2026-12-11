---
packages:
  agent-hardware: patch
---

### Kernels that switched module loading off

`status`, `install` and `setup` now see a kernel that has switched module loading off with `kernel.modules_disabled`, as Vercel Sandbox's does. They say it can't load modules, and point to a QEMU guest. Before, they suggested `sudo agent-hardware setup` and a modules package that doesn't exist.
