---
packages:
  agent-hardware: patch
---

### A busy computer no longer makes a USB device stop answering

`plug`, `get` and `unplug` could hang for minutes when the OS was slow. The daemon asked the OS about a device, such as a USB stick's drive letter, on the same thread that had to answer the OS for that device, so each waited for the other. Devices now answer on threads of their own.
