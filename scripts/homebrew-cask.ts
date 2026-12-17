// The Homebrew cask for a release: `bun scripts/homebrew-cask.ts <tag> <checksums.txt>` prints
// Casks/agent-hardware.rb for the tap (gkurt/homebrew-tap), and release.yml commits it there.
//
// A cask, not a formula, on both OSes, so `brew install gkurt/tap/agent-hardware` means one thing
// (a formula and a cask of the same name make brew pick the formula). On macOS it installs the
// notarized AgentHardware.app into /Applications, where `setup` activates its extensions from,
// and links the CLI inside the bundle, whose signature grants its entitlements: a copy outside
// the bundle would lose them. On Linux it links the static musl binary. Homebrew does not run on
// Windows, which keeps npm.

const REPO = 'https://github.com/gkurt/agent-hardware';

/** The SHA-256 of each asset in a release's checksums.txt (`sha256sum` output), by name. */
export function parseChecksums(text: string): Map<string, string> {
  const sums = new Map<string, string>();
  for (const line of text.split('\n')) {
    const [, sha, name] = /^([0-9a-f]{64}) [ *](.+)$/.exec(line.trim()) ?? [];
    if (sha !== undefined && name !== undefined) sums.set(name, sha);
  }
  return sums;
}

/** Casks/agent-hardware.rb for the release `tag` (v1.2.3), with its assets' checksums. */
export function cask(tag: string, checksums: string): string {
  if (!/^v\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/.test(tag)) throw new Error(`${tag} is not a release tag (v1.2.3)`);
  const sums = parseChecksums(checksums);
  const sum = (asset: string) => {
    const found = sums.get(asset);
    if (found === undefined) throw new Error(`checksums.txt has no ${asset}`);
    return found;
  };
  // The asset names release.yml gives, with the version in Homebrew's own interpolation, so a
  // reader of the cask sees one version.
  const asset = (name: string) => `${REPO}/releases/download/v#{version}/${name.replaceAll(tag, 'v#{version}')}`;
  const mac = `AgentHardware-${tag}-universal-apple-darwin.zip`;
  const linux = (target: string) => `agent-hardware-${tag}-${target}.tar.gz`;
  const intel = linux('x86_64-unknown-linux-musl');
  const arm = linux('aarch64-unknown-linux-musl');

  return `# Written by agent-hardware's release workflow (scripts/homebrew-cask.ts): edits here are replaced.
cask "agent-hardware" do
  version "${tag.slice(1)}"

  on_macos do
    sha256 "${sum(mac)}"

    url "${asset(mac)}"

    app "AgentHardware.app"
    # The CLI stays inside the bundle: its signature and provisioning profile grant its
    # entitlements, and the link resolves to it there.
    binary "#{appdir}/AgentHardware.app/Contents/MacOS/agent-hardware"
  end
  on_linux do
    on_arm do
      sha256 "${sum(arm)}"

      url "${asset(arm)}"
    end
    on_intel do
      sha256 "${sum(intel)}"

      url "${asset(intel)}"
    end

    binary "agent-hardware"
  end

  name "agent-hardware"
  desc "Virtual peripherals for AI agents"
  homepage "${REPO}"

  livecheck do
    url :url
    strategy :github_latest
  end

  caveats <<~EOS
    The most faithful backends need a one-time setup (--print shows what it would do):
      sudo agent-hardware setup
    \`agent-hardware status\` says what works here. Rerun setup after upgrading.

    Before uninstalling, undo it:
      sudo agent-hardware teardown
  EOS
end
`;
}

if (import.meta.main) {
  const [tag, path] = Bun.argv.slice(2);
  if (tag === undefined || path === undefined) {
    console.error('usage: bun scripts/homebrew-cask.ts <tag> <checksums.txt>');
    process.exit(2);
  }
  process.stdout.write(cask(tag, await Bun.file(path).text()));
}
