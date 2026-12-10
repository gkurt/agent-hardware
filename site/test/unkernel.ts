// Every device kind, enumerated by a real Linux USB stack: unkernel's kernel, in Node, on any OS and without root.
// Each kind is plugged into the guest's kwusb root hub; the test checks that Linux read the descriptors the device
// serves byte for byte (sysfs `descriptors`, what usbcore keeps), set its configuration, made each interface, read its
// strings, logged no enumeration error, and let it go on unplug. Class drivers are out of scope: unkernel has none.
//
// Run with Node (JSPI, 24+): `bun run --cwd site test:unkernel`, which builds the wasm bindings first.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { after, before, test } from 'node:test';
import { createKernel, type KernelHandle } from 'unkernel';
import { Hardware } from '#unkernel/hardware.ts';
import init, * as wasm from '#unkernel/wasm/agent_hardware_wasm.js';

/** How long the guest has to enumerate a device, or to let it go. */
const SETTLE_MS = 15_000;
/** The id a kind gets when it is the only one plugged. */
const ID = 'test1';

await init({ module_or_path: readFileSync(new URL(import.meta.resolve('#unkernel/wasm/agent_hardware_wasm_bg.wasm'))) });

// The kinds the guest's `agent-hardware help` lists: every one agent-hardware-wasm makes.
const help = await new Hardware(wasm).run(['help']);
const kinds = field(help.data, 'kinds');
assert.ok(Array.isArray(kinds) && kinds.length > 0, `help lists no kinds: ${JSON.stringify(help)}`);

let vm: KernelHandle;
let hardware: Hardware;

before(async () => {
  hardware = new Hardware(wasm);
  vm = await createKernel({ memoryMiB: 512, ...hardware.kernelOptions() });
  hardware.attach(vm);
});

after(async () => {
  await vm.stop();
});

/** `value[key]`, for the JSON envelopes carry. */
function field(value: unknown, key: string): unknown {
  if (typeof value !== 'object' || value === null) return undefined;
  const v: unknown = Reflect.get(value, key);
  return v;
}

async function sh(script: string): Promise<string> {
  const r = await vm.exec('sh', ['-c', script], { timeout: SETTLE_MS + 5_000 });
  assert.equal(r.exitCode, 0, `guest: ${script}\n${r.stdout}${r.stderr}`);
  return r.stdout;
}

/** A standard GET_DESCRIPTOR (USB 2.0 §9.4.3) asked of the device itself. */
function descriptor(device: wasm.Device, type: number, index: number, length: number): Uint8Array {
  const setup = new Uint8Array([0x80, 0x06, index, type, 0, 0, length & 0xff, length >> 8]);
  const data = device.controlIn(setup, length);
  assert.ok(data, `GET_DESCRIPTOR ${type}/${index} stalled`);
  return data;
}

/** What usbcore keeps in sysfs `descriptors`: the device descriptor, then each configuration's, whole (wTotalLength). */
function served(kind: string, id: string): Uint8Array {
  const device = new wasm.Device(kind, id, 16);
  try {
    const parts = [descriptor(device, 1, 0, 18)];
    const configurations = parts[0]?.[17] ?? 0;
    for (let i = 0; i < configurations; i++) {
      const head = descriptor(device, 2, i, 9);
      parts.push(descriptor(device, 2, i, (head[2] ?? 0) | ((head[3] ?? 0) << 8)));
    }
    return Uint8Array.from(parts.flatMap((p) => [...p]));
  } finally {
    device.free();
  }
}

const hex = (bytes: Uint8Array) => [...bytes].map((b) => b.toString(16).padStart(2, '0')).join(' ');

async function envelope(args: string[]) {
  const env = await hardware.run(args);
  assert.ok(env.ok, `agent-hardware ${args.join(' ')}: ${JSON.stringify(env.error)}`);
  return env.data;
}

/** The root hub port `plug` put the device on: sysfs names it 1-<port>. */
function usbPort(plugged: unknown): number {
  const port = field(field(plugged, 'unkernel'), 'usb_port');
  assert.equal(typeof port, 'number', `plug reported no usb_port: ${JSON.stringify(plugged)}`);
  return Number(port);
}

for (const kind of kinds.map(String)) {
  void test(`${kind}: enumerated by Linux`, async () => {
    // The stick has one id from boot: kwblk takes its medium then.
    const id = kind === 'storage' ? 'disk1' : ID;
    await sh('dmesg -c > /dev/null');
    const port = usbPort(await envelope(kind === 'storage' ? ['plug', kind] : ['plug', kind, '--id', id]));
    const dev = `/sys/bus/usb/devices/1-${port}`;
    try {
      // Configured: usbcore sets the configuration last, after reading every descriptor and string.
      await sh(
        `for i in $(seq 1 ${SETTLE_MS / 100}); do [ -n "$(cat ${dev}/bConfigurationValue 2>/dev/null)" ] && exit 0; sleep 0.1; done; ls ${dev}; exit 1`,
      );

      const expected = served(kind, id);
      const read = await sh(`od -A n -v -t x1 ${dev}/descriptors | tr -s ' \\n' ' '`);
      assert.equal(read.trim(), hex(expected), 'the descriptors Linux read are not the ones the device serves');

      const reference = new wasm.Device(kind, id, 16);
      try {
        const attr = async (name: string) => (await sh(`cat ${dev}/${name}`)).trim();
        assert.equal(await attr('idVendor'), reference.vendorId.toString(16).padStart(4, '0'));
        assert.equal(await attr('idProduct'), reference.productId.toString(16).padStart(4, '0'));
        assert.equal(await attr('manufacturer'), 'agent-hardware');
        assert.equal(await attr('serial'), reference.serialNumber);
        assert.equal(await attr('speed'), reference.highSpeed ? '480' : '12');
      } finally {
        reference.free();
      }

      // One sysfs interface per interface descriptor of the configuration it set.
      const interfaces = Number((await sh(`cat ${dev}/bNumInterfaces`)).trim());
      const made = (await sh(`ls -d ${dev}/1-${port}:* | wc -l`)).trim();
      assert.equal(Number(made), interfaces, 'interfaces in sysfs');

      const errors = (await sh(`dmesg | grep -iE 'error|fail|can.t|unable|not accepting|reset' || true`)).trim();
      assert.equal(errors, '', 'the kernel logged a problem enumerating it');
    } finally {
      await envelope(['unplug', id]);
      await sh(`for i in $(seq 1 ${SETTLE_MS / 100}); do [ -e ${dev} ] || exit 0; sleep 0.1; done; exit 1`);
    }
  });
}
