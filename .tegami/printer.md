---
packages:
  agent-hardware: minor
---

### Printers

`plug printer` adds a USB printer: IPP over USB, which CUPS reaches through ipp-usb with no driver, and a raw interface that Linux's usblp makes `/dev/usb/lp0` of. `jobs` lists what the host printed and saves each document, with a PNG of each page of a PWG or Apple raster job. `printer` sets out-of-paper, jam, offline and toner-low, which the host sees as the printer's IPP state and USB port status.
