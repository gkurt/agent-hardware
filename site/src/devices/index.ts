// Every device the demo shows, in the order the console lists them. Each folder holds the device's graphic
// (Graphic.astro), the app it opens on the computer's screen if any (App.astro), and its commands (device.ts); where it
// sits around the computer is in layout.ts.

import type { Device } from '#demo/types.ts';
import battery from './battery/device.ts';
import ble from './ble/device.ts';
import bluetooth from './bluetooth/device.ts';
import camera from './camera/device.ts';
import display from './display/device.ts';
import gamepad from './gamepad/device.ts';
import gps from './gps/device.ts';
import headset from './headset/device.ts';
import keyboard from './keyboard/device.ts';
import microphone from './microphone/device.ts';
import midi from './midi/device.ts';
import mouse from './mouse/device.ts';
import network from './network/device.ts';
import pen from './pen/device.ts';
import printer from './printer/device.ts';
import printer3d from './printer3d/device.ts';
import scanner from './scanner/device.ts';
import securityKey from './security-key/device.ts';
import sensors from './sensors/device.ts';
import serial from './serial/device.ts';
import smartcard from './smartcard/device.ts';
import speaker from './speaker/device.ts';
import storage from './storage/device.ts';
import touchscreen from './touchscreen/device.ts';

export const devices: Device[] = [
  keyboard,
  mouse,
  gamepad,
  touchscreen,
  pen,
  camera,
  microphone,
  speaker,
  headset,
  storage,
  serial,
  securityKey,
  gps,
  sensors,
  battery,
  smartcard,
  printer,
  midi,
  scanner,
  printer3d,
  network,
  bluetooth,
  ble,
  display,
];
