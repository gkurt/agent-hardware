---
packages:
  agent-hardware: patch
---

### `setup` on macOS restarts smart card readers that stopped listening

When `plug smartcard` failed because no reader was listening, `sudo agent-hardware setup` left the reader service as it was if the driver was already up to date. It now restarts the service, and `card_readers_listening` in its answer says whether the readers came back.
