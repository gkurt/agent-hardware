#!/usr/bin/env bash
# Fill npm/ with a release's builds: npm-assemble.sh <directory of release assets> <tag>.
#
# Each archive is unpacked into npm/vendor/<dir>/, the layout npm/lib/platform.js expects.
# Runs on macOS: ditto unpacks the app as it was signed, and codesign checks it.
set -euo pipefail

assets=$1
tag=$2
root=$(cd "$(dirname "$0")/.." && pwd)
vendor="$root/npm/vendor"
rm -rf "$vendor" "$root/npm/skills"

for pair in linux-x64:x86_64-unknown-linux-musl linux-arm64:aarch64-unknown-linux-musl; do
  dir="$vendor/${pair%%:*}"
  mkdir -p "$dir"
  tar -xzf "$assets/agent-hardware-$tag-${pair#*:}.tar.gz" -C "$dir" ./agent-hardware
done

for pair in win32-x64:x86_64-pc-windows-msvc win32-arm64:aarch64-pc-windows-msvc; do
  dir="$vendor/${pair%%:*}"
  mkdir -p "$dir"
  unzip -q "$assets/agent-hardware-$tag-${pair#*:}.zip" agent-hardware.exe '*.dll' -d "$dir"
done

# One universal app for both Mac CPUs.
mkdir -p "$vendor/darwin"
ditto -x -k "$assets/AgentHardware-$tag-universal-apple-darwin.zip" "$vendor/darwin"
codesign --verify --deep --strict "$vendor/darwin/AgentHardware.app"

cp "$root/README.md" "$root/LICENSE" "$root/npm/"
cp -R "$root/skills" "$root/npm/skills"
find "$vendor" -type f -maxdepth 2 | sort
