// Point the bin entry straight at the native executable, so a call doesn't start Node first.
//
// A symbolic link, not a copy or a hard link: on macOS the executable must run from inside
// AgentHardware.app, whose signature and provisioning profile grant its entitlements, and the
// kernel resolves the link to the path inside the bundle. Windows keeps the Node launcher, which
// npm's .cmd shim runs. Any failure leaves the launcher in place: it works, a little slower.
import { renameSync, rmSync, symlinkSync } from 'node:fs';
import { join, relative } from 'node:path';
import { executable, hasBuild, PACKAGE_ROOT } from '#lib/platform.js';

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
