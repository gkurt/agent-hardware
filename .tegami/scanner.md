---
packages:
  agent-hardware: minor
---

### Scanners

`plug scanner` adds a USB scanner that speaks eSCL, the driverless scan protocol of USB multifunction printers, over IPP-over-USB. Windows 11 makes a WIA scanner of it, so Windows Scan and other WIA apps scan from it, and on Linux ipp-usb and sane-airscan reach it. `plug printer --scanner` makes a multifunction printer that prints and scans. `load` puts a PNG, JPEG or PDF on the glass, or a stack of pages in the document feeder with `--adf`; until then the glass holds a test page. Each page is rendered as the app asks: 75 to 600 dpi, colour, grey or black and white, any region, as JPEG, PNG or PDF. `scans` lists what apps scanned and saves each page as they got it. `scanner` sets jam, cover-open and offline, which the host sees in the scanner's status. The CLI now needs Rust 1.92 to build. On macOS the scanner is the same eSCL scanner on a localhost port (`--via network`), announced with Bonjour on the Mac only, and Image Capture and Preview scan from it, from the glass and the feeder.
