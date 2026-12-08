#!/bin/sh
# Renders dist/icons/*.png from dist/nibrift.svg. Each size is rendered natively
# so edges stay sharp, and every size uses the same artwork.
set -eu
cd "$(dirname "$0")"
for size in 16 24 32 48 64 128 256 512 1024; do
  rsvg-convert -w "$size" -h "$size" nibrift.svg -o "icons/$size.png"
done
# The in-app mark omits the paper tile and the floating Z.
rsvg-convert -i sleepy-nib -a -w 128 -h 128 nibrift.svg -o icons/sleepy-nib.png
