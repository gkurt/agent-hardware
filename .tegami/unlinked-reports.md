---
packages:
  agent-hardware: patch
---

### Data the host drops is sent again

A USB device could lose what it was sending when the host stopped reading at the same moment. The host dropped the data, but the device counted it as delivered. Losses this caused:

- a press or a release from a keyboard, mouse, gamepad or headset just after it was plugged;
- a smart card's insertion notice;
- part of a printer's or scanner's IPP response;
- bytes on a serial port, or notes on a MIDI port, as an app closed it;
- a security key's response packet;
- a USB stick's data or status.

On Linux, the host stops reading when the last program that has a device open closes it, and it may cancel a read that times out. A device now sends such data again, first, as hardware does with data the host never acknowledged. A camera is the exception: the next frame replaces one that was spoiled.
