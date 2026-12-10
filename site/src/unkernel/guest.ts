// Small tools the page installs in unkernel's guest (its base shell is busybox), to show what the devices deliver.

/**
 * `evtest [DEVICE]`: the input events a device delivers, decoded as evtest(1) prints them. struct input_event on aarch64
 * is 24 bytes, a 16-byte timeval then u16 type, u16 code and s32 value (linux/input.h); od prints it as 12 u16 words.
 * One dd keeps the device open (evdev drops what comes while no one has it open) and reads whole events.
 */
const evtest = String.raw`#!/bin/sh
dev=${'$'}{1:-/dev/input/event0}
echo "Reading $dev; Ctrl-C to stop"
dd if="$dev" bs=24 2>/dev/null | od -A n -v -t u2 -w24 | awk '
  BEGIN { split("SYN KEY REL ABS", types, " ") }
  $9 > 0 {
    v = $11 + $12 * 65536; if (v >= 2147483648) v -= 4294967296
    printf "EV_%s code %d value %d\n", types[$9 + 1], $10, v; fflush()
  }'
`;

/**
 * `usbdevices`: every USB device the guest enumerated, its ids and strings, and each interface's class (USB-IF class
 * codes), from sysfs: what the kernel read from the descriptors.
 */
const usbdevices = String.raw`#!/bin/sh
for d in /sys/bus/usb/devices/[0-9]*-[0-9]*; do
  case $d in *:*) continue ;; esac
  printf '%s  %s:%s  %s %s\n' "${'$'}{d##*/}" "$(cat $d/idVendor)" "$(cat $d/idProduct)" "$(cat $d/manufacturer 2>/dev/null)" "$(cat $d/product 2>/dev/null)"
  for i in $d/*:*; do
    [ -e "$i/bInterfaceClass" ] || continue
    c=$(cat $i/bInterfaceClass)
    case $c in 01) n=audio ;; 02) n=communications ;; 03) n=HID ;; 08) n="mass storage" ;; 0a) n="CDC data" ;;
      0b) n="smart card" ;; 0e) n=video ;; ff) n=vendor ;; *) n=other ;; esac
    printf '    interface %s  class %s (%s) subclass %s protocol %s\n' "${'$'}{i##*.}" "$c" "$n" "$(cat $i/bInterfaceSubClass)" "$(cat $i/bInterfaceProtocol)"
  done
done
`;

/** The tools, by name; the page writes them to /usr/bin, which the login shell's PATH has. */
export const tools: Record<string, string> = { evtest, usbdevices };
