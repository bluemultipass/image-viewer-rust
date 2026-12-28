#!/bin/bash
# Opens a folder in the installed app on a virtual screen, then checks that it made a
# thumbnail for an image and for a video.
set -euo pipefail
work=$(mktemp -d)
trap 'kill "${app:-}" 2>/dev/null || true; rm -rf "$work"' EXIT
mkdir "$work/pics"
ffmpeg -v error -f lavfi -i testsrc=s=640x360:r=25:d=2 -pix_fmt yuv420p "$work/pics/v.mp4"
ffmpeg -v error -f lavfi -i testsrc=s=640x360 -frames:v 1 "$work/pics/i.png"
export XDG_CACHE_HOME="$work/cache" XDG_CONFIG_HOME="$work/config"
xvfb-run -a "${1:-image-viewer-rust}" --cache "$work/pics" &
app=$!
for _ in $(seq 60); do
  n=$( (find "$work/cache" -name '*.webp' 2>/dev/null || true) | wc -l)
  if [ "$n" = 2 ] && kill -0 "$app"; then echo "OK: image and video thumbnails made"; exit 0; fi
  sleep 0.5
done
echo "FAILED: found ${n:-0} of 2 thumbnails"; exit 1
