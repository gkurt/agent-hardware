// scripts/tegami.mts — Tegami versioning + changelog config.
//
// Run via the `tegami` package script (`bun run tegami …`).
//
// agent-hardware ships an app (the CLI, its camera DLLs, AgentHardware.app), which Tegami can't
// build, so it publishes nothing itself. Its job is narrow: track changelog entries
// under `.tegami/`, bump the version, write CHANGELOG.md and open the release PR. The root
// package.json is "the app" (private, so Tegami's npm provider never publishes it), and its
// version is carried into Cargo.toml and Cargo.lock, so `agent-hardware --version` says it, and
// into npm/package.json, the package release.yml publishes to npm with the binaries in it.
//
// The flow (docs/RELEASING.md):
//
//   1. Write `.tegami/*.md` for the change.
//   2. `tegami ci` on main (version.yml) opens a `chore: release v<version>` PR.
//   3. Merging it lands the new version on main; version.yml pushes the `v<version>` tag
//      and dispatches release.yml.
//   4. release.yml builds the binaries and the notarized AgentHardware.app, publishes the npm
//      package with them, then the GitHub Release with the changelog section. Hence
//      `release: false` below.

import { spawnSync } from 'node:child_process';
import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { tegami } from 'tegami';
import type { TegamiPlugin } from 'tegami';
import { runCli } from 'tegami/cli';
import { github } from 'tegami/plugins/github';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');

/** The `version` of `[workspace.package]` in Cargo.toml, which every crate inherits. */
export function setCargoVersion(manifest: string, version: string): string {
  const section = /^\[workspace\.package\]\n(?:(?!\[)[^\n]*\n)*?version = "[^"]*"/m;
  if (!section.test(manifest)) throw new Error('Cargo.toml has no `version` in [workspace.package]');
  return manifest.replace(section, (found) => found.replace(/version = "[^"]*"$/, `version = "${version}"`));
}

/** The versions Cargo.lock records for the workspace's own crates (`agent-hardware*`). */
export function setLockVersions(lock: string, version: string): string {
  return lock.replace(/(\[\[package\]\]\nname = "agent-hardware[a-z-]*"\nversion = )"[^"]*"/g, `$1"${version}"`);
}

/** The top-level `version` of a package.json, leaving the rest of the file as it was. */
export function setPackageVersion(manifest: string, version: string): string {
  const field = /^(  "version": )"[^"]*"/m;
  if (!field.test(manifest)) throw new Error('the package.json has no top-level version');
  return manifest.replace(field, `$1"${version}"`);
}

/**
 * Carry the bumped version into Cargo.toml, Cargo.lock and npm/package.json.
 *
 * `applyCliDraft` is the hook that runs after the bumped package.json is on disk (`applyDraft`
 * fires before the write). `enforce: 'pre'` puts it ahead of the GitHub plugin, whose own
 * `applyCliDraft` runs `git add -A`, which sweeps them into the release commit.
 */
function syncVersion(): TegamiPlugin {
  return {
    name: 'agent-hardware:sync-version',
    enforce: 'pre',
    applyCliDraft() {
      const manifest: unknown = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'));
      const version = typeof manifest === 'object' && manifest !== null && 'version' in manifest ? manifest.version : undefined;
      if (typeof version !== 'string') throw new Error('package.json has no version');
      for (const [file, set] of [
        ['Cargo.toml', setCargoVersion],
        ['Cargo.lock', setLockVersions],
        ['npm/package.json', setPackageVersion],
      ] as const) {
        const path = join(root, file);
        writeFileSync(path, set(readFileSync(path, 'utf8'), version));
      }
    },
  };
}

/** What this clone's `.git/config` said before Tegami touched it. */
const identityBefore = {
  'user.name': localGitConfig('user.name'),
  'user.email': localGitConfig('user.email'),
};

function localGitConfig(key: string): string | undefined {
  const result = spawnSync('git', ['config', '--local', '--get', key], { cwd: root, encoding: 'utf8' });
  return result.status === 0 ? result.stdout.trim() : undefined;
}

/**
 * Put the git identity back outside GitHub Actions.
 *
 * Tegami's git plugin (part of `github()`) sets `user.name`/`user.email` to
 * github-actions[bot] in this clone's `.git/config` whenever `CI` is set, which plenty of
 * things besides GitHub Actions set, and the next commit made here would be the bot's.
 */
function keepGitIdentity(): TegamiPlugin {
  return {
    name: 'agent-hardware:keep-git-identity',
    enforce: 'post',
    initCli() {
      if (process.env.GITHUB_ACTIONS === 'true') return;
      for (const [key, before] of Object.entries(identityBefore)) {
        const args = before === undefined ? ['config', '--unset', key] : ['config', key, before];
        spawnSync('git', args, { cwd: root });
      }
    },
  };
}

const paper = tegami({
  plugins: [
    syncVersion(),
    keepGitIdentity(),
    github({
      repo: 'gkurt/agent-hardware',
      versionPr: {
        base: 'main',
        // The release version in the PR title ("chore: release v0.2.0") rather than Tegami's
        // flat "Version Packages", so the merge commit on main says which release it was.
        // `create` runs after the draft is applied, so the graph already holds the bumped
        // version: calling `bumpVersion` here would bump a second time.
        create() {
          const version = this.graph.get('npm:agent-hardware')?.version;
          return { title: version === undefined ? 'chore: release' : `chore: release v${version}` };
        },
      },
      // release.yml creates the release for a tag: it is the only workflow with the binaries.
      release: false,
    }),
  ],
});

if (import.meta.main) await runCli(paper);
