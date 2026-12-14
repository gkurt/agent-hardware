---
packages:
  agent-hardware:
    type: patch
---

### The tunnel after switching builds, and the camera before a restart

`plug network --via tunnel` works after switching between a development build of `AgentHardware.app` and a release. macOS lets only the app that saved the VPN configuration start it, and refused the other's start with "The VPN app used by the VPN configuration is not installed". `plug` now removes that configuration and saves its own, which macOS asks the user to allow again. It also caught that refusal only by chance, since macOS undoes such a start within milliseconds, and otherwise waited out its 30 seconds.

When `setup` has replaced an earlier camera extension, `status` and `plug camera` now say to restart the Mac, not to build the app. Before `setup`, they say to run it if the app carries the extension.

Verified on macOS 27.2 with the notarized v0.5.0 release: once the configuration was replaced, the tunnel plugged, carried ping, and passed the probe's network scenarios.
