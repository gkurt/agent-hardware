#!/bin/bash
# Runs agent-hardware-probe on a CI runner, as the runner user in a fresh login (sudo -u),
# so the groups setup and the workflow added apply: agent-hardware (its devices), audio
# (/dev/snd for PulseAudio) and video (/dev/video* for the browser). A desktop grants the
# last two to the seat's user through uaccess; a runner has no seat.
#
# Usage: ci/probe-linux.sh <target dir> <report file> [probe arguments...]
set -euo pipefail
target=$1
report=$2
shift 2

export DISPLAY=:99
# PulseAudio and the browser want a runtime directory, which only a login session makes.
export XDG_RUNTIME_DIR="${RUNNER_TEMP:-/tmp}/xdg-$(id -u)"
mkdir -p "$XDG_RUNTIME_DIR"
chmod 700 "$XDG_RUNTIME_DIR"
echo "groups: $(id -Gn)"

# The sound server, as a desktop session starts it; module-udev-detect finds USB audio.
pulseaudio --start --exit-idle-time=-1 --log-target=file:"${RUNNER_TEMP:-/tmp}/pulseaudio.log"
pactl info | grep -E "Server (Name|Version)"

"$target/agent-hardware" status | head -c 2000
echo
exec "$target/agent-hardware-probe" run --cli "$target/agent-hardware" "$@" > "$report"
