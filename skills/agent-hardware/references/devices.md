# Devices

What each kind does, what `get` shows of it, and where it differs from what you might expect.

## Keyboard

A keyboard sends keys, not characters: the OS turns them into text through its layout.

- `type` reads the layout from this computer (Windows: the foreground window's; Linux: the
  system XKB setting, not a desktop's per-user one) and reports it as `layout` with
  `layout_source: host`. `--layout` (us, gb, de, fr, es, it, tr) overrides it, as for a VM's
  keyboard, which types `us` otherwise.
- A host layout with no table here (US-International, Dvorak) fails `UNSUPPORTED`
  (`details.host_layout`) rather than type garbled text; with `--layout` it types anyway.
- Each layout types what its keys give with Shift and AltGr, and accented letters through its
  dead keys (`é` on `de` is the acute dead key, then `e`). A character the layout can't type
  is rejected before anything is typed (`INVALID_ARGS`, `details.index`).
- `press` names keys by their US position (`press kbd1 y` is the key German keyboards label
  Z). `iso102` is the extra key beside the left Shift on ISO keyboards (`<>` on most
  European ones).
- `f13` to `f24` are on no ordinary keyboard, so pressing one disturbs no app; macro pads and
  global shortcuts often bind them. macOS sends `f13` to `f15` as Print Screen, Scroll Lock
  and Pause, and has no `f21` to `f24` (`UNSUPPORTED`).
- A `press` or `hold` that fails part way releases what it pressed.

## Mouse

A mouse moves relatively: `move <id> dx dy` in counts, which the OS's pointer speed scales.
`plug mouse --absolute` reports where it is instead (a USB tablet, as VMs use): `move <id>
--to x,y` in 0..1 of the main display, then `click`, `hold` and `scroll` act there. It refuses
dx dy, a relative mouse refuses `--to`, and an absolute mouse refuses clicks before its first
`--to`. `state.at` is where it is. Pointer-lock apps (games, a browser's pointer lock) read
relative motion, which an absolute mouse doesn't give. To click a UI element by name, use
agent-desktop.

## Touchscreen and pen

Points are `x,y` in 0..1 across the whole screen (0,0 top left), so they land in the same
place whatever the resolution. The OS maps them onto its main display; with several, which
one is its choice.

- Gestures send a frame every 8 ms, end with their fingers up, and use fingers not already
  down, so a finger held with `touch` stays put.
- `state.contacts` shows fingers down. `get touch1` shows `observed.input_mode`:
  `multi-touch` once the OS's driver has switched the screen into it.
- Pen pressure is 0..1 (default 0.5), only while touching; tilt is degrees, -90..90, +x right
  and +y toward the user. Options left out of `pen` keep their value. A pen's `state` shows
  `at`, `touching`, `pressure`, `tilt`.

## Camera

Streams at its own frame rate whenever an app has it open; `get cam1` shows
`observed.streaming` and `frames_sent`. Feeding files needs `ffmpeg`; patterns don't.

## Microphone

It plays to whatever records: a clip starts when an app reads the mic and waits while nothing
does, so feed it before or after the app starts listening.

- Poll `get mic1` until `observed.clip.done` to know a clip was heard (`played_ms`,
  `duration_ms`).
- `observed.volume_db` and `muted` are the capture volume and mute the OS or an app set; the
  microphone applies them.
- For speech, make a file with any text-to-speech tool and feed it.
- On Windows a USB microphone's sound passes through its endpoint's effects. Voice Clarity,
  which Windows 11 puts on a new microphone, silences noise at once and a steady tone within
  half a second, while speech passes; `observed.ms_sent` still climbs. For a tone or noise,
  plug it `--via cable`, or feed speech.

## Speaker

It records only between `record` and `record --stop`, and only what the OS sends: silence
between sounds isn't recorded, so a sound's length is its own. To check an app made a sound:
start a recording, trigger it, stop; `silent` and `duration_ms` say whether and how long.

- `get spk1` shows `observed.streaming` (an app has it open) and `level_dbfs` (the last
  100 ms, `null` when quiet) without recording.
- Most apps play to the *default* output: make it the default (`configure spk1 --default`)
  or pick it in the app, or nothing reaches it.
- `observed.volume_db` and `muted` are the OS's volume, applied to what it records.

## Default audio devices

`--default` (on `plug` or `configure`) changes this computer's setting for as long as the
device is plugged. `unplug`, `stop` and the next daemon after a crash put back what it
replaced; `unplug` reports each role in `data.restored` (`restored`, and `to` or `reason`). A
default changed since (by the user, or another device) is left alone.

- `get` shows what is in effect under `host.defaults`; `status` shows what this OS supports
  under `host_settings` (Linux: one default per direction; Windows: three roles each, all
  set unless `--role` names one).
- `plug --default` either plugs and sets the default, or does neither.
- A USB microphone or speaker is found in the sound system by its serial, waiting up to 10 s.
  WSLg's sound server can't see USB devices: use `--via pulse` there.
- A device in a VM has no default here (`UNSUPPORTED`): the guest sets its own.

## USB stick

One FAT filesystem labelled `AGENT HW`; `--from` copies the directory, leaving the original
alone.

- `files` reads the disk as the host left it, and hosts cache writes: a saved file shows up
  once the OS flushes it (seconds on Linux, at once on eject, or `sync`).
- `observed.ejected` turns true when the OS ejects it, `locked` while it has the disk open;
  `bytes_written` shows any write.
- `--image` serves a file in place, so writes change it. A new disk is a temporary file, gone
  on unplug: `files --out` first.
- Unplugging is pulling the stick out: unsafe while the host still writes.

## Serial port

You are the device end of the cable; the app under test is the host.

- What the app writes waits until `read` or `expect` takes it, each byte once (`expect` takes
  through its match; `data.before` is what came first). What you `send` waits until the app
  reads. Script a conversation as expect, send, expect, ...
- `observed.open` is true while a program has the port open (it raised DTR); `observed.line`
  is the baud rate and framing it set (`115200 8N1`), worth checking since bytes flow
  regardless.
- Text in results is JSON-escaped (`\r\n`); data that isn't UTF-8 also comes as `hex`.
- `signal` sets the modem lines the device reports: `dcd`, `dsr`, `ri`, each `=on`/`off`
  (bare is on); unnamed lines keep their level (`state` shows them). `break`, `framing`,
  `parity` and `overrun` report one event each (a break also reads as a 0 byte). The app sees
  them only while the port is open. Dropping `dcd` hangs up an app without CLOCAL.

## Security key

A FIDO2 (CTAP 2.0) USB key for passkeys and second-factor logins, with no setup. ES256
(P-256), "packed" self-attestation (accepted unless a site demands a certified key). CTAP2
only, not U2F.

- `--pin` gives it a PIN, so sites asking for user verification get it once the browser asks
  for that PIN.
- `--presence auto` (default) touches for every request; `manual` makes a request wait up to
  30 s for `approve` (or `--deny`), to check what a site asks or test a refusal or timeout.
- `get key1` shows `observed.waiting_for_touch` (site and account), `credentials` (site,
  user, discoverable, `sign_count`), `pin_set`, `pin_retries`, and `recent` requests with
  their outcome (`ok`, `no_credentials`, `pin_required`, `operation_denied`, ...).
- Credentials live as long as the key: unplugging or stopping the session forgets them, so
  keep it plugged between registering and signing in.

## GPS receiver

A USB serial port sending NMEA 0183 (RMC, GGA, GSA, GSV, VTG) once a second; gpsd, Linux
location stacks, navigation apps and Windows apps that read a COM port use it. No fix until
`position` gives one.

- A route is travelled in order at `--speed` (default 1.4 m/s), heading following each leg;
  `observed.arrived` turns true at its last point.
- `get gps1` shows `observed.position` (rounded as a receiver reports), `open` and `epochs`.
  Each second's sentences replace the last unread ones.
- `--hdop` 5 and above, or under 4 satellites, is a fix apps should distrust.

## Sensors

One HID sensor hub: accelerometer, gyroscope, compass and ambient light, plus an orientation
the hub works out from accelerometer and compass, so `magnet` turns the heading apps see.
Windows and Linux (`hid-sensor-hub`, IIO, iio-sensor-proxy) use it for rotation,
auto-brightness and motion. WinRT's Magnetometer finds no USB sensor; its Compass reads the
orientation.

- Values hold until changed. Lying flat reads z = -9.8 m/s² (`flat`); the poses set it for
  each orientation, which the OS turns into screen rotation.
- The host decides how often each sensor reports, or turns it off: `get sensors1` shows
  `reporting`, `power`, `interval_ms` and `polls`. A sensor the OS hasn't turned on reports
  nothing.

## Battery

A UPS to the OS (USB HID Power Device), the one battery a USB device can be: Windows shows it
as the system battery, Linux's UPower (after `setup`) and NUT as a UPS.

- `battery` sets the charge and `--plugged`/`--unplugged`; charging and minutes left follow
  unless `--charging` or `--minutes`.
- `get bat1` shows `observed.status` (charging, discharging, ac-present, below-limit,
  shutdown-imminent, ...) and the OS's `warning_level` and `low_level`. Under the low level
  the OS may warn, hibernate or shut down: do that in a VM.
- On this computer, a state the OS would act on (on battery at or under the critical level)
  is refused with `DISRUPTIVE`. `--allow-critical` goes ahead; only the user can agree to
  this computer going down.

## Smart card reader

A reader with a PIV card (NIST SP 800-73): one key in slot 9A, P-256 unless `--algorithm
rsa2048`, with a self-signed `CN=agent-hardware` certificate, or yours with `--cert` and
`--key` (PEM or DER, P-256 or RSA-2048). OpenSC, browsers' client certificates, SSH (PKCS#11)
and Linux smart card logins take either.

- On Windows use `rsa2048`: the built-in PIV minidriver reads only RSA keys, so with P-256
  CNG, certutil and logins find no key ("Missing stored keyset"). An RSA card signs (PKCS #1
  v1.5, PSS) and decrypts through the Smart Card Key Storage Provider.
- The PIN is 123456 unless `--pin` (6 to 8 digits); three wrong tries block it until it is
  plugged again. `card remove` and `card insert` forget a verified PIN.
- Linux: the reader is CCID, so pcscd needs `libccid` (`sudo apt install pcscd libccid
  opensc`), then `sudo agent-hardware setup` (again after a libccid upgrade), which adds this
  reader to libccid's list. Without that, pcscd shows no reader and `observed.messages` stays
  0. A reader with its own `--vendor-id`/`--product-id` isn't on the list.
- pcscd serves only users logged in at the machine: from WSL, SSH or a container it refuses
  all but root ("not authorized for action: access_pcsc") unless `sudo agent-hardware setup
  --pcsc`, which lets the agent-hardware group in from any session, for every reader, real
  ones included. Setup without `--pcsc` takes that away.
- `get card1` shows `observed.inserted`, `powered`, `pin` (`verified`, `tries_left`,
  `blocked`), `certificate` (subject, SHA-256, PEM, `algorithm`), `signatures` and `recent`.

## Display

A USB monitor (Generic USB Display). Linux's `gud` driver makes it a DRM output like any
monitor's (`HDMI-A-n`), so the console, a compositor or any DRM program draws on it, and its
picture is exactly what the OS sent. It offers its native mode and the standard smaller sizes,
with an EDID naming it `agent-hw` at 96 dpi; the OS picks. A new display starts black.

- `screenshot` waits up to `--timeout-ms` (10000) for a mode, then saves an RGB PNG at its
  size. `--settle-ms` also waits until nothing changed for that long. A blinking cursor or
  clock never settles: the `TIMEOUT` says where the last change was, and a `--settle-ms`
  under its period works (200 ms for the Linux console's cursor).
- `get display1` shows `observed.mode` (`null` before the OS uses it or after it lets go),
  `on`, `updates`, `bytes`, `ms_since_update`, `last_update_rect` and `modesets`.
- `record --stop` reports `duration_ms`, `frames`, `updates` (`still: true` if none) and
  `blank_ms`, and `--out` saves a video in the format its extension names, real time and at
  the native size (smaller modes letterboxed). Needs `ffmpeg`; a wrong `--out` fails and
  leaves the recording running.
- In a guest with no other screen a compositor runs on it, e.g. weston: `apt-get install
  weston seatd`, then `seatd -g root` and `XDG_RUNTIME_DIR=/run/w LIBSEAT_BACKEND=seatd
  weston --backend=drm` (both detached); keyboards and mice in the same guest drive it.

### Placement

Position, mode and primary are this computer's settings. Moving the user's displays is
undone on unplug (after a crash, by the next daemon) unless they were arranged since. `host
displays` lists them all.

- macOS: `--mode WxH[@Hz]`, `--position right-of|left-of|above|below:<device id|primary|display
  id>` or `x,y` (points), `--scale 2` (HiDPI: `--mode 1920x1080 --scale 2` looks like
  960x540; `observed.points`, `scale`) and `--primary`. `--rotate` other than 0 is
  `UNSUPPORTED`; a mode it doesn't offer, or an overlap, is `INVALID_ARGS` (`os.modes` lists
  them).
- Windows (`displayconfig`): the same in pixels, with `--rotate`; no `--scale`. Ids are
  `<adapter luid>-<target id>`. Displays come `--via idd`.
- Linux: `status` names the compositor under `host_settings.displays.via`: `randr` (X11: no
  `--scale`), `mutter`, `kwin`, or `wlr-output-management` (sway, Hyprland, niri: no
  `--primary` nor `right-of:primary`); WSLg is unavailable. Ids are connector names.
  `--compositor x11|mutter|kwin|wlr` overrides a wrong guess for the daemon's life. Placing
  left of or above on X11, GNOME and KDE moves the others, as their desktop starts at 0,0.
- In a VM, arrange the guest's displays with its own tool through `vm exec`: GNOME's
  `org.gnome.Mutter.DisplayConfig` over D-Bus (`GetCurrentState`, then `ApplyMonitorsConfig`), `kscreen-doctor
  output.HDMI-A-2.position.1920,0`, `swaymsg output HDMI-A-2 pos 1920 0 transform 90`,
  `xrandr --output HDMI-2 --pos 1920x0 --rotate left`. Each display's EDID serial ends in its
  id (`…-display2`). Without a GPU mutter drives several (it needs a logind session, e.g.
  autologin on tty1); weston drives several with `--additional-devices=card1`, side by side;
  sway and Xorg drive one.

## Virtual machines

A QEMU guest the session owns. `vm start` boots a disk image (cloud images work as they are)
and returns at once; `vm wait` blocks until the guest agent answers.

- The image is unchanged unless `--persist`: the guest writes to a throwaway overlay.
- By default a cloud-init seed creates an `agent` user and installs `qemu-guest-agent` and
  `usbutils` on first boot (needs network); `--user-data` replaces it, `--no-seed` drops it.
- `vm exec` runs as root and needs `qemu-guest-agent`. It returns when the program's output
  ends, so detach background programs: `setsid -f prog </dev/null >/tmp/prog.log 2>&1`.
- A `warning` from `vm start` means no KVM: emulated, much slower.
- Ubuntu's *minimal* images lack most USB class drivers (`cdc_acm`, `uvcvideo`,
  `snd-usb-audio`): install `linux-modules-extra-$(uname -r)` in the guest, or use the
  standard image.
- A speaker in a VM records about 120 ms of silence after each sound (the guest's queued
  audio).
- VMs and their devices go when the session stops.
