---
packages:
  agent-hardware: patch
---

### macOS releases leave out the backends that wait on Apple

`iohid` and `dext` need entitlements Apple grants only to development builds, so a release could never use them. A release now leaves them out: `status` does not list them, `plug` does not mention them, and `install` and `setup --print` no longer list the Ethernet driver. On a release, `plug touchscreen` and the other HID kinds say macOS has no backend for them, as it has none. A development build of `AgentHardware.app` has both, and the guide's new `development-builds` reference (`agent-hardware skills get development-builds`) covers them. There, `plug gamepad --model dualsense` with no `--via` now goes to `iohid`, rather than asking for a `usb` backend.
