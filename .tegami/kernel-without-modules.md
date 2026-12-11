---
packages:
  agent-hardware: patch
---

### Honest advice on kernels that can't load modules

On a Linux kernel built without module support, such as a Firecracker microVM's in a cloud sandbox, `status` and `plug` no longer suggest `sudo agent-hardware setup` for `usb` and `uinput`. They say the kernel lacks the module, and the `fix` points to a QEMU guest (`vm start`, then `plug --vm`). When the kernel has neither `uinput` nor `vhci-hcd`, `setup` refuses with `BACKEND_UNAVAILABLE` before changing anything. Before, it wrote its udev rules and then failed at `modprobe`. `install` no longer offers a `linux-modules-extra` package for such a kernel. The setup script no longer runs `modprobe` for a module built into the kernel.
