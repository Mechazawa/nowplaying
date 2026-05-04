#!/usr/bin/env bash
# Set up a PipeWire/PulseAudio null sink so the app has something to capture.
# Plays an audio file (looped) into the sink, and points the system default
# source at the matching monitor so cpal (via ALSA's pulse bridge) sees it.
#
# Restores the previous default source on exit.
#
# Usage:  ./fake-mic.sh [path/to/audio.mp3]

set -euo pipefail

INPUT="${1:-$HOME/Downloads/01 - In the End.mp3}"
SINK_NAME="fakemic"
MODULE_ID=""
PREV_SOURCE=""

if [[ ! -f "$INPUT" ]]; then
    echo "error: file not found: $INPUT" >&2
    exit 1
fi

cleanup() {
    echo
    if [[ -n "$PREV_SOURCE" ]]; then
        echo "restoring default source: $PREV_SOURCE"
        pactl set-default-source "$PREV_SOURCE" 2>/dev/null || true
    fi
    if [[ -n "$MODULE_ID" ]]; then
        echo "unloading null sink (module $MODULE_ID)..."
        pactl unload-module "$MODULE_ID" 2>/dev/null || true
    fi
}
trap cleanup EXIT

PREV_SOURCE=$(pactl get-default-source)
echo "current default source: $PREV_SOURCE"

echo "loading null sink '$SINK_NAME' at 44.1 kHz..."
MODULE_ID=$(pactl load-module module-null-sink \
    media.class=Audio/Sink \
    sink_name="$SINK_NAME" \
    rate=44100 \
    sink_properties="device.description=FakeMic")
echo "module id: $MODULE_ID"

pactl set-default-source "${SINK_NAME}.monitor"
echo "default source set to: ${SINK_NAME}.monitor"
echo
echo "playing (looped): $INPUT"
echo "in another shell, run the app without --device:"
echo "  cargo run -- --windowed"
echo
echo "press Ctrl-C to stop and clean up"
echo

ffmpeg -loglevel warning -re -stream_loop -1 -i "$INPUT" \
    -f pulse -device "$SINK_NAME" out
