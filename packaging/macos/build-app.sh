#!/bin/sh
# Build AgentHardware.app: the agent-hardware CLI in an app bundle, signed.
#
#   packaging/macos/build-app.sh --identity "Apple Development: …" --profile my.provisionprofile
#   packaging/macos/build-app.sh            # ad hoc, without restricted entitlements
#
# With a signing identity and a provisioning profile that grants
# com.apple.developer.hid.virtual.device, the app is signed with that entitlement, so
# `AgentHardware.app/Contents/MacOS/agent-hardware status` shows `iohid` available. The bundle
# id and team come from the profile. Without them (ad hoc), the bundle is built and signed
# without the entitlement: macOS kills a process that claims a restricted entitlement no
# profile grants, so an ad hoc build must not claim it.
#
# Options: --identity NAME, --profile FILE, --out DIR (default target/macos), --no-build
# (package the existing target/release/agent-hardware).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
identity=-
profile=
out="$root/target/macos"
build=1
while [ $# -gt 0 ]; do
  case "$1" in
    --identity) identity=$2; shift 2 ;;
    --profile) profile=$2; shift 2 ;;
    --out) out=$2; shift 2 ;;
    --no-build) build=; shift ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
if [ "$identity" != - ] && [ -z "$profile" ]; then
  echo "--identity needs --profile: the entitlement is granted only through a provisioning profile" >&2
  exit 2
fi

version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)
[ -n "$version" ] || version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/crates/agent-hardware/Cargo.toml" | head -1)
if [ -n "$build" ]; then
  (cd "$root" && cargo build --release -p agent-hardware)
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
bundle_id=dev.agent-hardware.cli
if [ -n "$profile" ]; then
  # The profile's plist, to read the app id it is for ("TEAMID.bundle.id") and check it
  # grants the entitlement.
  security cms -D -i "$profile" > "$work/profile.plist"
  app_id=$(/usr/libexec/PlistBuddy -c 'Print :Entitlements:application-identifier' "$work/profile.plist")
  team=$(/usr/libexec/PlistBuddy -c 'Print :TeamIdentifier:0' "$work/profile.plist")
  bundle_id=${app_id#"$team."}
  if ! /usr/libexec/PlistBuddy -c 'Print :Entitlements:com.apple.developer.hid.virtual.device' "$work/profile.plist" >/dev/null 2>&1; then
    echo "$profile does not grant com.apple.developer.hid.virtual.device" >&2
    exit 1
  fi
fi

app="$out/AgentHardware.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
sed -e "s/__BUNDLE_ID__/$bundle_id/" -e "s/__VERSION__/$version/" "$here/Info.plist" > "$app/Contents/Info.plist"
cp "$root/target/release/agent-hardware" "$app/Contents/MacOS/agent-hardware"

if [ -n "$profile" ]; then
  cp "$profile" "$app/Contents/embedded.provisionprofile"
  cat > "$work/entitlements.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>com.apple.application-identifier</key>
  <string>$app_id</string>
  <key>com.apple.developer.team-identifier</key>
  <string>$team</string>
  <key>com.apple.developer.hid.virtual.device</key>
  <true/>
</dict>
</plist>
PLIST
  codesign --force --options runtime --timestamp --entitlements "$work/entitlements.plist" --sign "$identity" "$app"
else
  codesign --force --sign - "$app"
fi
codesign --verify --strict "$app"
echo "$app"
