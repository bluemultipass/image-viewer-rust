#!/bin/bash
# Opens a folder in the installed app on a virtual screen, then checks that it made a
# thumbnail for an image, a video, and a sideways video like those from phones.
set -euo pipefail
work=$(mktemp -d)
trap 'kill "${app:-}" 2>/dev/null || true; rm -rf "$work"' EXIT
mkdir "$work/pics"
ffmpeg -v error -f lavfi -i testsrc=s=640x360:r=25:d=2 -pix_fmt yuv420p "$work/pics/v.mp4"
ffmpeg -v error -f lavfi -i testsrc=s=640x360 -frames:v 1 "$work/pics/i.png"
# Turned by editing the file's display matrix, which works with every ffmpeg version.
python3 - "$work/pics/v.mp4" "$work/pics/turned.mp4" <<'PY'
import struct, sys
data = open(sys.argv[1], "rb").read()
flat = struct.pack(">9i", 65536, 0, 0, 0, 65536, 0, 0, 0, 1 << 30)
turned = struct.pack(">9i", 0, 65536, 0, -65536, 0, 0, 0, 0, 1 << 30)
at = data.index(flat, data.index(b"tkhd"))
open(sys.argv[2], "wb").write(data[:at] + turned + data[at + 36:])
PY
export XDG_CACHE_HOME="$work/cache" XDG_CONFIG_HOME="$work/config"
xvfb-run -a "${1:-image-viewer-rust}" --cache "$work/pics" &
app=$!
for _ in $(seq 60); do
  n=$( (find "$work/cache" -name '*.webp' 2>/dev/null || true) | wc -l)
  if [ "$n" = 3 ] && kill -0 "$app"; then echo "OK: all thumbnails made"; exit 0; fi
  sleep 0.5
done
echo "FAILED: found ${n:-0} of 3 thumbnails"; exit 1
