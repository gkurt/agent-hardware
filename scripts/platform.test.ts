import { describe, expect, test } from 'bun:test';
import { executable, PLATFORMS, unsupported } from '#npm/lib/platform.js';

describe('the npm launcher finds a build for each released platform', () => {
  test('every released OS and CPU has one', () => {
    for (const key of ['darwin-arm64', 'darwin-x64', 'linux-x64', 'linux-arm64', 'win32-x64', 'win32-arm64']) {
      const [platform, arch] = key.split('-');
      expect(unsupported(platform, arch)).toBeUndefined();
      expect(executable(platform, arch)).toBeDefined();
    }
  });

  test('both Mac CPUs run the one universal app', () => {
    expect(executable('darwin', 'arm64')).toBe(executable('darwin', 'x64'));
  });

  test('where release.yml unpacks each build', () => {
    // The vendor/ directories scripts/npm-assemble.sh fills.
    const dirs = new Set(Object.values(PLATFORMS).map((p) => p.dir));
    expect([...dirs].toSorted()).toEqual(['darwin', 'linux-arm64', 'linux-x64', 'win32-arm64', 'win32-x64']);
  });

  test('platforms with no build are named', () => {
    expect(unsupported('freebsd', 'x64')).toStartWith('no build for freebsd-x64');
    expect(unsupported('linux', 'riscv64')).toStartWith('no build for linux-riscv64');
    expect(executable('freebsd', 'x64')).toBeUndefined();
  });
});
