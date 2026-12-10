import { describe, expect, test } from 'bun:test';
import { BUILT_GLIBC, oldGlibc, unsupported } from '#npm/lib/platform.js';

describe('the npm launcher says where no build runs', () => {
  const glibc = (path: string) => path.startsWith('/lib');

  test('every released build runs where its OS has what it needs', () => {
    expect(unsupported({ platform: 'win32', arch: 'x64' })).toBeUndefined();
    expect(unsupported({ platform: 'darwin', arch: 'arm64' })).toBeUndefined();
    expect(unsupported({ platform: 'linux', arch: 'x64', exists: glibc })).toBeUndefined();
    expect(unsupported({ platform: 'linux', arch: 'arm64', exists: glibc })).toBeUndefined();
  });

  test('platforms with no build are named', () => {
    expect(unsupported({ platform: 'darwin', arch: 'x64' })).toStartWith('no build for darwin-x64');
    expect(unsupported({ platform: 'win32', arch: 'arm64' })).toStartWith('no build for win32-arm64');
    expect(unsupported({ platform: 'freebsd', arch: 'x64' })).toStartWith('no build for freebsd-x64');
  });

  test("Linux without glibc's loader (musl) is refused", () => {
    expect(unsupported({ platform: 'linux', arch: 'x64', exists: () => false })).toContain('needs glibc');
    expect(unsupported({ platform: 'linux', arch: 'arm64', exists: () => false })).toContain('needs glibc');
  });

  test('an older glibc is warned of, by number rather than by string', () => {
    expect(oldGlibc('2.31')).toContain('2.31');
    expect(oldGlibc('2.9')).toBeDefined();
    expect(oldGlibc(BUILT_GLIBC)).toBeUndefined();
    expect(oldGlibc('2.39')).toBeUndefined();
    expect(oldGlibc('3.0')).toBeUndefined();
  });
});
