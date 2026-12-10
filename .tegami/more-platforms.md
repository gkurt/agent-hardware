---
packages:
  agent-hardware: minor
---

### Intel Macs, Windows on Arm, and any Linux distribution

The macOS app is universal, for Apple silicon and Intel; Windows has an Arm64 build, its camera DLLs included; and the Linux builds are static (musl), so they run on Alpine and on distributions with an older glibc. On an OS or CPU with no build, `agent-hardware` says so.
