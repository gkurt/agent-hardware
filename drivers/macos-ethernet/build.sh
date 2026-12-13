#!/bin/sh
# Build agent-hardware's Ethernet driver (a DriverKit extension) into OUT/<id>.dext, unsigned:
#
#   drivers/macos-ethernet/build.sh OUT BUNDLE_ID [ARCH...]    # ARCH: arm64, x86_64 (default: arm64 x86_64)
#
# The bundle is flat, as a dext is: Info.plist and the executable side by side. Xcode would
# build it the same way: iig turns each class's .iig into a header and its dispatch code, and
# clang compiles those and the driver for DriverKit, one architecture at a time, joined by
# lipo. It needs Xcode's DriverKit SDK (`xcrun --sdk driverkit`); the Command Line Tools
# alone have none. packaging/macos/build-app.sh signs the result, and build.rs runs this to
# check the driver on every build.
set -eu

out=$1
id=$2
shift 2
archs=${*:-arm64 x86_64}
here=$(cd "$(dirname "$0")" && pwd)
# DriverKit 22 is macOS 13: the first with the NetworkingDriverKit calls the driver makes.
min=22.0

sdk=$(xcrun --sdk driverkit --show-sdk-path)
cxx=$(xcrun --sdk driverkit -f clang++)
frameworks="$sdk/System/DriverKit/System/Library/Frameworks"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

for class in AgentHardwareEthernetDriver AgentHardwareEthernetUserClient AgentHardwareEthernetNIC; do
    xcrun --sdk driverkit iig --def "$here/$class.iig" --header "$work/$class.h" --impl "$work/$class.iig.cpp" \
        --deployment-target "$min" -- -isysroot "$sdk" -x c++ -std=gnu++20 -D__IIG=1 -iframework "$frameworks"
done

slices=""
for arch in $archs; do
    objs=""
    for src in "$here/AgentHardwareEthernetDriver.cpp" "$work"/*.iig.cpp; do
        obj="$work/$arch-$(basename "$src").o"
        "$cxx" -target "$arch-apple-driverkit$min" -isysroot "$sdk" -iframework "$frameworks" -std=gnu++20 \
            -fno-exceptions -fno-rtti -O2 -Wall -Wextra -Werror -Wno-deprecated-declarations \
            -I"$work" -I"$here" -c "$src" -o "$obj"
        objs="$objs $obj"
    done
    # shellcheck disable=SC2086 # objs is a list of paths without spaces (mktemp's)
    "$cxx" -target "$arch-apple-driverkit$min" -isysroot "$sdk" -iframework "$frameworks" \
        -framework DriverKit -framework NetworkingDriverKit $objs -o "$work/$arch"
    slices="$slices $work/$arch"
done

bundle="$out/$id.dext"
rm -rf "$bundle"
mkdir -p "$bundle"
# shellcheck disable=SC2086 # as above
lipo -create $slices -output "$bundle/$id"
sed -e "s/__BUNDLE_ID__/$id/g" "$here/Info.plist" >"$bundle/Info.plist"
echo "$bundle"
