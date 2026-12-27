# USB ids for a release

agent-hardware's devices use pid.codes' vendor id 0x1209, with its test product ids
0x0001-0x000F. The display is the exception. It uses 1d50:614d, the id the gud driver binds.

pid.codes reserves the test ids for private testing. They "MUST NOT be used on any device
that will be redistributed". So a release needs product ids allocated to agent-hardware.
Until then, the daemon's defaults stay on the test ids. `--vendor-id` and `--product-id`
override them.

## What the request needs

pid.codes takes requests as pull requests to
[pidcodes/pidcodes.github.com](https://github.com/pidcodes/pidcodes.github.com). It rejects
any request without a public source repository and a LICENSE file with a recognised open
source license. agent-hardware has both. Its repository is
<https://github.com/gkurt/agent-hardware>, and its license is MIT.

agent-hardware is software only. pid.codes "may ask for further justification" for a PID on
a software project. It may also ask for it when a project wants several PIDs. The
justification is below.

## Which ids, and why separate ones

agent-hardware needs one product id per device kind, 20 in all. The kinds are keyboard,
mouse, gamepad, camera, microphone, speaker, headset, storage, serial, touchscreen, pen,
security key, GPS, sensors, battery, smart card reader, printer, scanner, MIDI interface
and 3D printer. The display is not among them. Today the printer uses 1209:0011, the headset 1209:0012, the
scanner 1209:0013, the MIDI interface 1209:0014 and the 3D printer 1209:0018, past the test ids, as the absolute mouse
uses 1209:0010. The reasons for
separate ids:

- The devices are real USB devices to the host. Operating systems keep state per VID:PID.
  Windows caches the installed driver and the device's settings per VID:PID (and serial).
  udev rules and libccid's reader list match on VID:PID too. If a keyboard and a camera
  shared one id, the host would apply one's driver and state to the other.
- libccid drives only the smart card readers that its list names by VID:PID (see below). So
  the reader needs an id of its own to go on that list.
- Several kinds share one class. Keyboard, mouse, gamepad, touchscreen, pen and sensors are
  all HID. Tools such as `lsusb` and Windows' Device Manager tell them apart by id.

The Xbox 360 controller (`plug gamepad --model xbox360`) needs an id of its own too, today
1209:0017. xpad and Windows bind it by its interface class and the XUSB10 compatible id, not
by VID:PID. But it used to share the gamepad's id, and then browsers on Windows 11 did not see
the controller if the HID gamepad had been plugged before it.

The other gamepad models (`dualsense`, `dualsense-edge`, `dualshock4`, `switch-pro`,
`switch2-pro`, `steam-controller`, `xbox-series`, `xbox-elite2`) use the real controllers' ids,
Sony's, Nintendo's, Valve's and Microsoft's. Their drivers (`hid-playstation`, `hid-nintendo`,
`hid-steam`, xpad) bind them only by those ids, so no id of our
own can stand in. A model is something the user asks for by name, so the default device stays
on 0x1209.

## The pull request

Pick 16 consecutive free numbers from <https://pid.codes/1209/>. Do not use 0x0xxx or 0x1xxx,
which are reserved. Then add these files.

`org/<OrgName>/index.md`:

```markdown
---
layout: org
title: <owner's name or organisation>
site: <url>
---
<one line about the owner>
```

`1209/<PID>/index.md`, one per kind. Leave the owner out of the title, because pid.codes
puts it in front:

```markdown
---
layout: pid
title: agent-hardware Keyboard
owner: <OrgName>
license: MIT
site: https://github.com/gkurt/agent-hardware
source: https://github.com/gkurt/agent-hardware
---
A virtual USB keyboard that agent-hardware emulates (USB/IP or QEMU usbredir), so software
under test and AI agents see real hardware. Source: crates/agent-hardware-usb.
```

Add one like this for each of the other kinds. Put the justification above in the pull
request.

## Then, in the code

- `crates/agent-hardware/src/daemon.rs`: the default `product_id` for each kind.
- `crates/agent-hardware-linux/src/sys.rs`: the reader id that `setup` adds to libccid.
- The tests and docs that name 1209:00xx (`grep -rn "1209:00" crates docs skills`).

## libccid upstream

libccid (pcsc-lite's CCID driver) runs only the readers named in its `Info.plist`. So today
`setup` adds 1209:000f there. It has to add it again after every libccid upgrade. With an
allocated id, the reader can go on libccid's own list:

1. Open an issue or pull request at [LudovicRousseau/CCID](https://github.com/LudovicRousseau/CCID)
   that adds the reader to `readers/supported_readers.txt`. Include the output of libccid's
   `parse` tool for the reader, as `readers/<name>.txt`. That is the form the project's
   other readers use. To get the output, plug the reader, then run `parse` from a libccid
   source build.
2. Once a libccid release with the reader reaches distributions, `setup` can skip its
   Info.plist edit when the list already names the reader. Keep the edit for older libccid
   versions.

Nothing in this step depends on the pid.codes request, beyond the id itself. A test id
cannot go upstream, because anyone may use it.
