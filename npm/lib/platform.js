// Where each platform's build sits in the package: release.yml unpacks the release archives
// into vendor/<key>/, as they are, so the Windows camera DLLs stay beside the .exe and the macOS
// binary inside AgentHardware.app (its camera extension needs the signed bundle around it).
import { existsSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

export const PACKAGE_ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');

/** @type {Record<string, { target: string, executable: string }>} */
export const PLATFORMS = {
  'darwin-arm64': { target: 'aarch64-apple-darwin', executable: 'AgentHardware.app/Contents/MacOS/agent-hardware' },
  'linux-x64': { target: 'x86_64-unknown-linux-gnu', executable: 'agent-hardware' },
  'linux-arm64': { target: 'aarch64-unknown-linux-gnu', executable: 'agent-hardware' },
  'win32-x64': { target: 'x86_64-pc-windows-msvc', executable: 'agent-hardware.exe' },
};

/** The native executable for this OS and CPU, or undefined where no build is released. */
export function executable(platform = process.platform, arch = process.arch) {
  const entry = PLATFORMS[`${platform}-${arch}`];
  if (entry === undefined) return undefined;
  return join(PACKAGE_ROOT, 'vendor', `${platform}-${arch}`, entry.executable);
}

export function supported() {
  return Object.keys(PLATFORMS).join(', ');
}

/** Whether this package was installed with the native builds in it (not a bare checkout). */
export function hasBuild(path) {
  return path !== undefined && existsSync(path);
}
