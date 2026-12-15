---
packages:
  agent-hardware: minor
---

### Bluetooth earbuds

`plug headset --via bluetooth` is a pair of wireless earbuds in range of a Bluetooth adapter: a Bluetooth Classic A2DP sink with AVRCP. A host pairs with them and plays to them as to any Bluetooth headphones, and `record` gets what it plays, decoded from SBC at 48 kHz. `press` sends play, pause and volume buttons over AVRCP, and with absolute volume the earbuds keep the volume the host sets and tell the host when their own buttons change it.
