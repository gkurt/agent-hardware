---
packages:
  agent-hardware: patch
---

### vm exec takes any characters in a Windows guest

`vm exec` failed in a Windows guest when an argument had a character outside ASCII, because the guest agent's serial port there carries only seven bits of each byte.
