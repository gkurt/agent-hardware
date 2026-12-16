---
packages:
  agent-hardware: minor
---

### USB devices on macOS, once Apple grants the entitlement (untested)

macOS has a `usb` backend: `plug gamepad --via usb` and `plug storage --via usb` make the same USB device that Linux and Windows get. It sits on a USB host controller of agent-hardware's own, made with Apple's `IOUSBHostControllerInterface`, so macOS enumerates the device and binds its own drivers. Every gamepad `--model` is offered, the Xbox 360 pad too, as it is over USB. Cameras and audio devices stay on `cmio` and `hal`, since isochronous transfers are reported not to work through that interface. The backend needs the `com.apple.developer.usb.host-controller-interface` entitlement, which Apple grants on request. Without it, `status` lists `usb` as unavailable and says why. Apple has not yet granted it, so no Mac has enumerated a device on the controller. Until one has, `auto` keeps `iohid` and `diskimage`, and `plug --via usb` warns that the backend is untested. A stick's `get` has its `/dev/diskN` and where it is mounted, and `unplug` ejects it first. If macOS takes the controller down, `send` fails with `DEVICE_GONE` and `get` says why. On macOS, `plug gamepad --model …` with no `--via` lets `auto` choose for a model with a HID form, and asks for `usb` for `xbox360` and `switch2-pro`, which `iohid` refuses. `install` and `setup --print` list the HID and USB host controller entitlements.
