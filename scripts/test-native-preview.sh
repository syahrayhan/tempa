#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
out=$(mktemp -d)
trap 'rm -f "$out/test"; rmdir "$out"' EXIT
xcrun clang -fobjc-arc -framework AppKit -framework AVKit -framework AVFoundation -framework AVFAudio \
  -framework CoreGraphics -framework ImageIO -framework CoreMedia \
  crates/perihelion-desktop/src/preview_view/native/mac.m crates/perihelion-desktop/tests/native-preview/player-smoke.m -o "$out/test"
"$out/test" "$PWD/crates/perihelion-desktop/src/preview_view/native/tests/fixtures/color.mp4"
