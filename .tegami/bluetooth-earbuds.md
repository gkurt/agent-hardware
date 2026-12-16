---
packages:
  agent-hardware: minor
---

### Bluetooth earbuds

`plug headset --via bluetooth` is a pair of wireless earbuds in range of a Bluetooth adapter: a Bluetooth Classic A2DP sink with AVRCP and a hands-free unit. A host pairs with them and plays to them as to any Bluetooth headphones, and `record` gets what it plays, decoded from SBC at 44.1 or 48 kHz. `press` sends play, pause and volume buttons over AVRCP, and with absolute volume the earbuds keep the volume the host sets and tell the host when their own buttons change it.

Calls go over the Hands-Free Profile: in a call, `record` gets the call's audio and the microphone hears what `feed` gives it, and `press hs1 hook` answers and hangs up. With `--battery`, the host shows the earbuds' charge, and `battery hs1` changes it. With `--ear-detection`, the earbuds know whether each is in an ear, out of it or in the case, and the new `wear` command moves them. They tell the host by AirPods' protocol, so software that reads AirPods' ear detection sees it, and they tell it their name. The USB Bluetooth adapter now carries voice (SCO) on its isochronous endpoints.
