import { describe, expect, test } from 'bun:test';
import { cask, parseChecksums } from '#scripts/homebrew-cask.ts';

// checksums.txt as release.yml writes it (`sha256sum -- *`), for v1.2.3.
const sha = (c: string) => c.repeat(64);
const checksums = [
  `${sha('a')}  AgentHardware-v1.2.3-universal-apple-darwin.zip`,
  `${sha('b')}  AgentHardware-v1.2.3-universal-apple-darwin.cdx.json`,
  `${sha('c')}  agent-hardware-v1.2.3-aarch64-unknown-linux-musl.tar.gz`,
  `${sha('d')}  agent-hardware-v1.2.3-x86_64-unknown-linux-musl.tar.gz`,
  `${sha('e')}  agent-hardware-v1.2.3-x86_64-pc-windows-msvc.zip`,
  '',
].join('\n');

describe('the Homebrew cask', () => {
  test('reads sha256sum output', () => {
    const sums = parseChecksums(checksums);
    expect(sums.get('agent-hardware-v1.2.3-x86_64-unknown-linux-musl.tar.gz')).toBe(sha('d'));
    expect(sums.size).toBe(5);
  });

  test('installs each OS and CPU its own asset, by its checksum', () => {
    const rb = cask('v1.2.3', checksums);
    expect(rb).toContain('version "1.2.3"');
    const block = (from: string, to: string) => rb.slice(rb.indexOf(from), rb.indexOf(to, rb.indexOf(from)));
    const mac = block('on_macos do', 'on_linux do');
    expect(mac).toContain(`sha256 "${sha('a')}"`);
    expect(mac).toContain('/releases/download/v#{version}/AgentHardware-v#{version}-universal-apple-darwin.zip"');
    const arm = block('on_arm do', '    end');
    expect(arm).toContain(`sha256 "${sha('c')}"`);
    expect(arm).toContain('agent-hardware-v#{version}-aarch64-unknown-linux-musl.tar.gz"');
    const intel = block('on_intel do', '    end');
    expect(intel).toContain(`sha256 "${sha('d')}"`);
    expect(intel).toContain('agent-hardware-v#{version}-x86_64-unknown-linux-musl.tar.gz"');
    expect(rb).not.toContain('1.2.3-'); // every URL takes the version from the cask's own
  });

  test('links the macOS CLI inside the app, whose signature grants its entitlements', () => {
    const rb = cask('v1.2.3', checksums);
    expect(rb).toContain('app "AgentHardware.app"');
    expect(rb).toContain('binary "#{appdir}/AgentHardware.app/Contents/MacOS/agent-hardware"');
  });

  test('refuses a release with an asset missing, or a tag that is not one', () => {
    const noArm = checksums.replace(/^.*aarch64-unknown-linux-musl.*$/m, '');
    expect(() => cask('v1.2.3', noArm)).toThrow('checksums.txt has no agent-hardware-v1.2.3-aarch64-unknown-linux-musl.tar.gz');
    expect(() => cask('1.2.3', checksums)).toThrow('is not a release tag');
  });
});
