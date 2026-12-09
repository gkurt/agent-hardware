---
packages:
  agent-hardware: minor
---

### Absolute mice: `plug mouse --absolute` and `move --to x,y`

`plug mouse --absolute` plugs a mouse that reports where it is rather than how far it moved, as QEMU's USB tablet does, and `move <id> --to x,y` puts the pointer at a point of the main display (0..1, 0,0 top left); `click`, `hold` and `scroll` then act there. It is a USB HID device over `usb`, absolute axes over `uinput`, and absolute input over `sendinput` and `cgevent`. A relative mouse refuses `--to`, an absolute one refuses `dx dy`, and an absolute mouse refuses clicks until it has been moved once.
