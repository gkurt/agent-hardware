# Releasing

agent-hardware ships binaries. For Linux and Windows it ships the CLI. On Windows the CLI
comes with its camera DLLs. For macOS it ships `AgentHardware.app`. The binaries go out as the
npm package `agent-hardware`, as GitHub Release archives, and as a Homebrew cask for macOS and
Linux. Versions and changelogs come from
[Tegami](https://tegami.fuma-nama.dev). The binaries come from CI.

## The flow

1. **Every change that ships gets a changelog entry**, `.tegami/<slug>.md`, in the same PR:

   ```md
   ---
   packages:
     agent-hardware: minor
   ---

   ### Cameras on macOS
   ```

   `bun run tegami` writes one interactively. The heading is the entry. A sentence under it
   is optional. The bump is `patch`, `minor` or `major`.

   The entry must have a heading. Tegami silently drops an entry without one. Write only what
   landed. For a change users notice, write its effect. For a refactor, write the new shape
   or the API that was removed.
2. **`version.yml` keeps a release PR open.** On every push to main that has pending
   entries, `tegami ci` opens or updates `chore: release v<version>`. That PR bumps
   `package.json`, `npm/package.json`, `Cargo.toml` and `Cargo.lock` to the one new version.
   It also writes `CHANGELOG.md`.
3. **Merging the release PR releases.** `version.yml` sees that the push changed the version.
   It pushes the tag `v<version>`, and starts `release.yml` on it.
4. **`release.yml` builds and publishes.** First it checks that the tag, `package.json`,
   `npm/package.json` and `Cargo.toml` agree. Then it builds these archives, named by Rust
   target:
   - `agent-hardware-v<version>-x86_64-unknown-linux-musl.tar.gz` and
     `-aarch64-unknown-linux-musl.tar.gz`. They are static, so any distribution runs them.
     The job fails if the binary names a dynamic loader.
   - `agent-hardware-v<version>-x86_64-pc-windows-msvc.zip` and `-aarch64-pc-windows-msvc.zip`.
     Each holds the CLI and its camera DLLs. Each is built on a runner with its own CPU.
   - `AgentHardware-v<version>-universal-apple-darwin.zip`, for Apple silicon and Intel
     (`build-app.sh --universal`). It is Developer ID signed, notarized and stapled.

   Each archive gets a build provenance attestation, and an SBOM: a CycloneDX list of the crates
   it is built from, for its target (`cargo cyclonedx`), attested to the archive and published
   beside it as `<archive>.cdx.json`. Then the job publishes the npm package
   `agent-hardware`. The package has all the archives unpacked under `vendor/`
   (`scripts/npm-assemble.sh`). Before it publishes, the job checks that the app's signature
   survives `npm pack`. Last, it publishes the GitHub Release. The release carries
   `checksums.txt`, with a provenance attestation of its own, and that version's CHANGELOG.md
   section as its notes.
5. **The Homebrew tap follows.** The `homebrew` job writes `Casks/agent-hardware.rb` in
   [gkurt/homebrew-tap](https://github.com/gkurt/homebrew-tap) from the release's
   `checksums.txt` (`scripts/homebrew-cask.ts`) and pushes it. It skips pre-releases. The tap's
   own workflow then installs the cask on Linux (x86_64 and arm64) and macOS.

Never edit the version by hand. The entries are the bump.

A tag pushed by hand (`git tag v0.2.0 && git push origin v0.2.0`) also runs `release.yml`, as
long as the version agrees.

A run that failed part way can be run again. A version already on npm is not published
twice, and neither is a release that already exists.

## The npm package

`npm/` is the package. `bin/agent-hardware` is a Node launcher. It runs the host platform's
build from `vendor/`, and `lib/platform.js` maps platforms to builds. Where install scripts
run, `scripts/postinstall.js` replaces the launcher with a symbolic link to the native
executable. On macOS the link points into `AgentHardware.app`. The executable needs the
bundle around it for its entitlements. The package's version moves with the app's
(`scripts/tegami.mts`).

Some OSes and CPUs have no build. There the install still succeeds, so projects that list
agent-hardware install everywhere. The launcher then says why it can't run.

The package is published with npm trusted publishing. It needs no token. It uses
`release.yml`'s OIDC identity, from its `release` environment. The package's owner sets this
up once, with their one-time code. If `npm trust list` shows an older entry without the
environment, remove it with `npm trust revoke agent-hardware --id=<its id>`:

```bash
npm trust github agent-hardware --file release.yml --repo gkurt/agent-hardware --environment release --allow-publish --allow-stage-publish
npm trust list agent-hardware
```

## The Homebrew tap

`gkurt/homebrew-tap` has one cask, `agent-hardware`, for macOS and Linux. A cask, not a
formula: on macOS the CLI must stay inside the notarized app, which a cask installs as it is,
and one name for both OSes keeps `brew install gkurt/tap/agent-hardware` unambiguous. Don't
edit the cask in the tap; change `scripts/homebrew-cask.ts`, and `bun test scripts` checks it.

The job pushes with a deploy key, which can write to the tap and nothing else. Without the
`HOMEBREW_TAP_DEPLOY_KEY` secret, the job warns and leaves the tap alone. The owner sets the key
up once:

```bash
ssh-keygen -t ed25519 -N '' -C 'agent-hardware release' -f tap-key
gh repo deploy-key add tap-key.pub --repo gkurt/homebrew-tap --allow-write --title 'agent-hardware release'
gh secret set HOMEBREW_TAP_DEPLOY_KEY --repo gkurt/agent-hardware < tap-key
rm tap-key tap-key.pub
```

To write the cask for a release by hand, for example after a failed job:

```bash
gh release download v<version> -p checksums.txt
bun scripts/homebrew-cask.ts v<version> checksums.txt > <tap checkout>/Casks/agent-hardware.rb
```

## Hardening the workflows

- **Every action is pinned to a commit SHA**, with its release in a comment, so a moved tag
  can't change what runs. Bump a pin by hand: the new release's commit SHA, and its release
  in the comment. `dtolnay/rust-toolchain` is pinned to its `stable` branch's commit. A new
  action gets pinned the same way.
- **Dependencies are audited.** CI's audit job runs `cargo deny --all-features check`, which
  reads `deny.toml`: RustSec advisories and yanked crates, licences, and crates.io as the only
  source. It also runs `bun run audit-deps`, `bun audit` with the advisories it may ignore.
  CONTRIBUTING.md says when an advisory may be ignored.
- **Dependabot opens security updates only** (`.github/dependabot.yml`): no routine bumps, and
  one PR an ecosystem for the updates that fix vulnerabilities. It needs Dependabot alerts and
  security updates on in the repository's settings (Settings, Code security).
- **Workflows are read-only by default.** Each sets `permissions: contents: read` (or none)
  at the top, and a job that needs more, such as signing attestations or pushing a tag, asks
  for it.
- **Publishing waits for approval.** `release.yml`'s npm job runs in the `release`
  environment. Give that environment required reviewers in the repository's settings
  (Settings, Environments, `release`), and limit it to `v*` tags. Then nothing reaches npm or
  GitHub Releases until a reviewer approves the run: the release job needs the npm job.

## Signing and notarizing

The macOS app is signed and notarized only in `release.yml`, never on ordinary pushes. It
needs these repository secrets. A release fails without them.

| Secret | What |
| --- | --- |
| `MACOS_PROFILE_APP` | the app's Developer ID provisioning profile, base64 |
| `MACOS_PROFILE_CAMERA` | the camera extension's Developer ID provisioning profile, base64 |
| `MACOS_PROFILE_TUNNEL` | the network extension's Developer ID provisioning profile, base64, for the app's id + `.tunnel` with Network Extensions. It is optional: without it, the app has no network extension, and `status` says why `tunnel` is unavailable. The app's profile must grant Network Extensions too. |
| `MACOS_DEVID_P12` | the Developer ID Application certificate with its private key (.p12), base64 |
| `MACOS_DEVID_P12_PASSWORD` | the .p12's password. It is optional, for a .p12 exported without one. |
| `MACOS_NOTARY_KEY` | an App Store Connect API key (.p8), as is |
| `MACOS_NOTARY_KEY_ID`, `MACOS_NOTARY_ISSUER` | its key ID, and the team's issuer ID |

The job imports the secrets into a keychain of its own, and deletes that keychain at the
end.

The app's profile must grant HID Virtual Device as well as System Extensions. Apple grants it
for Developer ID on request, and has granted it to the app's id. The App ID must have the
"HID Virtual Device" capability ticked, not only "HID Virtual Device (development)", and the
profile must be made after that. Otherwise the app would have no HID devices, so the job fails
if the built app is not signed with it. Changing the App ID's capabilities invalidates its
profiles in the portal: regenerate each one before downloading it again.

The profiles expire. The app's Developer ID profile expires in February 2027, with the
certificate. Renew them in the developer portal, and update their secrets.

To check a build without releasing, run `build-app.sh --notarize` locally. Or run
`release.yml` by hand on a tag.

## Verifying a download

```bash
gh attestation verify AgentHardware-v0.4.0-universal-apple-darwin.zip --repo gkurt/agent-hardware
gh attestation verify AgentHardware-v0.4.0-universal-apple-darwin.zip --repo gkurt/agent-hardware \
  --predicate-type https://cyclonedx.org/bom   # its SBOM
gh attestation verify checksums.txt --repo gkurt/agent-hardware
sha256sum -c checksums.txt --ignore-missing
spctl --assess --type execute -vv AgentHardware.app   # accepted, source=Notarized Developer ID
```
