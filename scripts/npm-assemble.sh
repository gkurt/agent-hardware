#!/usr/bin/env bash
# Fill npm/ with a release's builds: npm-assemble.sh <directory of release assets> <tag>.
#
# Each archive is unpacked into npm/vendor/<platform>-<arch>/, the layout npm/lib/platform.js
# expects. Runs on macOS: ditto unpacks the app as it was signed, and codesign checks it.
set -euo pipefail

assets=$1
tag=$2
root=$(cd "$(dirname "$0")/.." && pwd)
vendor="$root/npm/vendor"
rm -rf "$vendor" "$root/npm/skills"

for pair in linux-x64:x86_64-unknown-linux-gnu linux-arm64:aarch64-unknown-linux-gnu; do
  dir="$vendor/${pair%%:*}"
  mkdir -p "$dir"
  tar -xzf "$assets/agent-hardware-$tag-${pair#*:}.tar.gz" -C "$dir" ./agent-hardware
done

mkdir -p "$vendor/win32-x64"
unzip -q "$assets/agent-hardware-$tag-x86_64-pc-windows-msvc.zip" agent-hardware.exe '*.dll' -d "$vendor/win32-x64"

mkdir -p "$vendor/darwin-arm64"
ditto -x -k "$assets/AgentHardware-$tag-aarch64-apple-darwin.zip" "$vendor/darwin-arm64"
codesign --verify --deep --strict "$vendor/darwin-arm64/AgentHardware.app"

cp "$root/README.md" "$root/LICENSE" "$root/npm/"
cp -R "$root/skills" "$root/npm/skills"
find "$vendor" -type f -maxdepth 2 | sort
