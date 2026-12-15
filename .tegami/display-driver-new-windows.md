---
packages:
  agent-hardware: patch
---

### setup installs the display driver on a new Windows

`setup` could not trust the display driver's test certificate on a Windows that had never trusted a publisher before, so installing the driver failed with "Access is denied". It now adds the certificate in a way that works there.
