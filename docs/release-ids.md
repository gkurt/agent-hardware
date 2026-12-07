# USB ids for a release

agent-hardware's devices use pid.codes' vendor id 0x1209 with its test product ids
0x0001-0x000F (the display uses 1d50:614d, the id the gud driver binds). pid.codes reserves
the test ids for private testing: they "MUST NOT be used on any device that will be
redistributed". A release needs product ids allocated to agent-hardware. Until then the
daemon's defaults stay on the test ids, and `--vendor-id`/`--product-id` override them.

## What blocks the request

pid.codes takes requests as pull requests to
[pidcodes/pidcodes.github.com](https://github.com/pidcodes/pidcodes.github.com) and rejects
any that lack:

- a **public source repository** (this one has no remote yet), and
- a **LICENSE file** with a recognised open source license (the workspace declares none:
  neither a `LICENSE` file nor `license` in `Cargo.toml`).

agent-hardware is software only. pid.codes "may ask for further justification" for a PID
on a software project, and for several PIDs. The justification is below.

## Which ids, and why separate ones

One product id per device kind, 15 in all (keyboard, mouse, gamepad, camera, microphone,
speaker, storage, serial, touchscreen, pen, security key, GPS, sensors, battery, smart card
reader, without the display):

- The devices are real USB devices to the host. Operating systems keep per-VID:PID state:
  Windows caches the installed driver and the device's settings per VID:PID (and serial),
  and udev rules and libccid's reader list match on them. One id shared by a keyboard and a
  camera would make the host apply one's driver and state to the other.
- libccid drives only smart card readers its list names by VID:PID (see below), so the
  reader needs an id of its own to go on that list.
- Several kinds share one class (keyboard, mouse, gamepad, touchscreen, pen and sensors
  are all HID), and tools such as `lsusb` and Windows' Device Manager tell them apart by id.

The Xbox 360 controller (`plug gamepad --xinput`) can keep the gamepad's id: xpad and
Windows bind it by its interface class and the XUSB10 compatible id, not by VID:PID.

## The pull request

Pick 15 consecutive free numbers from <https://pid.codes/1209/> (not 0x0xxx or 0x1xxx,
which are reserved), then add:

`org/<OrgName>/index.md`:

```markdown
---
layout: org
title: <owner's name or organisation>
site: <url>
---
<one line about the owner>
```

`1209/<PID>/index.md`, one per kind (title without the owner, which pid.codes prefixes):

```markdown
---
layout: pid
title: agent-hardware Keyboard
owner: <OrgName>
license: <the LICENSE file's license, e.g. MIT OR Apache-2.0>
site: <repository url>
source: <repository url>
---
A virtual USB keyboard that agent-hardware emulates (USB/IP or QEMU usbredir), so software
under test and AI agents see real hardware. Source: crates/agent-hardware-usb.
```

and so on for the other kinds, with the justification above in the pull request.

## Then, in the code

- `crates/agent-hardware/src/daemon.rs`: the default `product_id` per kind.
- `crates/agent-hardware-linux/src/sys.rs`: the reader id that `setup` adds to libccid.
- The tests and docs that name 1209:00xx (`grep -rn "1209:00" crates docs skills`).

## libccid upstream

libccid (pcsc-lite's CCID driver) runs only readers named in its `Info.plist`, so today
`setup` adds 1209:000f there, and again after every libccid upgrade. With an allocated
id, the reader can go on libccid's own list:

1. Open an issue or pull request at [LudovicRousseau/CCID](https://github.com/LudovicRousseau/CCID)
   adding the reader to `readers/supported_readers.txt`, with the output of libccid's
   `parse` tool for the reader (as `readers/<name>.txt`), the form the project's
   other readers use. Plug the reader, then run `parse` from a libccid source build.
2. Once a libccid release with the reader reaches distributions, `setup` can skip its
   Info.plist edit when the list already names the reader. Keep the edit for older
   libccid versions.

Nothing in this step depends on the pid.codes request beyond the id itself. A test id
cannot go upstream, because anyone may use it.
