// Point the bin entry straight at the native executable, so a call doesn't start Node first.
//
// A symbolic link, not a copy or a hard link: on macOS the executable must run from inside
// AgentHardware.app, whose signature and provisioning profile grant its entitlements, and the
// kernel resolves the link to the path inside the bundle. Windows keeps the Node launcher, which
// npm's .cmd shim runs. Any failure leaves the launcher in place: it works, a little slower.
//
// Where no build runs here, the launcher stays too, to say why on every call: npm shows an
// install script's output only when it fails, and failing would break the install of every
// project that lists agent-hardware, on the systems that can't run it as on those that can.
import { renameSync, rmSync, symlinkSync } from 'node:fs';
import { join, relative } from 'node:path';
import { executable, hasBuild, oldGlibc, PACKAGE_ROOT, unsupported } from '#lib/platform.js';

const reason = unsupported();
if (reason !== undefined) {
  console.error(`agent-hardware: ${reason}`);
  process.exit(0);
}
const warning = oldGlibc();
if (warning !== undefined) console.error(`agent-hardware: ${warning}`);

const exe = executable();
if (process.platform !== 'win32' && hasBuild(exe)) {
  const entry = join(PACKAGE_ROOT, 'bin', 'agent-hardware');
  const temporary = `${entry}.link-${process.pid}`;
  try {
    symlinkSync(relative(join(PACKAGE_ROOT, 'bin'), exe), temporary);
    renameSync(temporary, entry);
  } catch (error) {
    rmSync(temporary, { force: true });
    console.error(`agent-hardware: keeping the Node launcher (${error instanceof Error ? error.message : String(error)})`);
  }
}
