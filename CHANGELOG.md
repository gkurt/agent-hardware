## agent-hardware@0.3.0

### Intel Macs, Windows on Arm, and any Linux distribution

The macOS app is universal, for Apple silicon and Intel; Windows has an Arm64 build, its camera DLLs included; and the Linux builds are static (musl), so they run on Alpine and on distributions with an older glibc. On an OS or CPU with no build, `agent-hardware` says so.

### The guide says Windows' Voice Clarity silences a USB microphone's tone and noise, and to use `--via cable` for them



### Keyboards press F13 to F24

Keys on no ordinary keyboard, for testing without disturbing an app and for the shortcuts macro pads bind; macOS has F13 to F20. A `press` or `hold` that fails part way releases the keys it pressed.

## agent-hardware@0.2.0

### Virtual hardware for AI agents

The first release of agent-hardware: plug emulated devices into this computer or a QEMU guest, as hardware the OS treats as real, and drive them from the command line, one JSON envelope per command. Each session has its own daemon, and `stop` unplugs everything it plugged.

**Devices**

- **Keyboards** that `type` through the layout the OS uses (US, UK, German, French, Spanish, Italian and Turkish Q, AltGr included), with `press`, `hold` and `release` for combinations, and the keyboard LEDs read back.
- **Mice**, relative or absolute (`plug mouse --absolute`, a USB tablet that moves `--to x,y`), with five buttons and both wheels.
- **Gamepads**, HID or an Xbox 360 controller for XInput games (`--xinput`), with sticks and triggers, and rumble read back.
- **Touchscreens** (ten fingers: `tap`, `swipe`, `pinch`, `touch`) and **pens** (hover, pressure, tilt, barrel button, eraser).
- **Webcams** and **microphones** fed a pattern, a tone or a file (`feed`); **speakers** whose output is recorded to WAV (`record`).
- **USB sticks** from a folder or a disk image (`files` reads back what the app left), **serial ports** (`send`, `read`, `expect`, `signal`), **GPS receivers** that drive a route (`position`), **security keys** for passkeys (FIDO2, with `approve`), **smart card readers** with a PIV card (`card`), **sensor hubs** (accelerometer, gyroscope, magnetometer, light) and **batteries**.
- **Monitors** with a mode, position, rotation, scale and primary choice, read back with `screenshot` and `record`, and `host displays` for the layout the OS has.

**Platforms**

- **Linux**, including WSL2: emulated USB devices through USB/IP and the kernel's own drivers, or lighter `uinput`, pseudo-terminal and PipeWire/PulseAudio devices with no setup.
- **Windows 11**: emulated USB devices through usbip-win2, or no driver at all: DirectShow and Media Foundation cameras, virtual audio cables, com0com serial ports, `SendInput` keyboards and mice, and synthetic touch and pen pointers; monitors on agent-hardware's own Indirect Display driver.
- **macOS** (Apple silicon): posted keyboard and mouse input, pseudo-terminal serial ports and GPS, disk-image USB sticks, virtual displays, audio devices and smart cards; HID devices and cameras from the signed `AgentHardware.app`.
- **QEMU guests** (`vm start`, `plug --vm`): the same USB devices in a Linux guest, with `vm exec`.

**For agents**

- `status` lists the backends and how to enable the rest; `install` and `setup` put the requirements in place.
- `get`, `wait --until` and `timeline` show what the OS did with each device; `configure` makes a microphone or speaker the default and puts the old one back.
- `batch` runs several commands in one call, `mcp` serves every command as a Model Context Protocol tool, and `skills get` prints the agent guide.
- Installs from npm (`npm install -g agent-hardware`) for Linux x86_64 and arm64, Windows x86_64 and Apple silicon Macs, and as archives on the GitHub Release.
