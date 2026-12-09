---
packages:
  agent-hardware: minor
---

### Display layout on Windows and Linux

`--position`, `--mode`, `--rotate` and `--primary` on `plug display` and `configure`, and `host displays`, now work on Windows (`displayconfig`) and on Linux through RandR, Mutter, KWin and wlr-output-management; `--scale` where the compositor has one, and `--compositor` to override the one found.
