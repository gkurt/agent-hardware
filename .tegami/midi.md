---
packages:
  agent-hardware: minor
---

### MIDI devices

`plug midi` makes a USB MIDI 1.0 interface, which apps list as a MIDI port in both directions: DAWs, browsers through Web MIDI, `amidi` and Windows' MIDI APIs. `--ports N` gives it up to 16 ports. `midi midi1 note-on C4` sends one message: notes, control changes, program changes, pitch bend, aftertouch, SysEx and the system messages, or raw bytes. `play midi1 "C4 E4 G4:500 r C4+E4+G4"` plays a score with its timing. What the host plays is decoded into messages with timestamps: `get` shows the latest, `read` takes them, and `expect midi1 "note-on C4"` waits for one. `release midi1` lets go of the notes held. MIDI 2.0 is not spoken. It is verified on Linux through ALSA's rawmidi, and on Windows through WinMM and Chrome's Web MIDI, both ways. The probe has a Web MIDI scenario. On macOS the device is CoreMIDI virtual ports (`--via coremidi`), a source and a destination per port, which needs no setup; it passes the probe's Web MIDI scenario in Chrome.
