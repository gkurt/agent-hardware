// One agent-hardware device as a USB device of unkernel's guest: kwusb's host controller takes any object with WebUSB's
// USBDevice methods, and each transfer here goes to the device's own class function (agent-hardware-usb, in wasm), the
// same descriptors and reports `plug` serves over USB/IP.

import type { UsbBackend, UsbControlSetup, UsbInResult, UsbOutResult } from 'unkernel';
import type { Device } from './wasm/agent_hardware_wasm.js';

const REQUEST_TYPES = { standard: 0, class: 1, vendor: 2 } as const;
const RECIPIENTS = { device: 0, interface: 1, endpoint: 2, other: 3 } as const;

/** How often an IN transfer asks again while the device has nothing (a real device NAKs until it has). */
const NAK_RETRY_MS = 4;

/** The 8-byte SETUP packet (USB 2.0 §9.3) for `setup`, `length` bytes in direction `dirIn`. */
function setupPacket(setup: UsbControlSetup, dirIn: boolean, length: number): Uint8Array {
  const b = new Uint8Array(8);
  const v = new DataView(b.buffer);
  b[0] = (dirIn ? 0x80 : 0) | (REQUEST_TYPES[setup.requestType] << 5) | RECIPIENTS[setup.recipient];
  b[1] = setup.request;
  v.setUint16(2, setup.value, true);
  v.setUint16(4, setup.index, true);
  v.setUint16(6, length, true);
  return b;
}

const stall = (): UsbOutResult => ({ status: 'stall', bytesWritten: 0 });

export function usbBackend(device: Device): UsbBackend {
  // Set by close: the guest let go of the device, or it was unplugged.
  const plug = { gone: false };
  const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
  return {
    info: {
      vendorId: device.vendorId,
      productId: device.productId,
      manufacturerName: 'agent-hardware',
      productName: device.name,
      serialNumber: device.serialNumber,
      label: device.name,
    },
    open: async () => {},
    close: async () => {
      plug.gone = true;
    },
    selectConfiguration: async () => {},
    claimInterface: async () => {},
    releaseInterface: async () => {},
    selectAlternateInterface: async () => {},
    clearHalt: async () => {},
    reset: async () => {},
    controlTransferIn: async (setup, length): Promise<UsbInResult> => {
      const data = device.controlIn(setupPacket(setup, true, length), length);
      return data ? { status: 'ok', data } : { status: 'stall' };
    },
    controlTransferOut: async (setup, data = new Uint8Array()): Promise<UsbOutResult> =>
      device.controlOut(setupPacket(setup, false, data.length), data) ? { status: 'ok', bytesWritten: data.length } : stall(),
    transferIn: async (endpoint, length): Promise<UsbInResult> => {
      if (!device.hasIn(endpoint)) return { status: 'stall' };
      while (!plug.gone) {
        const data = device.transferIn(endpoint, length);
        if (data) return { status: 'ok', data };
        await sleep(NAK_RETRY_MS);
      }
      throw new DOMException('the device was unplugged', 'NotFoundError');
    },
    transferOut: async (endpoint, data): Promise<UsbOutResult> =>
      device.transferOut(endpoint, data) ? { status: 'ok', bytesWritten: data.length } : stall(),
  };
}
