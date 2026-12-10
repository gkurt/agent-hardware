// Where each platform's build sits in the package: release.yml unpacks the release archives
// into vendor/<key>/, as they are, so the Windows camera DLLs stay beside the .exe and the macOS
// binary inside AgentHardware.app (its camera extension needs the signed bundle around it).
import { existsSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

export const PACKAGE_ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');

/**
 * Each build, and on Linux the dynamic loader it names (its ELF PT_INTERP): the glibc one, so
 * the executable can't start where that file is missing, as on musl systems such as Alpine.
 * @type {Record<string, { target: string, executable: string, interpreter?: string }>}
 */
export const PLATFORMS = {
  'darwin-arm64': { target: 'aarch64-apple-darwin', executable: 'AgentHardware.app/Contents/MacOS/agent-hardware' },
  'linux-x64': {
    target: 'x86_64-unknown-linux-gnu',
    executable: 'agent-hardware',
    interpreter: '/lib64/ld-linux-x86-64.so.2',
  },
  'linux-arm64': {
    target: 'aarch64-unknown-linux-gnu',
    executable: 'agent-hardware',
    interpreter: '/lib/ld-linux-aarch64.so.1',
  },
  'win32-x64': { target: 'x86_64-pc-windows-msvc', executable: 'agent-hardware.exe' },
};

/** The glibc the Linux builds link against: release.yml builds them on Ubuntu 22.04. */
export const BUILT_GLIBC = '2.35';

/** The native executable for this OS and CPU, or undefined where no build is released. */
export function executable(platform = process.platform, arch = process.arch) {
  const entry = PLATFORMS[`${platform}-${arch}`];
  if (entry === undefined) return undefined;
  return join(PACKAGE_ROOT, 'vendor', `${platform}-${arch}`, entry.executable);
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
 * Why no released build can run on this system, or undefined where one can.
 * @param {{ platform?: string, arch?: string, exists?: (path: string) => boolean }} [system]
 *   the current one by default
 */
export function unsupported({ platform = process.platform, arch = process.arch, exists = existsSync } = {}) {
  const entry = PLATFORMS[`${platform}-${arch}`];
  if (entry === undefined) return `no build for ${platform}-${arch} (released: ${supported()})`;
  if (entry.interpreter === undefined || exists(entry.interpreter)) return undefined;
  return `the Linux build needs glibc (${entry.interpreter}), which this system lacks; musl systems such as Alpine have none`;
}

/**
 * A warning where this system's glibc is older than the one the Linux builds link against: they
 * may then fail to start, naming the missing GLIBC_ version. Undefined where it isn't older, or
 * where the runtime doesn't say (Node reports it; Bun may not).
 * @param {string | undefined} version this system's glibc, `ldd --version`'s
 */
export function oldGlibc(version = glibcVersion()) {
  if (version === undefined || !olderThan(version, BUILT_GLIBC)) return undefined;
  return `the Linux build links against glibc ${BUILT_GLIBC}, and this system has ${version}: it may not start`;
}

function glibcVersion() {
  if (process.platform !== 'linux') return undefined;
  const report = process.report.getReport();
  if (!('header' in report) || typeof report.header !== 'object' || report.header === null) return undefined;
  if (!('glibcVersionRuntime' in report.header)) return undefined;
  const version = report.header.glibcVersionRuntime;
  return typeof version === 'string' ? version : undefined;
}

/**
 * Dotted versions, compared part by part as numbers.
 * @param {string} version
 * @param {string} than
 */
function olderThan(version, than) {
  const a = version.split('.').map(Number);
  const b = than.split('.').map(Number);
  for (let i = 0; i < Math.max(a.length, b.length); i++) {
    const difference = (a[i] ?? 0) - (b[i] ?? 0);
    if (difference !== 0) return difference < 0;
  }
  return false;
}
