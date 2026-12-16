#!/bin/sh
# Build AgentHardware.app: the agent-hardware CLI in an app bundle, with the camera extension
# (drivers/macos-camera), the network extension (drivers/macos-network) and the Ethernet driver
# (drivers/macos-ethernet) in Contents/Library/SystemExtensions, signed.
#
#   packaging/macos/build-app.sh --identity "Developer ID Application: …" --profile app.provisionprofile \
#     [--tunnel-profile tunnel.provisionprofile] [--ethernet-profile ethernet.provisionprofile]
#   packaging/macos/build-app.sh            # ad hoc, without restricted entitlements
#
# macOS grants what agent-hardware needs only to an app signed with a provisioning profile that
# lists it, and finds the profile in the bundle (Contents/embedded.provisionprofile):
#
#   com.apple.developer.system-extension.install     activating the extensions (`--via cmio`, `--via tunnel`,
#                                                    `--via dext`), and opening the Ethernet driver, which opens
#                                                    only for an app that claims it
#   com.apple.developer.hid.virtual.device           virtual HID devices (`--via iohid`)
#   com.apple.developer.usb.host-controller-interface
#                                                    a USB host controller of its own (`--via usb`)
#   com.apple.developer.networking.networkextension  starting the packet tunnel (`--via tunnel`)
#
# The app is signed with each the profile grants (one is enough); the bundle id and team come
# from the profile, and the extensions' ids are the app's + ".camera", + ".tunnel" and
# + ".ethernet". The network extension claims Network Extensions itself, so it needs a profile
# of its own, for its id (--tunnel-profile); without one, or without Network Extensions in the
# app's profile, the app is built without it, and `status` says why `tunnel` is unavailable.
# The Ethernet driver likewise needs its own (--ethernet-profile), granting DriverKit,
# DriverKit Family Networking and DriverKit Allow Any UserClient, which Apple grants to
# development profiles only (without the last, the kernel lets an app open the driver only
# with com.apple.developer.driverkit.userclient-access naming it, which Apple grants on
# request); the app's must grant System Extensions. It needs Xcode's DriverKit SDK to build
# (drivers/macos-ethernet/build.sh). Run the app's
# `sudo .../AgentHardware.app/Contents/MacOS/agent-hardware setup`: it copies the app to
# /Applications (macOS activates system extensions only from there) and activates from that copy.
#
# Ad hoc (no identity), the bundle is built and signed without them: macOS kills a process
# that claims a restricted entitlement no profile grants. Such an app shows the layout, and
# `status` says why iohid and cmio are unavailable.
#
# Options: --identity NAME, --profile FILE, --extension-profile FILE (the camera extension's own
# profile, where the team requires one), --tunnel-profile FILE (the network extension's own
# profile, which it always needs), --ethernet-profile FILE (the Ethernet driver's own profile,
# which it always needs), --out DIR (default target/macos), --no-build
# (package the existing target/release/agent-hardware), --notarize KEYCHAIN_PROFILE,
# --universal (the CLI for Apple silicon and Intel Macs, from target/<triple>/release, both
# triples' rustup targets installed; the drivers build.rs and this script compile are already
# universal).
#
# To hand the app to other Macs: a Developer ID Application identity, Developer ID profiles
# (a development profile lists the Macs it runs on), and --notarize with a notarytool
# credential stored in the keychain (`xcrun notarytool store-credentials NAME`). The app is
# submitted to Apple's notary service, its ticket stapled (so Gatekeeper accepts it offline),
# Gatekeeper's verdict checked, and AgentHardware-VERSION.zip written beside it. Notarized,
# the camera extension inside is covered by the app's ticket. HID Virtual Device is a
# development capability unless Apple grants it, so a Developer ID profile usually grants
# only System Extensions: such a build has cameras, and `status` says why iohid is not there.
# USB Host Controller Interface is granted only on request (Feedback Assistant, macOS > USB);
# without it `status` says why usb is not there.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
identity=-
profile=
ext_profile=
tunnel_profile=
ethernet_profile=
notary=
out="$root/target/macos"
build=1
universal=
while [ $# -gt 0 ]; do
  case "$1" in
    --identity) identity=$2; shift 2 ;;
    --profile) profile=$2; shift 2 ;;
    --extension-profile) ext_profile=$2; shift 2 ;;
    --tunnel-profile) tunnel_profile=$2; shift 2 ;;
    --ethernet-profile) ethernet_profile=$2; shift 2 ;;
    --out) out=$2; shift 2 ;;
    --no-build) build=; shift ;;
    --notarize) notary=$2; shift 2 ;;
    --universal) universal=1; shift ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
if [ "$identity" != - ] && [ -z "$profile" ]; then
  echo "--identity needs --profile: the entitlements are granted only through a provisioning profile" >&2
  exit 2
fi
if [ -n "$notary" ] && [ "$identity" = - ]; then
  echo "--notarize needs --identity (a Developer ID Application identity): Apple notarizes only signed code" >&2
  exit 2
fi

version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)
# sysextd keeps an active extension of the same version, so each build is a newer one.
stamp=$(date +%Y%m%d%H%M%S)
triples="aarch64-apple-darwin x86_64-apple-darwin"
if [ -n "$build" ] && [ -n "$universal" ]; then
  for triple in $triples; do
    (cd "$root" && cargo build --release -p agent-hardware --target "$triple")
  done
elif [ -n "$build" ]; then
  (cd "$root" && cargo build --release -p agent-hardware)
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# The packet tunnel value of com.apple.developer.networking.networkextension that the profile
# plist $1 grants, the system extension's first; nothing when it grants neither.
tunnel_grant() {
  list=$(/usr/libexec/PlistBuddy -c 'Print :Entitlements:com.apple.developer.networking.networkextension' "$1" 2>/dev/null || true)
  for v in packet-tunnel-provider-systemextension packet-tunnel-provider; do
    if printf '%s\n' "$list" | grep -qx "[[:space:]]*$v"; then
      echo "$v"
      return
    fi
  done
}
bundle_id=dev.agent-hardware.cli
team=
grants=
# What the app's profile grants of Network Extensions, for a packet tunnel in a system
# extension: packet-tunnel-provider-systemextension (Developer ID) or packet-tunnel-provider
# (development).
ne=
if [ -n "$profile" ]; then
  # The profile's plist: the app id it is for ("TEAMID.bundle.id") and what it grants.
  security cms -D -i "$profile" > "$work/profile.plist"
  # macOS profiles name it com.apple.application-identifier; iOS ones application-identifier.
  app_id=$(/usr/libexec/PlistBuddy -c 'Print :Entitlements:com.apple.application-identifier' "$work/profile.plist" 2>/dev/null ||
    /usr/libexec/PlistBuddy -c 'Print :Entitlements:application-identifier' "$work/profile.plist")
  team=$(/usr/libexec/PlistBuddy -c 'Print :TeamIdentifier:0' "$work/profile.plist")
  bundle_id=${app_id#"$team."}
  for e in com.apple.developer.system-extension.install com.apple.developer.hid.virtual.device com.apple.developer.usb.host-controller-interface; do
    if /usr/libexec/PlistBuddy -c "Print :Entitlements:$e" "$work/profile.plist" >/dev/null 2>&1; then
      grants="$grants $e"
    fi
  done
  if [ -z "$grants" ]; then
    echo "$profile grants none of com.apple.developer.system-extension.install, com.apple.developer.hid.virtual.device and com.apple.developer.usb.host-controller-interface" >&2
    exit 1
  fi
  ne=$(tunnel_grant "$work/profile.plist")
fi
ext_id="$bundle_id.camera"
# CoreMediaIO validates a camera extension's Mach service name as one of its app groups' names
# followed by more: macOS refuses the activation otherwise ("extension category returned
# error", OSSystemExtensionErrorDomain 9). The group is the team-prefixed app id, a form macOS
# accepts without registering it in the portal.
mach_service=$ext_id
group=
if [ -n "$team" ]; then
  group="$team.$bundle_id"
  mach_service="$group.camera"
fi

app="$out/AgentHardware.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
sed -e "s/__BUNDLE_ID__/$bundle_id/" -e "s/__VERSION__/$version/" "$here/Info.plist" > "$app/Contents/Info.plist"
# The icon Finder, System Settings and macOS's prompts show for the app (CFBundleIconFile).
mkdir -p "$app/Contents/Resources"
cp "$root/packaging/icons/AgentHardware.icns" "$app/Contents/Resources/AgentHardware.icns"
if [ -n "$universal" ]; then
  # One Mach-O with both slices; macOS runs the one for its CPU.
  lipo -create -output "$app/Contents/MacOS/agent-hardware" \
    "$root/target/aarch64-apple-darwin/release/agent-hardware" "$root/target/x86_64-apple-darwin/release/agent-hardware"
  lipo "$app/Contents/MacOS/agent-hardware" -verify_arch arm64 x86_64
else
  cp "$root/target/release/agent-hardware" "$app/Contents/MacOS/agent-hardware"
fi

# The camera extension, compiled as build.rs compiles it. A system extension's bundle is named
# after its id.
ext="$app/Contents/Library/SystemExtensions/$ext_id.systemextension"
camera="$root/drivers/macos-camera"
mkdir -p "$ext/Contents/MacOS"
xcrun --sdk macosx clang -isysroot "$(xcrun --sdk macosx --show-sdk-path)" -arch arm64 -arch x86_64 -mmacosx-version-min=12.3 -O2 \
  -Wall -Wextra -Werror -Wno-unused-parameter -fvisibility=hidden -fobjc-arc \
  -framework Foundation -framework CoreMediaIO -framework CoreMedia -framework CoreVideo \
  "$camera/AgentHardwareCamera.m" -o "$ext/Contents/MacOS/AgentHardwareCamera"
sed -e "s/__EXTENSION_ID__/$ext_id/" -e "s/__MACH_SERVICE__/$mach_service/" -e "s/__VERSION__/$stamp/" -e "s/__SHORT_VERSION__/$version/" \
  "$camera/Info.plist" > "$ext/Contents/Info.plist"

# The network extension, likewise; signed, only with what its own profile grants. Its Mach
# service name, as a camera extension's, starts with its app group.
tunnel_id="$bundle_id.tunnel"
tunnel_ext=
if [ -z "$profile" ] || { [ -n "$ne" ] && [ -n "$tunnel_profile" ]; }; then
  tunnel_ext="$app/Contents/Library/SystemExtensions/$tunnel_id.systemextension"
elif [ -z "$ne" ]; then
  echo "note: $profile grants no packet tunnel (com.apple.developer.networking.networkextension): the app is built without the network extension" >&2
else
  echo "note: no --tunnel-profile: the app is built without the network extension, which needs a profile of its own for $tunnel_id" >&2
fi
if [ -n "$tunnel_ext" ]; then
  network="$root/drivers/macos-network"
  mkdir -p "$tunnel_ext/Contents/MacOS"
  xcrun --sdk macosx clang -isysroot "$(xcrun --sdk macosx --show-sdk-path)" -arch arm64 -arch x86_64 -mmacosx-version-min=11.0 -O2 \
    -Wall -Wextra -Werror -Wno-unused-parameter -fvisibility=hidden -fobjc-arc \
    -framework Foundation -framework NetworkExtension \
    "$network/AgentHardwareTunnel.m" -o "$tunnel_ext/Contents/MacOS/AgentHardwareTunnel"
  tunnel_service=$tunnel_id
  [ -z "$group" ] || tunnel_service="$group.tunnel"
  sed -e "s/__EXTENSION_ID__/$tunnel_id/" -e "s/__MACH_SERVICE__/$tunnel_service/" -e "s/__VERSION__/$stamp/" -e "s/__SHORT_VERSION__/$version/" \
    "$network/Info.plist" > "$tunnel_ext/Contents/Info.plist"
fi

# The Ethernet driver, built by its own script, as build.rs builds it; signed with what its own
# profile grants.
ethernet_id="$bundle_id.ethernet"
ethernet_ext=
if ! xcrun --sdk driverkit --show-sdk-path >/dev/null 2>&1; then
  echo "note: no DriverKit SDK (it comes with Xcode): the app is built without the Ethernet driver" >&2
elif [ -z "$profile" ] || { [ -n "$ethernet_profile" ] && printf '%s\n' $grants | grep -qx com.apple.developer.system-extension.install; }; then
  ethernet_ext="$app/Contents/Library/SystemExtensions/$ethernet_id.dext"
elif [ -n "$ethernet_profile" ]; then
  echo "note: $profile grants no com.apple.developer.system-extension.install: the app is built without the Ethernet driver, which macOS activates only for an app that has it" >&2
else
  echo "note: no --ethernet-profile: the app is built without the Ethernet driver, which needs a profile of its own for $ethernet_id" >&2
fi
if [ -n "$ethernet_ext" ]; then
  ethernet="$root/drivers/macos-ethernet"
  "$ethernet/build.sh" "$app/Contents/Library/SystemExtensions" "$ethernet_id" >/dev/null
  # A driver's CFBundleVersion must be a kext version (kernelmanagerd refuses the activation
  # otherwise): at most 9999.99.99, then a stage and a build of at most 255. So the build's
  # time as YYMM.D.H, development stage, and the quarter-minute of the hour as the build:
  # newer on each build, as for the other extensions.
  minute=$(date +%M)
  second=$(date +%S)
  driver_stamp="$(date +%y%m).$(date +%-d).$(date +%-H)d$(( ${minute#0} * 4 + ${second#0} / 15 ))"
  sed -i '' -e "s/__VERSION__/$driver_stamp/" -e "s/__SHORT_VERSION__/$version/" "$ethernet_ext/Info.plist"
fi

if [ -n "$profile" ]; then
  # Inside out: the extension is sealed before the app that contains it.
  cp "$camera/AgentHardwareCamera.entitlements" "$work/ext-entitlements.plist"
  ext_entitlements="$work/ext-entitlements.plist"
  /usr/libexec/PlistBuddy -c "Add :com.apple.security.application-groups array" -c "Add :com.apple.security.application-groups:0 string $group" "$ext_entitlements"
  if [ -n "$ext_profile" ]; then
    # The extension's own profile is matched against the identifiers its signature claims, so
    # they join the sandbox entitlement it always has.
    security cms -D -i "$ext_profile" > "$work/ext-profile.plist"
    ext_app_id=$(/usr/libexec/PlistBuddy -c 'Print :Entitlements:com.apple.application-identifier' "$work/ext-profile.plist" 2>/dev/null ||
      /usr/libexec/PlistBuddy -c 'Print :Entitlements:application-identifier' "$work/ext-profile.plist")
    [ "$ext_app_id" = "$team.$ext_id" ] || { echo "the extension profile is for $ext_app_id, not $team.$ext_id" >&2; exit 1; }
    cp "$ext_profile" "$ext/Contents/embedded.provisionprofile"
    /usr/libexec/PlistBuddy -c "Add :com.apple.application-identifier string $ext_app_id" "$ext_entitlements"
    /usr/libexec/PlistBuddy -c "Add :com.apple.developer.team-identifier string $team" "$ext_entitlements"
  fi
  codesign --force --options runtime --timestamp --entitlements "$ext_entitlements" --sign "$identity" "$ext"
  if [ -n "$tunnel_ext" ]; then
    security cms -D -i "$tunnel_profile" > "$work/tunnel-profile.plist"
    tunnel_app_id=$(/usr/libexec/PlistBuddy -c 'Print :Entitlements:com.apple.application-identifier' "$work/tunnel-profile.plist" 2>/dev/null ||
      /usr/libexec/PlistBuddy -c 'Print :Entitlements:application-identifier' "$work/tunnel-profile.plist")
    [ "$tunnel_app_id" = "$team.$tunnel_id" ] || { echo "the tunnel profile is for $tunnel_app_id, not $team.$tunnel_id" >&2; exit 1; }
    tunnel_ne=$(tunnel_grant "$work/tunnel-profile.plist")
    [ -n "$tunnel_ne" ] || { echo "$tunnel_profile grants no packet tunnel (com.apple.developer.networking.networkextension)" >&2; exit 1; }
    cp "$tunnel_profile" "$tunnel_ext/Contents/embedded.provisionprofile"
    cp "$network/AgentHardwareTunnel.entitlements" "$work/tunnel-entitlements.plist"
    tunnel_entitlements="$work/tunnel-entitlements.plist"
    /usr/libexec/PlistBuddy \
      -c "Add :com.apple.security.application-groups array" -c "Add :com.apple.security.application-groups:0 string $group" \
      -c "Add :com.apple.developer.networking.networkextension array" -c "Add :com.apple.developer.networking.networkextension:0 string $tunnel_ne" \
      -c "Add :com.apple.application-identifier string $tunnel_app_id" -c "Add :com.apple.developer.team-identifier string $team" \
      "$tunnel_entitlements"
    codesign --force --options runtime --timestamp --entitlements "$tunnel_entitlements" --sign "$identity" "$tunnel_ext"
  fi
  if [ -n "$ethernet_ext" ]; then
    security cms -D -i "$ethernet_profile" > "$work/ethernet-profile.plist"
    ethernet_app_id=$(/usr/libexec/PlistBuddy -c 'Print :Entitlements:com.apple.application-identifier' "$work/ethernet-profile.plist" 2>/dev/null ||
      /usr/libexec/PlistBuddy -c 'Print :Entitlements:application-identifier' "$work/ethernet-profile.plist")
    [ "$ethernet_app_id" = "$team.$ethernet_id" ] || { echo "the Ethernet profile is for $ethernet_app_id, not $team.$ethernet_id" >&2; exit 1; }
    for e in com.apple.developer.driverkit com.apple.developer.driverkit.family.networking com.apple.developer.driverkit.allow-any-userclient-access; do
      /usr/libexec/PlistBuddy -c "Print :Entitlements:$e" "$work/ethernet-profile.plist" >/dev/null 2>&1 || { echo "$ethernet_profile grants no $e" >&2; exit 1; }
    done
    cp "$ethernet_profile" "$ethernet_ext/embedded.provisionprofile"
    cp "$ethernet/AgentHardwareEthernet.entitlements" "$work/ethernet-entitlements.plist"
    /usr/libexec/PlistBuddy -c "Add :com.apple.application-identifier string $ethernet_app_id" -c "Add :com.apple.developer.team-identifier string $team" \
      "$work/ethernet-entitlements.plist"
    codesign --force --options runtime --timestamp --entitlements "$work/ethernet-entitlements.plist" --sign "$identity" "$ethernet_ext"
  fi
  cp "$profile" "$app/Contents/embedded.provisionprofile"
  {
    echo '<?xml version="1.0" encoding="UTF-8"?>'
    echo '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">'
    echo '<plist version="1.0"><dict>'
    echo "  <key>com.apple.application-identifier</key><string>$app_id</string>"
    echo "  <key>com.apple.developer.team-identifier</key><string>$team</string>"
    for e in $grants; do
      echo "  <key>$e</key><true/>"
    done
    # NETunnelProviderManager needs it in the app that starts the tunnel too.
    if [ -n "$tunnel_ext" ]; then
      echo "  <key>com.apple.developer.networking.networkextension</key><array><string>$ne</string></array>"
    fi
    echo '</dict></plist>'
  } > "$work/entitlements.plist"
  codesign --force --options runtime --timestamp --entitlements "$work/entitlements.plist" --sign "$identity" "$app"
else
  codesign --force --entitlements "$camera/AgentHardwareCamera.entitlements" --sign - "$ext"
  if [ -n "$tunnel_ext" ]; then
    codesign --force --entitlements "$network/AgentHardwareTunnel.entitlements" --sign - "$tunnel_ext"
  fi
  # Without its DriverKit entitlements, which only a profile grants: macOS never runs it.
  if [ -n "$ethernet_ext" ]; then
    codesign --force --sign - "$ethernet_ext"
  fi
  codesign --force --sign - "$app"
fi
codesign --verify --strict --deep "$app"

if [ -n "$notary" ]; then
  # notarytool takes a zip, dmg or pkg; the ticket it issues is stapled to the app itself.
  ditto -c -k --keepParent "$app" "$work/submit.zip"
  xcrun notarytool submit "$work/submit.zip" --keychain-profile "$notary" --wait --output-format json > "$work/notary.json"
  status=$(/usr/bin/plutil -extract status raw "$work/notary.json" 2>/dev/null || echo unknown)
  if [ "$status" != Accepted ]; then
    id=$(/usr/bin/plutil -extract id raw "$work/notary.json" 2>/dev/null || echo)
    echo "notarization: $status" >&2
    [ -z "$id" ] || xcrun notarytool log "$id" --keychain-profile "$notary" >&2
    exit 1
  fi
  xcrun stapler staple -q "$app"
  xcrun stapler validate -q "$app"
  # What Gatekeeper decides for a downloaded copy: "accepted, source=Notarized Developer ID".
  spctl --assess --type execute --verbose=2 "$app" >&2
  zip="$out/AgentHardware-$version.zip"
  rm -f "$zip"
  ditto -c -k --keepParent "$app" "$zip"
  echo "$zip" >&2
fi
echo "$app"
