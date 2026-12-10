// Where each platform's build sits in the package: release.yml unpacks the release archives
// into vendor/<dir>/, as they are, so the Windows camera DLLs stay beside the .exe and the macOS
// binary inside AgentHardware.app (its camera extension needs the signed bundle around it).
import { existsSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

export const PACKAGE_ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');

/**
 * Each OS and CPU's build: the release target it comes from, and where it is unpacked. The
 * Linux builds are static (musl), so they run on any distribution; the macOS app is universal,
 * one bundle for Apple silicon and Intel.
 * @type {Record<string, { target: string, dir: string, executable: string }>}
 */
export const PLATFORMS = {
  'darwin-arm64': {
    target: 'universal-apple-darwin',
    dir: 'darwin',
    executable: 'AgentHardware.app/Contents/MacOS/agent-hardware',
  },
  'darwin-x64': {
    target: 'universal-apple-darwin',
    dir: 'darwin',
    executable: 'AgentHardware.app/Contents/MacOS/agent-hardware',
  },
  'linux-x64': { target: 'x86_64-unknown-linux-musl', dir: 'linux-x64', executable: 'agent-hardware' },
  'linux-arm64': { target: 'aarch64-unknown-linux-musl', dir: 'linux-arm64', executable: 'agent-hardware' },
  'win32-x64': { target: 'x86_64-pc-windows-msvc', dir: 'win32-x64', executable: 'agent-hardware.exe' },
  'win32-arm64': { target: 'aarch64-pc-windows-msvc', dir: 'win32-arm64', executable: 'agent-hardware.exe' },
};

/**
 * The native executable for this OS and CPU, or undefined where no build is released.
 * @param {string} [platform] `process.platform` by default
 * @param {string} [arch] `process.arch` by default
 */
export function executable(platform = process.platform, arch = process.arch) {
  const entry = PLATFORMS[`${platform}-${arch}`];
  if (entry === undefined) return undefined;
  return join(PACKAGE_ROOT, 'vendor', entry.dir, entry.executable);
}

export function supported() {
  return Object.keys(PLATFORMS).join(', ');
}

/**
 * Whether this package was installed with the native builds in it (not a bare checkout).
 * @param {string | undefined} path
 * @returns {path is string}
 */
export function hasBuild(path) {
  return path !== undefined && existsSync(path);
}

/**
 * Why no released build runs on this OS and CPU, or undefined where one does.
 * @param {string} [platform] `process.platform` by default
 * @param {string} [arch] `process.arch` by default
 */
export function unsupported(platform = process.platform, arch = process.arch) {
  if (PLATFORMS[`${platform}-${arch}`] !== undefined) return undefined;
  return `no build for ${platform}-${arch} (released: ${supported()})`;
}
