# Releasing

agent-hardware ships binaries: the CLI for Linux and Windows (with its camera DLLs), and
`AgentHardware.app` for macOS. They go out as the npm package `agent-hardware` and as GitHub
Release archives, as agent-desktop's do. Versions and changelogs come from
[Tegami](https://tegami.fuma-nama.dev); the binaries come from CI.

## The flow

1. **Every change that ships gets a changelog entry**, `.tegami/<slug>.md`, in the same PR:

   ```md
   ---
   packages:
     agent-hardware: minor
   ---

   ### Cameras on macOS
   ```

   `bun run tegami` writes one interactively. The heading is the entry; a sentence under it
   is optional. `patch`, `minor` or `major` is the bump.
2. **`version.yml` keeps a release PR open.** On every push to main with pending entries,
   `tegami ci` opens (or updates) `chore: release v<version>`. It bumps `package.json`,
   `npm/package.json`, `Cargo.toml` and `Cargo.lock` to the one new version and writes `CHANGELOG.md`.
3. **Merging the release PR releases.** `version.yml` sees the push change the version, pushes
   `v<version>`, and starts `release.yml` on it.
4. **`release.yml` builds and publishes.** It checks that the tag, `package.json`,
   `npm/package.json` and `Cargo.toml` agree, then builds, named by Rust target:
   - `agent-hardware-v<version>-x86_64-unknown-linux-gnu.tar.gz` and
     `-aarch64-unknown-linux-gnu.tar.gz`, on Ubuntu 22.04 (glibc 2.35)
   - `agent-hardware-v<version>-x86_64-pc-windows-msvc.zip` (the CLI and its camera DLLs)
   - `AgentHardware-v<version>-aarch64-apple-darwin.zip`: Developer ID signed, notarized
     and stapled

   Each gets a build provenance attestation. Then it publishes the npm package
   `agent-hardware`, with all of them unpacked under `vendor/` (`scripts/npm-assemble.sh`),
   after checking that the app's signature survives `npm pack`; then the GitHub Release, with
   `checksums.txt` and that version's CHANGELOG.md section as its notes.

Never edit the version by hand; the entries are the bump. A tag pushed by hand (`git tag
v0.2.0 && git push origin v0.2.0`) also runs `release.yml`, as long as the version agrees.
A run that failed part way can be run again: a version already on npm, or a release that
exists, is not published twice.

## The npm package

`npm/` is the package: `bin/agent-hardware` is a Node launcher that runs this platform's
build from `vendor/` (`lib/platform.js` maps them), and `scripts/postinstall.js` replaces
it with a symbolic link to the native executable where install scripts run. On macOS the
link points into `AgentHardware.app`, whose bundle the executable needs around it for its
entitlements. The package's version moves with the app's (`scripts/tegami.mts`).

Where no build runs (no build for the OS and CPU, or a Linux without glibc's loader, the
`interpreter` in `lib/platform.js`), postinstall keeps the launcher, which says why on every
call: npm hides an install script's output unless it fails, and failing would break installs of
projects that list agent-hardware. `BUILT_GLIBC` there is the build host's glibc: change it with
the Linux runner in `release.yml`.

It publishes with npm trusted publishing: no token, `release.yml`'s OIDC identity. That is
set up once, by the package's owner, with their one-time code:

```bash
npm trust github agent-hardware --file release.yml --repo gkurt/agent-hardware --allow-publish --allow-stage-publish
npm trust list agent-hardware
```

## Signing and notarizing

The macOS app is signed and notarized only in `release.yml`, never on ordinary pushes. It
needs these repository secrets, and a release fails without them:

| Secret | What |
| --- | --- |
| `MACOS_PROFILE_APP` | the app's Developer ID provisioning profile, base64 |
| `MACOS_PROFILE_CAMERA` | the camera extension's Developer ID provisioning profile, base64 |
| `MACOS_DEVID_P12` | the Developer ID Application certificate with its private key (.p12), base64 |
| `MACOS_DEVID_P12_PASSWORD` | the .p12's password; optional, for a .p12 exported without one |
| `MACOS_NOTARY_KEY` | an App Store Connect API key (.p8), as is |
| `MACOS_NOTARY_KEY_ID`, `MACOS_NOTARY_ISSUER` | its key ID and the team's issuer ID |

The job imports them into a keychain of its own and deletes it at the end. A Developer ID
profile grants System Extensions but not HID Virtual Device, which Apple grants only for
development unless asked, so the released app has cameras and not the HID devices
(`status` says so). A development build with both is `packaging/macos/build-app.sh` with
a development profile, on the Macs that profile lists.

The profiles expire (the app's Developer ID profile in February 2027, with the certificate):
renew them in the developer portal and update the two secrets.

To check a build without releasing, run `build-app.sh --notarize` locally, or `release.yml`
by hand on a tag.

## Verifying a download

```bash
gh attestation verify AgentHardware-v0.2.0-macos.zip --repo gkurt/agent-hardware
spctl --assess --type execute -vv AgentHardware.app   # accepted, source=Notarized Developer ID
```
