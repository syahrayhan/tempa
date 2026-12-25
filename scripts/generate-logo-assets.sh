#!/usr/bin/env bash
# Regenerate the committed icon derivatives from logo-source.svg on macOS.
# Requires ImageMagick 7 (magick) and the macOS iconutil.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DESKTOP="$ROOT/crates/perihelion-desktop/assets"
WEBSITE="$ROOT/website/assets"

for tool in magick iconutil; do
  if ! command -v "$tool" >/dev/null; then
    echo "Missing $tool; run this on macOS with ImageMagick 7 installed." >&2
    exit 1
  fi
done

TMP="$(mktemp -d "${TMPDIR:-/tmp}/perihelion-logo.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

# Rasterize well above the largest target before downsampling. Keep alpha
# for the desktop tile, Dock icon and website (except the system-masked
# Apple touch icon, whose background should extend to the edge).
magick -background none -density 1152 "$DESKTOP/logo-source.svg" \
  -colorspace sRGB -resize 1024x1024! -strip "PNG32:$TMP/master.png"

png() {
  local size="$1" output="$2"
  magick "$TMP/master.png" -resize "${size}x${size}" -strip "PNG32:$output"
}

mkdir "$TMP/AppIcon.iconset"
for point_size in 16 32 128 256 512; do
  png "$point_size" "$TMP/AppIcon.iconset/icon_${point_size}x${point_size}.png"
  png "$((point_size * 2))" "$TMP/AppIcon.iconset/icon_${point_size}x${point_size}@2x.png"
done
iconutil -c icns "$TMP/AppIcon.iconset" -o "$TMP/AppIcon.icns"

png 512 "$TMP/logo.png"
png 64 "$TMP/favicon.png"
magick "$TMP/master.png" -resize 192x192 -strip -define webp:lossless=true "$TMP/logo.webp"
magick "$TMP/master.png" -resize 180x180 -background '#181614' \
  -alpha remove -alpha off -strip "PNG24:$TMP/apple-touch-icon.png"

cp "$TMP/AppIcon.icns" "$TMP/logo.png" "$DESKTOP/"
cp "$TMP/logo.webp" "$TMP/favicon.png" "$TMP/apple-touch-icon.png" "$WEBSITE/"
