---
packages:
  agent-hardware: patch
---

### WSL: no linux-modules-extra hint for kernel modules

On WSL, `install` and `setup --print` no longer say that Debian and Ubuntu ship the `vhci-hcd` and `gud` modules in linux-modules-extra. WSL runs Microsoft's kernel, and no distribution package adds modules to it. The requirement still says to use a full Linux VM or a custom WSL kernel.
