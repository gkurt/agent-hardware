---
packages:
  agent-hardware: patch
---

### npm: systems with no build say so

On an Intel Mac, Windows on Arm or a musl Linux such as Alpine, `agent-hardware` says there is no build for the system, rather than failing to spawn; the install script warns of a glibc older than the 2.35 the Linux builds link against.
