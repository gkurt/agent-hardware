---
packages:
  agent-hardware: minor
---

### Headsets

`plug headset` makes one USB device with a speaker, a microphone and call buttons, which apps treat as a headset. `feed` and `record` drive its two halves. `press hs1 mute` presses phone mute, and `hold hs1 hook` takes it off hook. `get` shows the off-hook, ring and mute LEDs the host sets. `--battery` gives it a battery of its own. It is verified on Linux, but not yet on Windows, and macOS has no backend for it. On macOS a headset is its sound half (`--via hal`): a microphone and a speaker of its name from the audio plug-in, which `feed` and `record` drive; it has no call buttons or battery there, and `plug` says so.
