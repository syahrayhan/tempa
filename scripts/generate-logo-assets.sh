#!/usr/bin/env bash
# Regenerate the committed icon derivatives from logo-source.svg on macOS.
# Requires ImageMagick 7 (magick), and swift and iconutil of the Xcode tools.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DESKTOP="$ROOT/crates/perihelion-desktop/assets"
WEBSITE="$ROOT/website/assets"

for tool in magick swift iconutil; do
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
# AppKit draws it, because ImageMagick turns the diagonal gradient the wrong way.
cat > "$TMP/render.swift" << 'EOF_SWIFT'
import AppKit
let paths = CommandLine.arguments
let size = 1024
let image = NSImage(contentsOf: URL(fileURLWithPath: paths[1]))!
let bitmap = NSBitmapImageRep(
    bitmapDataPlanes: nil, pixelsWide: size, pixelsHigh: size, bitsPerSample: 8,
    samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
    bytesPerRow: 0, bitsPerPixel: 0)!
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
image.draw(in: NSRect(x: 0, y: 0, width: size, height: size))
try! bitmap.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: paths[2]))
EOF_SWIFT
swift "$TMP/render.swift" "$DESKTOP/logo-source.svg" "$TMP/master.png"

png() {
  local from="$1" size="$2" output="$3"
  magick "$TMP/$from.png" -resize "${size}x${size}" -strip "PNG32:$output"
}

# On Apple's grid the tile is 824 of 1024 wide, so the icon is as big as its neighbours. The
# tile of the source is 124 of 128 wide.
magick "$TMP/master.png" -crop 992x992+16+16 +repage -resize 824x824 -background none \
  -gravity center -extent 1024x1024 "PNG32:$TMP/icon.png"
mkdir "$TMP/AppIcon.iconset"
for point_size in 16 32 128 256 512; do
  png icon "$point_size" "$TMP/AppIcon.iconset/icon_${point_size}x${point_size}.png"
  png icon "$((point_size * 2))" "$TMP/AppIcon.iconset/icon_${point_size}x${point_size}@2x.png"
done
iconutil -c icns "$TMP/AppIcon.iconset" -o "$TMP/AppIcon.icns"

png master 512 "$TMP/logo.png"
png master 64 "$TMP/favicon.png"
magick "$TMP/master.png" -resize 192x192 -strip -define webp:lossless=true "$TMP/logo.webp"
magick "$TMP/master.png" -resize 180x180 -background '#0d0c10' \
  -alpha remove -alpha off -strip "PNG24:$TMP/apple-touch-icon.png"

cp -f "$TMP/AppIcon.icns" "$TMP/logo.png" "$DESKTOP/"
cp -f "$TMP/logo.webp" "$TMP/favicon.png" "$TMP/apple-touch-icon.png" "$WEBSITE/"
