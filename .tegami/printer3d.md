---
packages:
  agent-hardware: minor
---

### 3D printers

`plug printer3d` plugs a filament 3D printer that speaks Marlin's G-code over a serial port, for Pronterface, Cura and OctoPrint. With `--via network` it is a print server with OctoPrint's API, which slicers such as PrusaSlicer and OrcaSlicer upload to. `printer3d` makes it run out of filament, jam, halt or lose power, pauses, resumes and cancels a print, and runs it up to 10,000 times as fast. `jobs` lists each print's layers, size, filament and time, and `--out` saves its G-code and a picture of what it laid.
