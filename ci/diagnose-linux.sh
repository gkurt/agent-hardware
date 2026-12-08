#!/bin/bash
# What the X server makes of a mouse wheel and a pen on a CI runner, for the scenarios that
# fail there: whether X delivers the events at all (so Chrome drops them) or never makes
# them. Run as the runner user in a fresh login, as ci/probe-linux.sh is.
# Usage: ci/diagnose-linux.sh <target dir>
set -uo pipefail
cli="$1/agent-hardware"
export DISPLAY=:99
s=diagnose
log="${RUNNER_TEMP:-/tmp}/xi2.log"

# Every XI2 event on the root window, from devices plugged after it starts, as Chrome's are.
timeout 20 xinput test-xi2 --root > "$log" 2>&1 &
sleep 1
# A fresh session names them mouse1 and pen1.
mouse=mouse1
pen=pen1
"$cli" plug mouse --session $s | head -c 300; echo
"$cli" plug pen --session $s | head -c 300; echo
sleep 3
echo "--- xinput list"
xinput list
"$cli" scroll "$mouse" 3 --session $s | head -c 300; echo
sleep 1
"$cli" pen "$pen" hover 0.5,0.5 --session $s | head -c 300; echo
sleep 1
"$cli" pen "$pen" down --pressure 0.8 --session $s | head -c 300; echo
"$cli" pen "$pen" up --session $s | head -c 300; echo
sleep 1
echo "--- xinput list after the pen came near"
xinput list
# Chrome takes a device as a pen by its XInput 1 type (STYLUS, ERASER or TABLET) and an
# "Abs Pressure" or "Abs Tilt" valuator.
echo "--- the pen tool's type and axes"
xinput list --long "agent-hardware Pen Pen (0)" 2>&1 | head -40
"$cli" scroll "$mouse" 3 --session $s > /dev/null
"$cli" pen "$pen" hover 0.4,0.4 --session $s > /dev/null
sleep 1
"$cli" stop --session $s > /dev/null
wait
echo "--- XI2 events by type and device"
grep -A2 "^EVENT type" "$log" | awk '/^EVENT type/{t=$3" "$4} /device:/{print t, $0}' | sort | uniq -c
echo "--- the first wheel and pen events"
grep -B1 -A14 "ButtonPress\|ProximityIn\|DeviceChanged\|HierarchyChanged" "$log" | head -150
