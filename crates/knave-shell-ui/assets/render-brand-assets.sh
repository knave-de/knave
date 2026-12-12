#!/bin/sh
# Render the checked-in official SVG paths to the shell's 44×44 UiImage assets.
# At 22 logical pixels, linear sampling averages each 2×2 block at 1× and uses native pixels at 2×.
set -eu

assets=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
for name in \
    knave-color-dark \
    knave-color-light \
    knave-monochrome-dark \
    knave-monochrome-light \
    knave-color-light-high-contrast
do
    rsvg-convert --format png --width 44 --height 44 \
        --output "$assets/$name.png" "$assets/$name.svg"
done
