---
packages:
  agent-hardware: minor
---

### Printers

`plug printer` adds a USB printer that is an IPP Everywhere printer over IPP-over-USB. Windows 11 gives it a print queue with its IPP class driver, and on Linux CUPS reaches it through ipp-usb, with no driver either way. A raw interface also becomes `/dev/usb/lp0` on Linux, unless ipp-usb runs: it detaches usblp from a printer it takes, a real one too, and `get` then says so instead of naming a node that is gone. `jobs` lists what the host printed and saves each document as it came, with a PNG of each page of a PWG or Apple Raster job; PDF and PostScript are saved, not rendered. `printer` sets out-of-paper, jam, offline and toner-low, which the host sees as the printer's IPP state and USB port status, and a job sent meanwhile waits until `printer ready`. On macOS a printer is the same IPP printer as a network printer on a localhost port (`--via network`), announced with Bonjour on the Mac only; `plug` adds a print queue for it, which apps list, where the user is an admin (the `_lpadmin` group), and `lp` prints to it either way.
