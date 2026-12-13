// What the page shows for each device: shell lines it types into the guest's terminal, which plug the device with
// the guest's `agent-hardware` command and then show what the guest's own tools see of it.

export interface Demo {
  kind: string;
  label: string;
  /** One sentence: where the device goes in the guest. */
  about: string;
  /** Typed into the terminal in order, each after the one before finished. */
  lines: string[];
}

export const demos: Demo[] = [
  {
    kind: 'keyboard',
    label: 'Keyboard',
    about: 'A USB boot keyboard on the guest’s root hub; its keys reach /dev/input/event0 through kwinput.',
    lines: [
      'agent-hardware plug keyboard | grep -E \'"(id|usb_port)"\'',
      "timeout 4 evtest /dev/input/event0 & sleep 1; agent-hardware type kbd1 'Hi!' >/dev/null; wait",
    ],
  },
  {
    kind: 'mouse',
    label: 'Mouse',
    about: 'A USB HID mouse; motion, buttons and the wheel reach /dev/input/event1.',
    lines: [
      'agent-hardware plug mouse | grep -E \'"(id|usb_port)"\'',
      'timeout 4 evtest /dev/input/event1 & sleep 1; agent-hardware move mouse1 40 -10 >/dev/null; agent-hardware click mouse1 >/dev/null; wait',
    ],
  },
  {
    kind: 'touchscreen',
    label: 'Touchscreen',
    about: 'A ten-finger HID touchscreen; a tap reaches kwinput’s absolute pointer, /dev/input/event2.',
    lines: [
      'agent-hardware plug touchscreen | grep -E \'"(id|usb_port)"\'',
      'timeout 4 evtest /dev/input/event2 & sleep 1; agent-hardware tap touch1 0.5,0.25 >/dev/null; wait',
    ],
  },
  {
    kind: 'pen',
    label: 'Pen',
    about: 'A HID stylus; its tip reaches /dev/input/event2 as a press at its point.',
    lines: [
      'agent-hardware plug pen | grep -E \'"(id|usb_port)"\'',
      'timeout 4 evtest /dev/input/event2 & sleep 1; agent-hardware pen pen1 down 0.25,0.75 >/dev/null; agent-hardware pen pen1 up 0.25,0.75 >/dev/null; wait',
    ],
  },
  {
    kind: 'gamepad',
    label: 'Gamepad',
    about: 'A HID gamepad. The guest enumerates it; with no gamepad device in unkernel, its buttons stay on USB.',
    lines: ['agent-hardware plug gamepad | grep -E \'"(id|usb_port)"\'', 'agent-hardware press pad1 a | grep -E \'"(a|note)"\''],
  },
  {
    kind: 'camera',
    label: 'Camera',
    about: 'A UVC webcam; its pattern streams to /dev/video0 through kwcam. The bars start with 75% white, Y 181.',
    lines: [
      'agent-hardware plug camera | grep -E \'"(id|usb_port)"\'',
      'dd if=/dev/video0 bs=460800 count=1 2>/dev/null | od -A d -t u1 -N 8',
      'agent-hardware feed cam1 color:#e4470f >/dev/null; dd if=/dev/video0 bs=460800 count=1 2>/dev/null | od -A d -t u1 -N 8',
    ],
  },
  {
    kind: 'microphone',
    label: 'Microphone',
    about: 'A USB microphone; its tone is what the guest records from /dev/dsp (kwsnd’s capture).',
    lines: [
      'agent-hardware plug microphone | grep -E \'"(id|usb_port)"\'',
      'agent-hardware feed mic1 tone:1000 >/dev/null; dd if=/dev/dsp bs=800 count=1 2>/dev/null | od -A n -t d1 | head -2',
    ],
  },
  {
    kind: 'speaker',
    label: 'Speaker',
    about: 'A USB speaker; what the guest plays to /dev/dsp is what `record` measures.',
    lines: [
      'agent-hardware plug speaker | grep -E \'"(id|usb_port)"\'',
      "agent-hardware record spk1 >/dev/null; dd if=/dev/urandom of=/dev/dsp bs=4000 count=1 2>/dev/null; agent-hardware record spk1 --stop | grep -E '(seconds|dbfs)'",
    ],
  },
  {
    kind: 'headset',
    label: 'Headset',
    about:
      'A USB headset: earphones, a microphone and call controls in one composite device. The guest enumerates its four interfaces; with no headset device in unkernel, its sound and buttons stay on USB.',
    lines: ['agent-hardware plug headset | grep -E \'"(id|usb_port)"\'', 'agent-hardware hold hs1 hook | grep -A1 \'"held"\''],
  },
  {
    kind: 'storage',
    label: 'USB stick',
    about: 'A USB mass storage stick; its medium is also /dev/wda (kwblk), which the guest formats and mounts.',
    lines: [
      'agent-hardware plug storage | grep -E \'"(id|usb_port)"\'',
      'mkfs.vfat /dev/wda >/dev/null && mount /dev/wda /mnt && echo "left by the guest" > /mnt/note.txt && ls -l /mnt && umount /mnt',
    ],
  },
  {
    kind: 'serial',
    label: 'Serial port',
    about: 'A CDC-ACM serial port; what the agent sends, the guest reads from /dev/ttyACM0, and the reverse.',
    lines: [
      'agent-hardware plug serial | grep -E \'"(id|usb_port)"\'',
      "stty -F /dev/ttyACM0 raw -echo; timeout 3 cat /dev/ttyACM0 & sleep 1; agent-hardware send serial1 'hello from the agent\\r\\n' >/dev/null; echo AT > /dev/ttyACM0; wait",
      'agent-hardware read serial1 | grep \'"data"\'',
    ],
  },
  {
    kind: 'gps',
    label: 'GPS',
    about: 'A GPS receiver; its NMEA sentences, one epoch a second, arrive on /dev/ttyACM1 as it drives across Paris.',
    lines: [
      'agent-hardware plug gps | grep -E \'"(id|usb_port)"\'',
      'agent-hardware position gps1 48.8584,2.2945 48.8606,2.3376 --speed 12 >/dev/null; timeout 3 cat /dev/ttyACM1 | grep RMC',
    ],
  },
  {
    kind: 'security-key',
    label: 'Security key',
    about: 'A FIDO2 key (CTAPHID). The guest enumerates it; this kernel has no hidraw for a browser to reach it through.',
    lines: ['agent-hardware plug security-key | grep -E \'"(id|usb_port)"\''],
  },
  {
    kind: 'sensors',
    label: 'Sensors',
    about: 'A HID sensor hub; turning it sets the accelerometer its reports carry.',
    lines: [
      'agent-hardware plug sensors | grep -E \'"(id|usb_port)"\'',
      'agent-hardware sensor sensors1 accel landscape-left | grep -A4 \'"accel": \\[\'',
    ],
  },
  {
    kind: 'battery',
    label: 'Battery',
    about: 'A HID Power Device battery; its charge and charger are what its reports say.',
    lines: [
      'agent-hardware plug battery | grep -E \'"(id|usb_port)"\'',
      'agent-hardware battery bat1 15 --unplugged | grep -E \'"(level|plugged|charging)"\'',
    ],
  },
  {
    kind: 'smartcard',
    label: 'Smart card',
    about: 'A CCID reader with a PIV card in it. The guest enumerates it; pcscd would reach it through usbfs.',
    lines: ['agent-hardware plug smartcard | grep -E \'"(id|usb_port)"\''],
  },
  {
    kind: 'printer',
    label: 'Printer',
    about:
      'A USB printer: a raw bidirectional interface and two IPP-over-USB ones. The guest enumerates it; ipp-usb would reach it through usbfs.',
    lines: ['agent-hardware plug printer | grep -E \'"(id|usb_port)"\''],
  },
  {
    kind: 'midi',
    label: 'MIDI',
    about:
      'A USB MIDI interface (USB MIDI 1.0): an audio control interface and a MIDIStreaming one with a bulk endpoint each way. The guest enumerates it; snd-usb-audio would make it an ALSA MIDI port.',
    lines: ['agent-hardware plug midi | grep -E \'"(id|usb_port)"\''],
  },
  {
    kind: 'scanner',
    label: 'Scanner',
    about:
      'An eSCL scanner over USB: two IPP-over-USB interfaces and nothing else. The guest enumerates it; ipp-usb would reach it through usbfs, and sane-airscan would scan from it.',
    lines: ['agent-hardware plug scanner | grep -E \'"(id|usb_port)"\''],
  },
  {
    kind: 'network',
    label: 'Network',
    about:
      'A USB Ethernet adapter (CDC NCM): a communication interface and a data interface whose second setting carries the frames. The guest enumerates it; cdc_ncm would make it a network interface on a network the agent controls.',
    lines: ['agent-hardware plug network | grep -E \'"(id|usb_port)"\''],
  },
  {
    kind: 'display',
    label: 'Display',
    about: 'A Generic USB Display (gud). The guest enumerates it; the screen beside the terminal is kwfb, /dev/fb0.',
    lines: [
      'agent-hardware plug display | grep -E \'"(id|usb_port)"\'',
      // kwfb shows a picture only while a program has /dev/fb0 open: hold it a moment.
      '(dd if=/dev/urandom bs=1228800 count=1 2>/dev/null; sleep 2) > /dev/fb0; echo drew noise on /dev/fb0',
    ],
  },
];
