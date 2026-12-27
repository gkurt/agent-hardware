# Devices

How each kind of device behaves, what `get` shows about it, and where it may surprise you.

## Keyboard

A keyboard sends keys, not characters. The OS turns keys into text using its keyboard layout.

- `type` uses the host's layout. On Windows that is the layout of the window in front. On
  Linux it is the system's XKB setting, not a desktop's per-user setting. The result reports
  it as `layout`, with `layout_source: host`.
- `--layout` overrides the host's layout. It takes us, gb, de, fr, es, it or tr. A keyboard in
  a VM types `us` unless you pass `--layout`.
- Some host layouts have no table here, such as US-International or Dvorak. Then `type` fails
  with `UNSUPPORTED` instead of typing the wrong text. `details.host_layout` names the layout.
  With `--layout`, it types anyway.
- Each layout can type what its keys give with Shift and AltGr. It types accented letters with
  dead keys. For example, `é` on `de` is the acute dead key, then `e`.
- If the layout can't type a character, nothing is typed. The command fails with
  `INVALID_ARGS`, and `details.index` says which character.
- `press` names keys by where they are on a US keyboard. So `press kbd1 y` presses the key that
  German keyboards label Z.
- `iso102` is the extra key next to the left Shift on ISO keyboards. Most European keyboards
  label it `<>`.
- `f13` to `f24` are not on ordinary keyboards, so pressing one doesn't disturb any app. Macro
  pads and global shortcuts often use them. macOS sends `f13` to `f15` as Print Screen, Scroll
  Lock and Pause. macOS has no `f21` to `f24`, so those fail with `UNSUPPORTED`.
- If a `press` or `hold` fails partway, it releases the keys it already pressed.

## Mouse

A normal mouse moves relatively. `move <id> dx dy` moves it by that many counts, and the OS's
pointer speed scales them.

`plug mouse --absolute` makes a mouse that reports a position instead, like the USB tablets
VMs use. `move <id> --to x,y` moves it to a point, where x and y go from 0 to 1 across the
main display. `click`, `hold` and `scroll` then act at that point. `state.at` is where it is.

- An absolute mouse refuses `move dx dy`, and a relative mouse refuses `--to`.
- An absolute mouse refuses clicks until its first `--to`.
- Apps that lock the pointer, such as games or a browser's pointer lock, read relative motion.
  An absolute mouse doesn't give them any.

A mouse clicks a point, not a UI element. To click an element by its name, use a tool that
reads the app's UI.

## Gamepad

A plain `plug gamepad` is agent-hardware's own HID gamepad, which any OS reads. `--model`
makes it a real controller instead, speaking that controller's USB protocol, so the OS binds
the controller's own driver and games see what they expect:

| Model | Linux driver | What it has beyond the basic buttons |
|---|---|---|
| `xbox360` (also `--xinput`) | xpad | nothing more; XInput on Windows |
| `xbox-series` | xpad (GIP) | `share` |
| `xbox-elite2` | xpad (GIP) | paddles `p1` to `p4` |
| `dualsense` | hid-playstation | `mic`, `touchpad` (its click), a touchpad, motion, battery |
| `dualsense-edge` | hid-playstation | as `dualsense`, and `fn1` `fn2` (left, right), paddles `p1` (right) and `p3` (left) |
| `dualshock4` | hid-playstation | `touchpad` (its click), a touchpad, motion, battery |
| `switch-pro` | hid-nintendo | `share` (Capture), motion, battery |
| `switch2-pro` | hid-nintendo (Linux 7.4) | `share` (Capture), `c`, paddles `p1` (GR) and `p3` (GL), motion, battery |
| `steam-controller` | hid-steam (Linux 7.3) | the 2026 one: `qam` (quick access), paddles `p1` `p2` (R4, R5) and `p3` `p4` (L4, L5), two trackpads with `left-pad` and `right-pad` (their clicks), motion, battery |

- Every model has a b x y, lb rb, back start guide, ls rs and the d-pad. Buttons go by place,
  as the browser's standard mapping does: `a` is the bottom face button, which is Cross on a
  PlayStation pad and B on a Switch pad. Aliases: `cross`, `circle`, `square`, `triangle`,
  `options`, `create`, `ps`, `l`, `r`, `minus`, `plus`, `capture`, `gl`, `gr`, `l4`, `l5`, `r4`,
  `r5`.
- On a PlayStation pad, `share` is its Share or Create button, which is `back`.
- A button the model lacks is refused, with the list of the ones it has. The generic gamepad
  has `share`, `mic`, `touchpad` and `p1` to `p4` as buttons 17 and up.
- The models use the real controllers' vendor and product ids, because their drivers match
  only those. They are USB devices: `--via usb` or `--vm`.
- `sensor pad1 accel x y z` (m/s², or a pose such as `flat`) and `sensor pad1 gyro x y z`
  (°/s) set the motion sensors, in the axes a sensor hub uses: x to the right, y away from the
  player, z up out of the face. `state.motion` shows them. Linux shows them as a separate
  "Motion Sensors" or "(IMU)" input device.
- `touch`, `tap`, `swipe` and `pinch` work on a PlayStation pad's touchpad, with fingers 0
  and 1. Points go from 0 to 1 across the pad. `state.touchpad` shows the fingers down. On the
  Steam Controller, finger 0 is on the left trackpad and finger 1 on the right, each with
  points from 0 to 1 across its own.
- `get` shows in `observed` what the host sent: `rumble` (0 to 1 per motor; GIP also gives
  the triggers' motors), `lightbar` as `#rrggbb`, `player_leds`, `mic_led`, the DualSense's
  `trigger_effects` (adaptive triggers: mode and raw bytes), the Switch pad's `home_led`, and
  the Steam Controller's `haptic_pulse` and `lizard_mode`.
- The PlayStation, Switch and Steam models report their battery in their own format, so
  they always have one: `battery pad1 40 --plugged` sets it. Linux shows it as
  `ps-controller-battery-<mac>`, `nintendo_switch_controller_battery_<id>` or
  `steam-<serial>`, in tenths, in levels (Full, High, Normal, Low, Critical) or in percent, as
  the real controllers report it. Neither Linux nor SDL shows the Switch 2 pad's.
- The DualSense Edge binds on older kernels too, but only newer ones (Linux 7.2 or later) show its
  function buttons and paddles. SDL shows them on any.
- The Switch 2 pad sends nothing until a driver that knows it sets it up, as the real one does.
  `observed.streaming` says whether one has. Linux 7.4 does, and so does SDL 3 when it can use
  libusb. Windows has no driver for it, so a browser there sees a gamepad that never moves.
  Linux names its buttons by their labels, so `a` (B on the pad) is `BTN_EAST` there. `rumble`
  has the strength of each side and of the low and the high frequencies. Drivers stay well below
  1: SDL's half strength reads 0.22. Its headphone jack is left out.
- The Steam Controller's reports are its own, not a HID gamepad's, as the real one's are. Only
  apps that know it see it, such as games with SDL 3. A browser or XInput on Windows does not.
  On Linux, hid-steam gives input to evdev only after Start has been held for half a second
  (`press pad1 start --hold-ms 1000`), because until then it takes the pad for the mouse and
  keyboard that the real one also is. Holding Start again turns that back. The mouse and keyboard are left out.
- The Xbox models report no battery over USB, and refuse `--battery`.
- On Windows, the browser gives the Xbox models, the DualSense, the DualShock 4 and the Switch
  Pro the standard mapping, on the computer and in a guest. The three newer models were only seen
  to enumerate there.
- On Windows, the Xbox Series and Elite 2 pads are XInput controllers, as the real ones are.
  Windows' own gamepad APIs (XInput, Windows.Gaming.Input) have all their controls except
  `share` and the paddles, which apps there do not see from these pads. Linux shows both.
  XInput drives the two grip motors; the triggers' motors take Windows.Gaming.Input.
- The Switch pad streams a report every 15 ms once hid-nintendo starts it. A change goes out
  in the next report, and changes quicker than that each get a report of their own, so a
  short tap is still seen.
- On macOS (`--via iohid`), the gamepad is a HID device, and so is every model but `xbox360`
  and `switch2-pro`, which need a VM. The Xbox Series and Elite 2 pads are what they are over
  Bluetooth. See `iohid` in backends.md.

## Touchscreen and pen

Points are `x,y`, from 0 to 1 across the whole screen, with 0,0 at the top left. So a point
lands in the same place at any resolution. The OS maps the touchscreen onto its main display.
With several displays, the OS chooses which one.

- Gestures send a frame every 8 ms. They lift their fingers at the end.
- Gestures use fingers that are not already down. So a finger you hold with `touch` stays
  where it is.
- `state.contacts` shows the fingers that are down.
- `get touch1` shows `observed.input_mode`. It becomes `multi-touch` once the OS's driver
  switches the screen into multi-touch mode.
- Pen pressure goes from 0 to 1, with 0.5 as the default. It applies only while the pen
  touches.
- Pen tilt is in degrees, from -90 to 90. Positive x tilts right, and positive y tilts toward
  the user.
- Options you leave out of `pen` keep their last value.
- A pen's `state` shows `at`, `touching`, `pressure` and `tilt`.

## Camera

A camera streams at its own frame rate whenever an app has it open. `get cam1` shows
`observed.streaming` and `frames_sent`. Feeding a file needs `ffmpeg`. The built-in patterns
don't.

## Microphone

A microphone plays only while something records from it. A clip starts when an app starts
reading the microphone. While nothing reads it, the clip waits. So you can feed it before or
after the app starts listening.

- To know a clip was heard, check `get mic1` until `observed.clip.done` is true. `played_ms`
  and `duration_ms` show how far it got.
- `observed.volume_db` and `muted` are the recording volume and mute that the OS or an app
  set. The microphone applies them to its sound.
- For speech, make an audio file with any text-to-speech tool and feed it.
- On Windows, a USB microphone's sound passes through the effects Windows adds to it. Windows
  11 turns on Voice Clarity for a new microphone. It silences noise at once, and a steady tone
  within half a second, but lets speech through. `observed.ms_sent` still goes up. To test
  with a tone or noise, plug the microphone with `--via cable`, or feed speech instead.

## Speaker

A speaker records only between `record` and `record --stop`. It records only what the OS
sends. Silence between sounds isn't recorded, so a recorded sound is as long as the sound
itself.

To check that an app made a sound, start a recording, make the app play it, then stop. The
result's `silent` and `duration_ms` say whether there was a sound and how long it was.

- Without recording, `get spk1` shows `observed.streaming`, which is true while an app has
  the speaker open. It also shows `level_dbfs`, the level of the last 100 ms, or `null` when
  quiet.
- Most apps play to the default output. Make the speaker the default with
  `configure spk1 --default`, or pick it in the app. Otherwise no sound reaches it.
- `observed.volume_db` and `muted` are the OS's volume and mute. The speaker applies them to
  what it records.

## Headset

A headset is one USB device with a speaker, a microphone and call buttons, as a wired USB
headset is. Apps such as Teams, Zoom and Meet treat it as a headset, and pair its microphone
with its earphones. It works over `usb` and `--vm`, and on macOS over `hal`:

- On macOS (`--via hal`), it is a microphone and a speaker of the audio plug-in, both with the
  headset's name, and a HID device of that name with its call buttons and battery. macOS does
  not tie the three together. `volume-up` and `volume-down` change the Mac's volume. `hook`,
  `flash` and `mute` reach apps that read the HID device. `os.microphone` and `os.speaker`
  give each half's CoreAudio UID, `os.buttons` the HID device, and `observed.reports_sent`
  counts its reports. A build without the HID entitlement has the sound only: `plug` warns
  of it, `get` says it in `os.note`, and `press` fails with `UNSUPPORTED`.

- `feed hs1` and `record hs1` work as they do on a microphone and a speaker. `get hs1` shows
  both halves under `observed.microphone` and `observed.speaker`.
- `press hs1 mute` presses the phone mute button. Each press toggles mute in the app, and
  holding it is a single press. `flash`, `volume-up`, `volume-down` and
  `play-pause` are the other buttons.
- `hook` is the hook switch, and it is a level. `hold hs1 hook` takes the headset off hook,
  which answers or starts a call. `release hs1 hook` puts it back, which hangs up. `press hs1
  hook` does both.
- `observed.leds` is what the host told the headset: `off_hook`, `ring`, `mute` and `hold`.
  It is `null` until the host sends them. A softphone lights `ring` for an incoming call and
  `off_hook` during one.
- On Linux, the mute and volume buttons are keys (`KEY_MICMUTE`, `KEY_VOLUMEUP` and so on).
  The hook switch and flash reach only apps that read the device itself, through hidraw or
  WebHID, as with a real headset.
- `--default` is refused. Pick the headset in the app, or make it the default in the OS.
- `--battery` gives it a battery of its own, as on a gamepad (see "A gamepad's own battery").
  `battery hs1 40` sets it.
- `--via bluetooth` makes it wireless earbuds instead. See "Bluetooth earbuds".

## Default audio devices

`--default` makes a microphone or speaker the host's default for as long as it is plugged in.
It works on `plug` and on `configure`.

The old default comes back on `unplug` or `stop`. If the daemon crashed, the next daemon puts
it back. `unplug` reports each role in `data.restored`, with `restored` and either `to` or a
`reason`. If the user or another device changed the default in the meantime, it is left alone.

- `get` shows the defaults in effect, under `host.defaults`.
- `status` shows what the host supports, under `host_settings`. Linux has one default for
  input and one for output. Windows has three roles for each. `--default` sets all three
  unless `--role` names one.
- `plug --default` either plugs the device and sets the default, or does neither.
- A USB microphone or speaker is found in the sound system by its serial number. This waits up
  to 10 seconds.
- WSLg's sound server can't see USB devices. Use `--via pulse` there.
- A device in a VM can't be the host's default, so `--default` fails with `UNSUPPORTED`. The
  guest sets its own defaults.

## USB stick

A stick has one FAT filesystem, labelled `AGENT HW`. `--from` copies a folder onto it and
leaves the original alone.

- `files` reads the disk as the host left it. But hosts hold writes back for a while. A saved
  file shows up once the OS writes it out: after a few seconds on Linux, at once on eject, or
  after `sync`.
- `observed.ejected` becomes true when the OS ejects the stick. `locked` is true while the OS
  has the disk open. `bytes_written` shows whether anything was written.
- `--image` uses an existing image file directly, so writes change that file.
- A new stick's image is a temporary file. It is deleted on unplug, so run `files --out` first
  if you need its contents.
- Unplugging is like pulling the stick out. It is unsafe while the host is still writing.

## Serial port

You play the device at one end of the cable. The app under test is the host at the other end.

- What the app writes waits until `read` or `expect` takes it. Each byte is returned once.
- `expect` takes everything up to and including its match. `data.before` holds what came
  before the match.
- What you `send` waits until the app reads it.
- So script a conversation as: expect, send, expect, and so on.
- `observed.open` is true while a program has the port open. (It knows because the program
  raised DTR.)
- `observed.line` is the baud rate and framing the program set, such as `115200 8N1`. Check
  it, because bytes go through even when the settings are wrong.
- Text in results is JSON-escaped, so a line ending shows as `\r\n`. Data that isn't UTF-8
  also comes as `hex`.

`signal` sets the modem lines the device reports to the app:

- `dcd`, `dsr` and `ri` each take `=on` or `=off`. A bare name means on. Lines you don't name
  keep their level, which `state` shows.
- `break`, `framing`, `parity` and `overrun` each report one event. A break also reads as a 0
  byte.
- The app sees these only while it has the port open.
- Turning `dcd` off hangs up an app that hasn't set CLOCAL.

## Security key

A FIDO2 (CTAP 2.0) USB key for passkeys and two-factor logins. It needs no setup.

It uses ES256 (P-256) keys and "packed" self-attestation. Sites accept that unless they demand
a certified key. It speaks CTAP2 only, not U2F.

- `--pin` gives the key a PIN. Sites that ask for user verification then get it, once the
  browser asks you for that PIN.
- With `--presence auto`, the default, the key is touched for every request at once.
- With `--presence manual`, each request waits up to 30 seconds for `approve`, or
  `approve --deny`. Use it to see what a site asks for, or to test a refusal or a timeout.
- `get key1` shows:
  - `observed.waiting_for_touch`: the site and account of a waiting request.
  - `credentials`: each passkey's site, user, whether it is discoverable, and `sign_count`.
  - `pin_set` and `pin_retries`.
  - `recent`: recent requests and how they ended, such as `ok`, `no_credentials`,
    `pin_required` or `operation_denied`.
- The key forgets its passkeys when it is unplugged or the session stops. Keep it plugged in
  between registering and signing in.
- Windows shows its own dialogs around a registration ("Security key setup", then "Passkey
  saved"), and the site waits until someone confirms them. In a guest, press Enter on a virtual
  keyboard.

## GPS receiver

A GPS receiver is a USB serial port. It sends NMEA 0183 sentences (RMC, GGA, GSA, GSV, VTG)
once a second. gpsd, Linux location services, navigation apps and Windows apps that read a
COM port can all use it. It has no position fix until you give one with `position`.

- A route is followed in order at `--speed`, which defaults to 1.4 m/s. The heading follows
  each leg. `observed.arrived` becomes true at the last point.
- `get gps1` shows `observed.position`, rounded as a real receiver would. It also shows `open`
  and `epochs`.
- Each second's sentences replace the previous ones if the app hasn't read them yet.
- Apps should distrust a fix with `--hdop` of 5 or more, or fewer than 4 satellites.

## Sensors

Sensors come as one HID sensor hub. It has an accelerometer, a gyroscope, a compass and an
ambient light sensor. It also has an orientation sensor, which the hub works out from the
accelerometer and compass. So `magnet` changes the heading apps see.

Windows and Linux use the hub for screen rotation, automatic brightness and motion. On Linux
it goes through `hid-sensor-hub`, IIO and iio-sensor-proxy. On Windows, WinRT's Magnetometer
finds no USB sensor, but its Compass reads the orientation sensor.

- Values stay until you change them.
- Lying flat, the accelerometer reads z = -9.8 m/s². That is the `flat` pose. The other poses
  set the value for each orientation, and the OS turns that into screen rotation.
- The host decides how often each sensor reports, or turns it off. `get sensors1` shows
  `reporting`, `power`, `interval_ms` and `polls`.
- A sensor the OS hasn't turned on reports nothing.

## Battery

A battery is a UPS to the OS (a USB HID Power Device). It is the host's own battery: Windows
shows it as the system battery. On Linux, UPower (after `setup`) and NUT show it as a UPS. For
a peripheral's own battery, such as a wireless gamepad's, see the end of this section.

- `battery` sets the charge, and `--plugged` or `--unplugged`. Charging and minutes left
  follow from those, unless you set `--charging` or `--minutes`.
- `get bat1` shows `observed.status`, such as charging, discharging, ac-present, below-limit
  or shutdown-imminent. It also shows the OS's `warning_level` and `low_level`.
- Below the low level, the OS may warn, hibernate or shut down. Test that in a VM.
- On the host (not in a VM), a critical level on battery power fails with `DISRUPTIVE`,
  because the OS would sleep, hibernate or shut down. `--allow-critical` does it anyway. Use it
  only if the user said so.

### A gamepad's own battery

`plug gamepad --battery` gives a gamepad a battery of its own. It starts full and off its
cable. The OS shows it beside the device and never acts on it, so there is no critical level.

- `battery pad1 15` sets its charge. `--plugged` means its charging cable is in, so it
  charges below full. `--charging false` holds the charge. `--minutes` is refused, because the
  report has no time left.
- `get pad1` shows `state.battery` and `os.battery`, the report the host reads.
- Linux shows it as a `power_supply` of scope Device, named `hid-<serial>-battery`. That is
  the kind of supply UPower lists as a device's battery. Linux reads the charge at any time. It hears the charging
  state only in input reports, which it takes only while a program has the gamepad open (a
  game, or anything reading its event node). At 100% it says Discharging even on the cable:
  Linux has no "full" state for these batteries.
- WSL's kernel has no HID battery support (`CONFIG_HID_BATTERY_STRENGTH`). Plug the gamepad
  with `--vm` into a guest such as Ubuntu to see it.
- `--via uinput` and the Xbox models refuse `--battery`: evdev has no battery events, and the
  wired Xbox protocols have no battery field.
- The PlayStation, Switch and Steam models have their battery in their own reports.
  `battery` sets it the same way. See [Gamepad](#gamepad).

## Smart card reader

A smart card reader holds a PIV card (NIST SP 800-73). The card has one key, in slot 9A. The
key is P-256 unless you pass `--algorithm rsa2048`. It comes with a self-signed
`CN=agent-hardware` certificate.

You can give your own certificate and key with `--cert` and `--key`. They can be PEM or DER,
and P-256 or RSA-2048. OpenSC, browsers' client certificates, SSH (through PKCS#11) and Linux
smart card logins accept either kind of key.

- On Windows, use `rsa2048`. Windows' built-in PIV driver reads only RSA keys. With a P-256
  card, CNG, certutil and logins find no key, and certutil says "Missing stored keyset".
- A Windows that never had a reader starts its smart card service when the first one arrives.
  For a few seconds, apps get SCARD_E_NO_SERVICE. Try again.
- An RSA card can sign (PKCS #1 v1.5 and PSS) and decrypt through the Smart Card Key Storage
  Provider.
- The PIN is 123456 unless you set one with `--pin` (6 to 8 digits). Three wrong tries block
  it until the card is plugged in again.
- `card remove` and `card insert` forget a PIN that was already entered.
- `get card1` shows:
  - `observed.inserted` and `powered`.
  - `pin`: `verified`, `tries_left` and `blocked`.
  - `certificate`: its subject, SHA-256, PEM and `algorithm`.
  - `signatures` and `recent`.

On Linux:

- The reader is a CCID reader, so pcscd needs `libccid`. Install them with
  `sudo apt install pcscd libccid opensc`.
- Then run `sudo agent-hardware setup`. It adds this reader to libccid's list. Run it again
  after a libccid upgrade.
- Without that step, pcscd shows no reader, and `observed.messages` stays at 0.
- A reader with its own `--vendor-id` or `--product-id` isn't on the list.
- pcscd serves only users logged in at the machine. From WSL, SSH or a container it refuses
  everyone but root, with "not authorized for action: access_pcsc".
- `sudo agent-hardware setup --pcsc` fixes that. It lets the `agent-hardware` group use every
  reader from any session, real readers included. Running setup without `--pcsc` takes that
  back.

## Printer

A printer is a USB printer (Printer Class 1.1) with three interfaces. On macOS it is a network
printer instead (see below):

- A raw, bidirectional one. Linux's `usblp` makes `/dev/usb/lpN` of it, and Windows's
  `usbprint` a USB port. ipp-usb detaches usblp from a printer it takes, a real one too, so
  while ipp-usb runs there is no `/dev/usb/lpN`. `get` then says so in `lp_note`.
- Two IPP-over-USB ones. Through them the printer is an IPP Everywhere printer (PWG 5100.14).
  It takes PDF, PWG Raster and Apple Raster (URF), A4 or Letter, at 300 dpi.

The host prints to it like this:

- Windows 11 adds a print queue named after the printer, with the Microsoft IPP Class Driver.
  Apps print through it, and the job arrives as PDF.
- On Linux, ipp-usb shares the printer, and CUPS makes a driverless queue of it, such as
  `agent_hardware_Printer_USB`. Install them with `sudo apt install cups ipp-usb`. CUPS's queue
  sends Apple Raster or PDF.
- Bytes written to the raw interface are a job too. It ends when nothing more arrives for 2 s.
  Its title comes from PJL's `JOB NAME` or PostScript's `%%Title`.
- On macOS (`--via network`), the same IPP Everywhere printer listens on a localhost port and
  is announced with Bonjour on this Mac only, as AirPrint printers are. `plug` adds a CUPS
  queue for it with `lpadmin`, so apps list it by its name. `os.queue` is the queue's name,
  which `lp -d` takes. Adding a queue takes membership in the `_lpadmin` group, which every
  admin has. Without it, `os.queue_added` is false and `os.queue_note` says why: apps list no
  queue, but `lp -d <queue>` still prints, and CUPS makes a temporary queue for the job. Two
  printers of one name are announced as `name` and `name (2)`. There is no raw interface.

`jobs prn1` lists every job, oldest first. `jobs prn1 --out ./printed` saves them; `--job 3`
picks one. Each job is saved as the host sent it, and raster pages are also saved as PNG.
PDF and PostScript are not rendered. A job's `state` is IPP's: `completed`, `canceled`,
`aborted`, `pending` (Create-Job, waiting for its document) or `processing-stopped`. A pending job
whose document stops coming for 120 s is aborted, and one canceled or aborted before its
document was whole has none to save.

`printer prn1 out-of-paper` sets a condition. The others are `jam`, `offline` and `toner-low`,
and `name=off` clears one. `printer prn1 ready` clears them all.

- The host sees them as `printer-state-reasons`, such as `media-empty-error` and
  `media-jam-error`, and as the paper-empty and not-error bits of the USB port status.
- With out-of-paper, jam or offline set, the printer is `stopped`. A job it gets then waits
  as `processing-stopped` and completes when the condition clears. `toner-low` only warns.
- Windows shows a printer's state only while a job is printing.

`get prn1` shows:

- `observed.state` (`idle` or `stopped`), `reasons` and `message`.
- `jobs`, the number of jobs, and `last_job`. `wait prn1 --until observed.jobs=1` waits for a
  job.
- `port_status`, the USB port status the host reads: `paper_empty`, `selected` and `error`.
- `ipp.requests`, the IPP requests the host sent, and `configured`. On macOS, `connections`
  instead of `configured` and `port_status`.
- On Linux, `os.lp_nodes`. `sudo agent-hardware setup` gives the `agent-hardware` group access
  to them. Run it again after upgrading.

A printer keeps up to 512 MiB of jobs. When it has more, it drops the oldest documents and
keeps their entries. A job's document can be up to 256 MiB. A larger one is refused over IPP,
and cut short on the raw interface.

Windows keeps the print queue after the printer is unplugged, as it does for any USB printer.
Remove it in Settings > Printers, or with `Remove-Printer`. macOS's queue goes with `unplug`.
If the daemon is killed, its queue stays, offline, until the next `plug printer` deletes it.

## Scanner

A scanner is an eSCL scanner (Mopria's driverless scan protocol, version 2.63) over USB, or on
macOS over a localhost port (see below). It is
a Printer Class device with two IPP-over-USB interfaces and no raw one, so it gets no
`/dev/usb/lpN`. `plug printer --scanner` makes a multifunction printer instead: the same
printer, whose IPP interfaces also answer eSCL.

It has a glass (Platen) and a document feeder (Adf), 8.5 x 11.69 in (Letter wide, A4 long).
It scans at 75, 100, 150, 200, 300 or 600 dpi, in colour (`RGB24`), grey (`Grayscale8`) or
black and white (`BlackAndWhite1`), any region of the glass, and sends JPEG, PNG or PDF.

The host scans from it like this:

- Windows 11 binds usbprint, and its eSCL-over-USB driver makes a WIA scanner named after the
  device. Windows Scan, Paint and other WIA apps scan from it. Windows also adds a print queue
  named after it, which cannot print, and keeps it after unplug, as for a printer.
- On Linux, ipp-usb shares it, and sane-airscan finds it. Then `scanimage` and simple-scan
  scan from it. Install them with `sudo apt install ipp-usb sane-utils sane-airscan`.
  sane-airscan finds the scanner through Avahi. Without Avahi, as in WSL, list it in
  `/etc/sane.d/airscan.conf` as `"agent-hardware Scanner" = http://localhost:60000/eSCL`.
- On macOS (`--via network`), the same eSCL scanner listens on a localhost port and is
  announced with Bonjour (`_uscan._tcp`) on this Mac only. Image Capture, Preview and other
  ImageCaptureCore apps list it by its name and scan from the glass and the feeder. A
  multifunction printer's scanner has the printer's name. `os.escl` is its eSCL address.
  ImageCaptureCore converts a page into Generic RGB, so colours shift a little (sRGB red
  arrives as 254 37 0).

`load scan1 <source>...` puts paper in. A source is a PNG, JPEG or PDF file (every page of a
PDF), `test-page` or `blank`.

- Without `--adf`, one page goes on the glass and stays there after each scan. `load scan1`
  with no source puts the test page back. A plugged scanner starts with the test page.
- With `--adf`, the pages are stacked in the feeder, first on top, replacing what was there.
  Each scan takes them off until it is empty. It holds 50. `load scan1 --adf` empties it.
- A picture fills as much of the glass as it can, keeping its shape, from the top left
  corner. A PDF page keeps its own size, and is rendered at 200 dpi; one larger than the
  glass is shrunk to fit it. The rest of the glass is white.
- A page holds up to 64 megapixels, and one `load` up to 256 megapixels in all. More is
  refused before it is read, as are more pages than the tray holds.

What the host asks for is rendered when it fetches each page: at its resolution and colour
mode, cut to its region and encoded in its format. A 600 dpi colour page takes about half a second.

`scanner scan1 jam` sets a condition. The others are `cover-open` and `offline`, and
`name=off` clears one. `scanner scan1 ready` clears them all.

- A jam or an open cover stops the feeder. The host sees `ScannerAdfJam` or
  `ScannerAdfHatchOpen`, and a feeder scan is refused (409). The glass still scans. A jam during
  a feeder job aborts it. sane-airscan reads only `ScannerAdfDoorOpen` as an open cover, so it
  reports `ScannerAdfHatchOpen` as a generic error.
- Offline stops the scanner: its state is `Stopped`, and every scan is refused (503).
- An empty feeder refuses a feeder scan (409), and the host shows "no documents".
- On a multifunction printer, `printer prn1 ...` leaves the scanner alone, and `scanner prn1
  ...` leaves the printer alone. A paper jam in the printer does not stop the glass.

`scans scan1` lists every scan, oldest first: its `source` (`platen` or `feeder`), `format`,
`color_mode`, `resolution`, `region` (in 1/300 in: x, y, width, height), `intent` and `state`
(`processing`, `completed`, `canceled` or `aborted`, with a `reason`). Each page shows what it
was scanned `of`, its `pixels` and `bytes`. `scans scan1 --out ./scanned` saves each page as
`scan-<id>-page-<n>.<ext>`, byte for byte as the host got it; `--job 3` picks one.

`get scan1` shows:

- `observed.state` (`idle`, `processing` or `stopped`), `adf` (`empty`, `loaded`, `jammed` or
  `cover-open`) and `message`.
- `platen` and `feeder`: what is on the glass, and how many pages are in the feeder and which
  is next. Each page shows its `source`, `inches` and `pixels`.
- `scans`, the number of scans, and `last_scan`. `wait scan1 --until observed.scans=1` waits
  for a scan.
- `escl.requests`, the eSCL requests the host sent, and `configured`.
- On a multifunction printer, all this is under `observed.scanner`.

A scanner keeps up to 256 MiB of scanned pages. When it has more, it drops the oldest and
marks them `kept: false`. A job left processing for 30 s with no request from the host, as
when an app quits mid-scan, no longer keeps the scanner busy.

## 3D printer

A filament printer with a heated bed, simulated: it takes G-code in Marlin's dialect, heats,
moves, and keeps what it laid. It is a USB serial port (1209:0018), a pseudo-terminal or com0com
port, or a print server (`--via network`).

- It runs in real time until told otherwise. `printer3d p3d1 speed=1000` makes a one-hour print
  take under four seconds from a file. Over serial, the host's own pace is the limit: some
  hundreds of lines a second.
- A native USB port does not reset the printer when a program opens it, and there is no `start`
  banner then. Ask with `M115`.
- `M115` says `FIRMWARE_NAME:Marlin-compatible (agent-hardware ...)`, because hosts choose how
  to talk by that name.
- Lines may be numbered and checksummed. A bad one gets `Error:`, `Resend: <n>` and `ok`;
  `observed.resends` counts them.
- `M155 S<n>` and `M27 S<n>` report temperatures and progress on their own. `M108`, `M112` and
  `M410` act at once.
- `M20` to `M30` work on its SD card, which holds files a host wrote with `M28` or uploaded.
- `M600`, `M0` and `M1` wait for a person: `observed.waiting_for_person`. `printer3d p3d1 resume`
  or the host's `M108` answers.
- It has one extruder. Bambu's network protocol and Klipper are not supported.

`printer3d p3d1 <word>...` sets conditions, and `name=off` clears one:

| word | what happens |
|---|---|
| `out-of-filament`, `door-open` | a print pauses; the host reads `//action:paused` and, once cleared, `//action:resumed` |
| `jam` | the print goes on and lays nothing. Nothing tells the host: `jobs` has `not_laid.jammed_mm` |
| `thermal-runaway` | the firmware halts with the heaters off, and answers nothing. The print is lost |
| `offline` | no power. The print is lost; the print server says `Printer is not operational` |
| `ready` | clears them all, and restarts a printer that halted, also by `M112` |
| `pause`, `resume`, `cancel` | the printer's own buttons. A print streamed over serial is the host's, so the printer asks it with `//action:pause`, `resume` or `cancel` |
| `speed=<n>`, `volume=<x>x<y>x<z>` | how fast it runs, 0.1 to 10000; its print space, mm |

`get` shows under `observed`: `state` (`idle`, `printing`, `paused`, `halted`, `offline`), the
`hotend` and `bed` in Celsius with their targets, the `head`, the current or last `print`, and
the `files` it holds.

`jobs p3d1` lists the prints:

- A print from a file has its name, and `progress` 0 to 1. One streamed over serial begins when
  the host waits for heat (`M109`, `M190`) and is over when both heaters are off, as Marlin's
  own print timer has it. Its `progress` is what the host says with `M73`.
- A host that cancels a print turns the heaters off, as at the end. Such a print is `canceled`
  where its last `M73` was under 90%, and `completed` where the G-code has no `M73`: then compare
  `layers` with the slicer's.
- A host that pauses a streamed print only stops sending, so `state` stays `printing`.
- `layers` is the slicer's count from its comments, or else the number of heights laid at: a
  purge line at a height of its own adds one.
- `size_mm` is to the middle of the outer lines. With the slicer's comments it is the model's
  alone (`size_of: "model"`).
- `not_laid.cold_mm` is filament asked for below 170 °C, which Marlin refuses to push.
- `clipped_moves` counts moves cut short at the edge of the volume: the model does not fit, or
  the slicer has another printer's profile.
- `--out` saves `print-<id>.gcode` and `print-<id>.png`.

To print a model (STL, 3MF, STEP), slice it first, for a Marlin printer of the same volume, to
text G-code: binary G-code (`.bgcode`) is refused. PrusaSlicer does it with no window:
`PrusaSlicer --export-gcode --gcode-flavor marlin2 --bed-shape 0x0,220x0,220x220,0x220 --center
110,110 --bed-temperature 60 --first-layer-bed-temperature 60 --output part.gcode part.3mf`.

## MIDI

A MIDI device is a USB MIDI 1.0 interface, or on macOS CoreMIDI virtual ports. `--ports N`
(1 to 16, default 1) gives it N ports each way, as a multi-port interface has. Over USB, each
port is a USB-MIDI cable.

- On Linux, snd-usb-audio makes it an ALSA card with a rawmidi device. `get` shows
  `os.alsa_rawmidi` (`hw:CARD=MIDI,DEV=0`) and `os.rawmidi_nodes` (`/dev/snd/midiC<n>D0`).
  Each port is a subdevice. Apps that use the ALSA sequencer, as most DAWs and Chrome do, see
  it only where the kernel has `snd-seq`. WSL's kernel lacks it.
- On Windows, `usbaudio.sys` binds it. WinMM and Web MIDI list one input and one output per
  port. With more than one port, Windows names them `MIDIIN2 (name)`, `MIDIOUT2 (name)` and so
  on. WinMM cuts names to 31 characters. In a Windows 11 LTSC 2024 guest, Edge 159's Web MIDI
  listed no ports unless it was started with `--enable-features=MidiManagerWinrt`. Native apps
  list them there.
- On macOS, each port is a CoreMIDI virtual source and destination (`--via coremidi`). Apps
  and Web MIDI list one input and one output per port. A one-port device's are named after
  the device; with more ports, they are `name Port 1`, `name Port 2` and so on, as macOS
  names a USB interface's ports. `os.endpoints` shows each name and unique id. A message
  sent while no app has the port open is lost.

Into the host, `midi` sends one message:

- `note-on C4`, `note-off C4`. A note is a name (`C4` is 60, `F#3`, `Bb5`) or a number.
  `--velocity` is 1 to 127, 100 by default.
- `cc 64 127`, `program 5`, `bend -8192` (to 8191), `aftertouch 40`, or `aftertouch C4 40` for
  one note.
- `sysex 7e 7f 06 01`. The F0 and F7 are added. A SysEx can be up to 64 KiB.
- `clock`, `start`, `continue`, `stop`, `active-sensing`, `reset`, `tune-request`,
  `song-position 16`, `song-select 2` and `time-code 0x21`.
- `raw 90 3c 64`: whole messages written as hex.

`--channel` (1 to 16) and `--port` default to 1. `play` sends a score in time. Steps are
separated by spaces. `+` joins a chord, `@` sets a note's velocity, `:` sets the step's length
in ms (`--ms` otherwise, 250 by default), and `r` is a rest. Each note gets its note-off at the
end of its step. `release midi1` sends note-off for every note still held.

Out of the host, the device decodes what apps send. `read midi1` returns every message since
the last read, with `ms` since plug, `port`, `type`, its fields, `hex` and a `text` such as
`note-on E4 100 channel=2` or `sysex f0 7d 01 f7`. `expect midi1 "note-on A4"` waits for a
message whose text contains this, ignoring case. A port other than 1 adds ` port=N` to the
text it searches. `--regex` takes a pattern. Up to 100,000 unread messages, or 16 MiB of
them, are kept, and the oldest are dropped past that. A `midi` or `play` goes through while an
`expect` waits.

`get midi1` shows:

- `state.held`, the notes held, by port and channel.
- `observed.received`, `unread` and `dropped`: the host's messages.
- `observed.delivered` and `pending` (USB): USB-MIDI event packets the host has read, and
  those waiting for it. The host reads them only while an app has the port open.
- `observed.sent` (macOS): messages handed to CoreMIDI for the apps that had the port open.
- `observed.lost`: messages the host never got. Over USB, past 64K pending packets, the
  oldest whole messages go. On macOS, those CoreMIDI refused.
- `observed.last` and `recent`, the last messages the host sent.

MIDI 2.0 (Universal MIDI Packets) is not offered.

## Network adapter

A network adapter is a USB Ethernet adapter (CDC NCM). Its cable leads to a network the
daemon keeps, with a gateway at `.1` that answers DHCP, ARP, ping, IPv6 router and neighbour
discovery, and DNS. Nothing goes past it, unless it is plugged with `--internet nat`.

- On Linux, `cdc_ncm` binds it. `os.interfaces` is its name: `enx` and the MAC, or `usb0`
  where udev does not name it (WSL). NetworkManager or systemd-networkd runs DHCP on it if
  it manages the interface. WSL leaves it down, and bringing it up takes root, so use a
  guest (`plug network --vm vm1`) to watch an app use it.
- On Windows, `UsbNcm` binds it. `os.adapter` is the adapter as Windows lists it: its
  `alias` (`Ethernet 2`), `interface_index`, `addresses`, `gateways`, `dns_servers` and
  `status`. `os.network` is the network Windows took it to be: its `name`, `category` and
  `remembered` (known from an earlier plug). Under `--route link` and `domain` it is the
  shared "Unidentified network", public, since DHCP gives no router to know it by.
- On macOS it is a packet tunnel (`--via tunnel`): a VPN, "agent-hardware network",
  on a `utunN` interface, which `os.interface` names. It needs `AgentHardware.app` built
  with Network Extensions.
  There is no DHCP: the tunnel's settings (`os.settings`) give the host `.100` and
  `::100`. macOS runs no captive-portal check on it. `down` disconnects the VPN. `--metered`
  and `--mac` are UNSUPPORTED. One tunnel runs at a time on the Mac, and the first plug asks
  the user once to add the VPN configuration.

What the host takes from it is fixed at plug by `--route`:

- `link` (the default on the host): addresses only. Nothing else on the computer changes.
- `domain`: the DNS server too, with the search domain `<id>.test`. Windows then sends it
  every name the computer looks up. The ones nobody gave, outside `<id>.test`, are answered
  REFUSED, so Windows takes the real network's answer.
- `default` (the default in a guest): the default route too. On the host it is DISRUPTIVE
  unless the user asks for it with `--allow-default-route`, since the computer's traffic
  would go to the adapter.

`--internet nat` puts the internet behind the network: what the rules let through to other
addresses goes out through the daemon's sockets, and DNS for other names to this computer's
DNS servers. Rules and conditions still apply. A ping to anywhere is answered by the far side.
On the host with `--route default`, the sockets are pinned to the interface that had the
default route, so the computer keeps the internet through the adapter. `observed.uplink`
shows the pin, the DNS servers, and `looped` (flows that went into the adapter anyway).

The subnet is a free /24 of 198.18.0.0/15 unless `--subnet` gives one. Leases start at
`.100`. Fake hosts start at `.10`, and get an address on the network's IPv6 prefix too.

`--metered` makes DHCP say the network is metered. NetworkManager honours it; Windows does
not.

`--portal` puts a captive portal in front, closed at first. Plain HTTP anywhere is
redirected to `http://portal.<id>.test/`, other flows are refused, and the OSes'
connectivity-check names resolve to the gateway. The page's Accept button opens it, as does
`network <id> portal open`. Once open, each check gets its OS's expected answer, even with
no internet behind it. On Windows under `--route default`, NCSI detects it and opens the
browser at `msftconnecttest.com/redirect`, but Chrome may stop at its HTTPS warning, or
resolve through another network the computer has, and miss the portal. In a Windows guest whose
own network card is disabled, the browser reaches it.

In a Windows guest, `--route default` shares the traffic with the guest's own card, by
destination. Disable that card for all of it to go through the adapter.

`network net1 ...` changes it while plugged:

- `host api [ips]`: a name the DNS answers, also as `api.net1.test`. Not on the gateway's,
  the subnet's network or broadcast address, or one the host's lease comes from (.100 to
  .199).
- `dns name <ips|nxdomain|servfail|timeout>`: overrides an answer. `timeout` never answers.
  `dns name cname <name>`, `txt <text>...`, `mx <pref> <name>...` or `srv <prio> <weight>
  <port> <name>...` gives it records of that kind, replacing only that kind's.
- `http http://<host>[:port]/<path> [--status <n>] [--body <text> | --body-file <file>]
  [--type <mime>] [--header <name>:<value>] [--delay <ms>]`: the fake host answers plain HTTP
  there. The host is a fake host's name or address. A path ending in `*` matches by prefix.
  Anything else on that host and port gets 404. No HTTPS: a fake host has no certificate.
  For a page's `fetch` to read the answer, add `--header Access-Control-Allow-Origin:*`.
- `flow <*|any|name|ip|cidr>[:port] <allow|refuse|drop|reset-after=<bytes>>`: the newest
  matching rule wins. Drop answers nothing. Refuse answers with a TCP reset or ICMP port
  unreachable. Allow reaches an HTTP route, and is refused where none listens.
  `reset-after` lets the host take that many bytes, then resets the connection a quarter
  second later. Without a rule, an HTTP route's port connects, the gateway's and fake hosts'
  other ports refuse, off-network addresses are unreachable, and unknown addresses on the
  subnet get no ARP answer.
- `portal open|closed` (under `--portal`): also forgets what the host accepted.
- `clear [hosts|dns|flows|http]`.
- Conditions, each way: `latency=<ms>`, `jitter=<ms>`, `loss=<percent>`,
  `rate=<bits>[k|m|g]bit`, `down` and `up`. `ready` clears them. A round trip pays latency
  twice. Loss hits ARP and neighbour discovery too, so a lossy link loses more than its share
  of pings, as a real one does.

`get net1` shows:

- `observed.lease`: the address the host took, its `state`, and what its request said
  (`host_name`, `vendor_class`, `client_id`, the `parameters` it asked for).
- `observed.addresses`: IPv6 addresses the host claimed. `observed.multicast`: groups it
  joined.
- `observed.dns.last` and `recent`: queries with their answer and where it came from (`host`,
  `rule` or `none`). An answer is the addresses, `nxdomain`, `servfail`, `timeout`, or
  `refused` for a name outside the network that it does not own.
- `observed.flows.last` and `recent`: connections with their outcome (`connected`,
  `answered`, `refused`, `dropped`, `unreachable`, `reset`, and under NAT `relayed` and
  `timeout`) and the rule that decided it. `observed.dns` entries say where the answer came
  from: `rule`, `host`, `portal`, `internet` or `none`.
- `observed.http.last` and `recent`: requests with the URL asked for, the status, and the
  route that answered (`portal` for the portal, none for a 404). `observed.connections`: TCP
  connections open now.
- `observed.portal` (under `--portal`): `state`, `accepted_by_host`, `url`.
- `observed.traffic`: frames and bytes both ways, and those lost to `loss` or to the cable
  being down.
- `observed.data_interface`: `active` once the host's driver selected the data interface. It
  is not the interface's state in the OS; `ip link` is.

`expect net1 <pattern>` waits until a line of what the host did matches, and consumes
through it: `dns A api.net1.test -> 198.18.0.10`, `flow tcp 198.18.0.10:443 (api) refused`,
`http GET http://api/x -> 200`. Ignoring case, or `--regex`. Each query, flow and request is
an event, a repeat too.

`record net1` starts a capture of the cable, and `record net1 --stop --out file.pcapng` saves
it. Each frame carries its direction (inbound is towards the host). The capture keeps its
last 64 MiB.

## Bluetooth adapter

A Bluetooth adapter is a USB Bluetooth adapter: Bluetooth 4.2, dual mode. The OS's own
Bluetooth stack drives it, as it would a dongle.

- The session's Bluetooth devices are in range of it. Its scans find the BLE ones, and an
  inquiry finds the Classic ones, such as a serial port `--via bluetooth`.
- Unplugging it unplugs its peripherals too.
- On Linux, `btusb` binds it. `os.controllers` is its name, such as `hci0`. BlueZ powers it on
  and sets its name to the computer's. `bluetoothctl list` and `bluetoothctl show` list it.
- On Windows, BthUSB binds it. Windows uses one Bluetooth radio at a time, so where the
  computer has one already, `plug bluetooth` is DISRUPTIVE. Plug it into a VM instead. Windows
  adds a paired serial port as a COM port, and earbuds as two outputs: Headphones for music,
  and Hands-Free for calls.
- `os.address` is its public address, made from its serial. `observed` is what the host set:
  the `name`, `class_of_device`, `inquiry_scan` (discoverable), `page_scan` (connectable),
  `simple_pairing`, `le`, and whether it is `inquiring`, `le_scanning` or `advertising`.
- `observed.unknown_commands` lists the commands the host sent that the adapter does not know.
  It is empty with BlueZ and with Windows 11.
- `observed.connections` lists the peripherals a host is connected to.

## BLE peripheral

A BLE peripheral is on the air, in range of one of the session's Bluetooth adapters. No
backend makes it.

- Plug an adapter first. Without one, `plug ble` fails with NO_ADAPTER. With several, name one
  with `--adapter`.
- `--gatt` is a preset (`heart-rate`, the default; `battery`; `thermometer`; `uart`, Nordic's
  UART Service, to test writes) or a JSON file. API.md shows the file's format.
- Where two services have a characteristic of the same UUID, name it `<service>/<uuid>` in
  `ble` commands, as `observed` does.
- Not on a Mac itself: use a Linux guest.
- It advertises every 100 ms. The host sees its name only in an active scan, which asks for
  the scan response. `bluetoothctl scan le` is active.
- `observed.discovered` turns true once the host has had an advertising report of it.
  `observed.rssi` is -50 dBm.
- What it advertises has to fit in 31 bytes. A file that does not fit is refused, and the error
  shows the bytes.
- A host connects, discovers its services, reads and writes them, and subscribes.
  `observed.connected`, `subscribed` and `written` show what it did. `os.services` lists the
  handles.
- It stops advertising while connected, as a peripheral with one connection does.
- A host pairs with it and bonds. `--io` decides how: `none` (Just Works, the default),
  `display` (it shows `observed.pairing.passkey` for the host's user to type), `yes-no`
  (numeric comparison: check `observed.pairing.number`, then `ble ble1 confirm yes`),
  `keyboard` (type the host's passkey with `ble ble1 passkey 012345`) or `keyboard-display`.
  `--legacy` pairs without LE Secure Connections. Watch `observed.pairing.state`: it says
  when it waits for a passkey or a confirmation, and `failure` says why one failed.
- A characteristic with `"security": "encryption"` or `"authentication"` in the file makes the
  host pair before it reads it, as a real device does. `authentication` needs an `--io` other
  than `none`.
- The bond lasts until it is unplugged or `ble ble1 forget`. After `forget`, a host that still
  has its key cannot encrypt: remove the device on the host (`bluetoothctl remove`) and pair
  again. `ble ble1 pair` asks the host to pair.
- `ble ble1 notify <uuid> [hex]` sends a value to a subscribed host. Check `result.sent`: it
  is null when no host is connected or subscribed, and `result.why` says which.
- `ble ble1 fail <uuid> insufficient-authentication` (or `-encryption`) makes BlueZ pair, but
  the read still fails. Use `read-not-permitted` to test a plain failure, and `security` in the
  file to test pairing.
- `ble ble1 range out` drops the connection as walking away does. `disconnect` ends it from
  the peripheral's side.
- Unplugging a connected peripheral times the connection out on the host.

## Bluetooth keyboard and mouse

`plug keyboard --via bluetooth` and `plug mouse --via bluetooth` are BLE peripherals with the
HID service, as a Bluetooth keyboard or mouse is. They send the USB device's reports.

- They need an adapter, as `plug ble` does, and take `--adapter`, `--io` and `--legacy`.
- The host must pair before it gets input: HOGP asks for an encrypted link. Until a host is
  connected and subscribed, `type`, `move` and the rest fail with NOT_CONNECTED. Check
  `observed.subscribed` for `1812/2a4d#1` (keyboard) or `2a4d` (mouse).
- BlueZ makes the input device through uhid. WSL's kernel has no uhid, so BlueZ pairs there
  but makes no input device. Use a Linux guest: `plug bluetooth --vm vm1`, then plug the
  keyboard. Its input device has bus `0005` in `/proc/bus/input/devices`.
- `observed.leds` is what the host last wrote to a keyboard's output report, such as Caps
  Lock. It arrives a moment after the host changes it.
- Its battery is a Battery service at 100%: `ble kbd1 notify 2a19 14` makes it 20%.
  `--battery` is refused.
- `ble <id>` works on it as on any peripheral: `range out`, `disconnect`, `forget`.

## Bluetooth serial port

`plug serial --via bluetooth` is a Bluetooth Classic device with the Serial Port Profile, as
an HC-05 module is. `send`, `read`, `expect` and `signal` work as on any serial port.

- It needs an adapter and takes `--adapter` and `--io`. `--legacy` is refused: it pairs by
  Secure Simple Pairing only.
- A host finds it by inquiry (`bluetoothctl scan bredr`), pairs, and opens RFCOMM channel 1
  over an encrypted link. Data waits in the port's buffer until then: check
  `observed.rfcomm.connected` before `expect`.
- On Linux, `rfcomm connect /dev/rfcomm0 <address> 1` makes it a TTY, which needs root, or a
  program opens an RFCOMM socket. WSL's kernel has RFCOMM. The Ubuntu minimal guest image
  keeps the `rfcomm` module in `linux-modules-extra`.
- On Windows, pairing adds two COM ports. The one to open has the device's address in its
  instance id (`BTHENUM\…_<address>_…`); the other is for incoming connections. Windows drops
  what arrives while no program reads, beyond a few kilobytes, without an error. So have the
  app read before a long `send`.
- `signal` sets DCD, DSR and RI, and sends breaks, through RFCOMM's modem status. The host's
  DTR and RTS are in `observed.rfcomm`.
- `ble <id>` gives `advertise`, `rssi`, `range`, `disconnect`, `pair`, `passkey`, `confirm`
  and `forget`. `set`, `notify` and `fail` are refused.

## Bluetooth earbuds

`plug headset --via bluetooth` is a pair of Bluetooth earbuds: an A2DP sink with AVRCP, which
a host connects as headphones and plays music to, and a hands-free unit (HFP) for calls.

- It needs an adapter and takes `--adapter` and `--io`. The host must pair, then connect it
  (`bluetoothctl connect <address>`). BlueZ alone plays nothing: an audio server, PipeWire or
  PulseAudio with its Bluetooth module, is the A2DP source. WSL's Ubuntu has PipeWire.
- `record hs1` gets what the host plays, at 48 kHz stereo. It takes SBC at 44.1
  or 48 kHz. Check `observed.a2dp.state` is `streaming` while the host plays.
- `press hs1 play-pause`, `volume-up` and `volume-down` go to the host over AVRCP. BlueZ makes
  an input device for them, named after the earbuds with `(AVRCP)`. With absolute volume, the
  volume buttons change the earbuds' own volume, and the host's follows.
- A host sets the absolute volume only while it plays: PipeWire sends it while the stream is
  acquired. `observed.avrcp.volume` shows it.
- In WSL, `pactl` talks to WSLg's PulseAudio, not PipeWire. Use `wpctl` and `pw-play`, and find
  the earbuds' sink as `bluez_output.<address>` in `pw-dump` or `wpctl status`.
- Calls go over HFP. The host connects it with the rest; `observed.hfp.state` is `connected`
  once its AT exchange is done. A call's audio needs the host's hands-free profile: in
  PipeWire, switch the card to `headset-head-unit` (`wpctl set-profile <card> <index>`, the
  index from `pw-dump`). Its source `bluez_input.<address>` is the earbuds' microphone, which
  hears what `feed` gives it, and `record` gets what its sink plays. Call audio is 8 kHz.
- `press hs1 hook` answers a ringing call and hangs up an active one on its release. PipeWire
  alone has no telephony, so it answers hook with ERROR (`observed.hfp.refused`); with
  ModemManager or oFono behind it, it places and ends calls.
- With `--battery`, the host shows their charge: BlueZ as the device's Battery Percentage,
  from HFP's battery indicator. `battery hs1 <percent>` changes it while connected.
- With `--ear-detection`, `wear hs1 out`, `in` or `case` moves the earbuds, and `--side left`
  moves one. They tell the host by AirPods' protocol, so only software that reads AirPods'
  ear detection reacts, such as LibrePods on Linux. LibrePods' Rust app shows them by their
  address until they connect a second time, and then by name. BlueZ and PipeWire alone do not. Check
  `observed.ear_detection.notifying` is true: until then, no host has asked. To test an app
  that only takes media buttons, use `press hs1 play-pause`.

## Display

A display is a USB monitor (Generic USB Display). Linux's `gud` driver makes it an output like
any other monitor's, such as `HDMI-A-n`. So the console, a compositor or any DRM program can
draw on it. Its picture is exactly what the OS sent.

It offers its native mode and the standard smaller sizes. Its EDID names it `agent-hw`, at 96
dpi. The OS picks the mode. A new display starts black.

- `screenshot` waits for the OS to set a mode, up to `--timeout-ms` (10000 by default). Then
  it saves an RGB PNG at that size.
- `--settle-ms` also waits until the picture hasn't changed for that long.
- A blinking cursor or clock never settles. Then the `TIMEOUT` error says where the last change
  was. Use a `--settle-ms` shorter than the blink: 200 ms works for the Linux console's cursor.
- `get display1` shows `observed.mode`, which is `null` before the OS uses the display or
  after it lets go. It also shows `on`, `updates`, `bytes`, `ms_since_update`,
  `last_update_rect` and `modesets`.
- `record --stop` reports `duration_ms`, `frames`, `updates` and `blank_ms`. If nothing
  changed, it reports `still: true`.
- `--out` saves a video, in the format its file extension names. The video plays in real time
  at the native size. Smaller modes are letterboxed.
- Recording needs `ffmpeg`. If `--out` is wrong, the command fails and the recording keeps
  running.
- In a guest with no other screen, a compositor such as weston can run on the display:
  1. `apt-get install weston seatd`
  2. Start `seatd -g root` in the background.
  3. Start `XDG_RUNTIME_DIR=/run/w LIBSEAT_BACKEND=seatd weston --backend=drm` in the
     background.

  Keyboards and mice plugged into the same guest then control it.

### Placement

A display's position, its mode and which display is primary are the host's settings.

If placing our display moves the user's displays, they are moved back on unplug. If the daemon
crashed, the next daemon moves them back. This is skipped if the user rearranged them in the
meantime. `host displays` lists every display.

- macOS:
  - `--mode WxH[@Hz]` sets the mode.
  - `--position` takes `right-of`, `left-of`, `above` or `below`, then `:` and a device id,
    `primary` or a display id. It also takes `x,y`, in points.
  - `--scale 2` makes it HiDPI. `--mode 1920x1080 --scale 2` looks like 960x540. `observed`
    shows `points` and `scale`.
  - `--primary` makes it the main display.
  - `--rotate` other than 0 fails with `UNSUPPORTED`.
  - A mode the display doesn't offer, or an overlap, fails with `INVALID_ARGS`. `os.modes`
    lists the modes.
- Windows (`displayconfig`):
  - The same options, in pixels, plus `--rotate`. There is no `--scale`.
  - Display ids look like `<adapter luid>-<target id>`.
  - Displays come from `--via idd`.
- Linux:
  - `status` names the compositor it found, under `host_settings.displays.via`. It is one of
    `randr` (X11), `mutter`, `kwin` or `wlr-output-management` (sway, Hyprland, niri).
  - X11 has no `--scale`.
  - `wlr-output-management` has no `--primary` and no `right-of:primary`.
  - WSLg can't place displays.
  - Display ids are connector names.
  - If the guess is wrong, `--compositor x11|mutter|kwin|wlr` overrides it for as long as the
    daemon runs.
  - On X11, GNOME and KDE, placing a display left of or above the others moves them, because
    the desktop must start at 0,0.
- In a VM, arrange the guest's displays with the guest's own tools, through `vm exec`:
  - GNOME: `org.gnome.Mutter.DisplayConfig` over D-Bus (`GetCurrentState`, then
    `ApplyMonitorsConfig`).
  - KDE: `kscreen-doctor output.HDMI-A-2.position.1920,0`
  - sway: `swaymsg output HDMI-A-2 pos 1920 0 transform 90`
  - X11: `xrandr --output HDMI-2 --pos 1920x0 --rotate left`

  Each display's EDID serial ends in its id, such as `…-display2`. Without a GPU, mutter can
  drive several displays, but it needs a logind session, such as autologin on tty1. weston
  drives several side by side with `--additional-devices=card1`. sway and Xorg drive only one.

## Virtual machines

A VM is a QEMU guest that belongs to the session. `vm start` boots a disk image and returns at
once. Cloud images work as they are. `vm wait` waits until the guest agent answers.

- The image doesn't change unless you pass `--persist`. Otherwise the guest writes to a
  throwaway copy.
- By default, a cloud-init seed sets up the guest on first boot. It creates an `agent` user and
  installs `qemu-guest-agent` and `usbutils`. This needs network access. `--user-data`
  replaces the seed, and `--no-seed` leaves it out.
- `vm exec` runs a program as root. It needs `qemu-guest-agent` in the guest.
- `vm exec` returns when the program's output ends. So detach programs that keep running:
  `setsid -f prog </dev/null >/tmp/prog.log 2>&1`.
- A `warning` from `vm start` means there is no KVM. The guest is emulated and much slower.
- Ubuntu's minimal images lack most USB drivers, such as `cdc_acm`, `uvcvideo` and
  `snd-usb-audio`. Install `linux-modules-extra-$(uname -r)` in the guest, or use the standard
  image.
- A speaker in a VM records about 120 ms of silence after each sound. That is audio the guest
  had queued.
- VMs and their devices go away when the session stops.
