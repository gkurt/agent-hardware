---
packages:
  agent-hardware: patch
---

### Kernels that can't load modules

`status`, `install` and `setup` now see two more kinds of kernel that can't load modules: one that has switched loading off with `kernel.modules_disabled`, as Vercel Sandbox's does, and one with no `/lib/modules/<release>`, as in gVisor (Modal, Claude Code on the web) or a container. They say it can't load modules, and point to a QEMU guest. Before, they suggested `sudo agent-hardware setup` and a modules package that doesn't exist.
