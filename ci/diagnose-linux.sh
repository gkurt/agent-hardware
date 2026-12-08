#!/bin/bash
# What the X server and UPower make of a pen and a battery on a CI runner, for scenarios
# that fail there: run as the runner user in a fresh login, as ci/probe-linux.sh is.
# Usage: ci/diagnose-linux.sh <target dir>
set -uo pipefail
cli="$1/agent-hardware"
export DISPLAY=:99
s=diagnose
"$cli" plug pen --session $s | head -c 600; echo
"$cli" plug battery --session $s | head -c 600; echo
sleep 3
"$cli" battery bat1 60 --unplugged --session $s | head -c 300; echo
sleep 3
echo "--- xinput list"
xinput list
echo "--- the pen's X properties"
xinput list-props "$(xinput list --name-only | grep -i -m1 pen)" 2>&1 | head -40
echo "--- power supplies"
for d in /sys/class/power_supply/*; do echo "$d: type=$(cat "$d/type" 2>/dev/null) scope=$(cat "$d/scope" 2>/dev/null) capacity=$(cat "$d/capacity" 2>/dev/null) status=$(cat "$d/status" 2>/dev/null)"; done
echo "--- upower -d"
upower -d
"$cli" stop --session $s > /dev/null
