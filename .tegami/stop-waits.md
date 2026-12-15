---
packages:
  agent-hardware: patch
---

### stop waits until everything is unplugged

`stop` returned while the daemon was still unplugging devices and powering off VMs. A command sent right after it could reach that daemon and fail with `DAEMON_UNAVAILABLE`. It now returns once the daemon is done, so the next command starts a new one.
