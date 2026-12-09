import { describe, expect, test } from 'bun:test';
import { readFileSync } from 'node:fs';
import { setCargoVersion, setLockVersions, setPackageVersion } from './tegami.mts';

describe('the release version reaches Cargo', () => {
  test('Cargo.toml: only [workspace.package] version changes', () => {
    const manifest = readFileSync('Cargo.toml', 'utf8');
    const bumped = setCargoVersion(manifest, '9.8.7');
    const current = /^\[workspace\.package\]\nversion = "([^"]*)"/m.exec(manifest)?.[1];
    expect(current).toBeDefined();
    expect(bumped).toBe(manifest.replace(`[workspace.package]\nversion = "${current}"`, '[workspace.package]\nversion = "9.8.7"'));
    // Dependency versions elsewhere are left alone.
    expect(bumped).toContain('serde = { version = "1"');
  });

  test('Cargo.toml without the version is refused', () => {
    expect(() => setCargoVersion('[workspace]\nmembers = []\n', '1.0.0')).toThrow();
  });

  test("Cargo.lock: the workspace's crates, and nothing else", () => {
    const lock = readFileSync('Cargo.lock', 'utf8');
    const bumped = setLockVersions(lock, '9.8.7');
    const ours = [...bumped.matchAll(/name = "(agent-hardware[a-z-]*)"\nversion = "([^"]*)"/g)];
    expect(ours.length).toBeGreaterThanOrEqual(9);
    for (const [, , version] of ours) expect(version).toBe('9.8.7');
    // Every other package's entry is unchanged.
    const others = (text: string) => text.split('[[package]]').filter((p) => !/name = "agent-hardware/.test(p));
    expect(others(bumped)).toEqual(others(lock));
  });

  test('npm/package.json: only its own version changes', () => {
    const manifest = readFileSync('npm/package.json', 'utf8');
    const bumped = setPackageVersion(manifest, '9.8.7');
    expect(JSON.parse(bumped)).toEqual({ ...JSON.parse(manifest), version: '9.8.7' });
    expect(bumped.split('\n').length).toBe(manifest.split('\n').length);
  });
});
