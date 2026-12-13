#!/usr/bin/env bash
# Bundle Tempa.app and (by default) a DMG installer + SHA-256 checksum.
# Usage: scripts/bundle-macos.sh [--dmg | --no-dmg]
# Env:   CODESIGN_IDENTITY  signing identity; when non-empty the app is signed.
set -euo pipefail

DMG_MODE="auto"
for arg in "$@"; do
  case "$arg" in
    --dmg) DMG_MODE="on" ;;
    --no-dmg) DMG_MODE="off" ;;
    *) echo "Unknown argument: $arg (use --dmg or --no-dmg)" >&2; exit 2 ;;
  esac
done

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BUNDLE_DIR="$ROOT/target/release/bundle"
APP_DIR="$BUNDLE_DIR/Tempa.app"
CONTENTS="$APP_DIR/Contents"
MACOS="$CONTENTS/MacOS"
RESOURCES="$CONTENTS/Resources"
ARCH="$(uname -m)"

# Version = `version = "..."` inside [workspace.package] of the root Cargo.toml.
VERSION="$(awk '
  /^\[/ { in_pkg = ($0 == "[workspace.package]"); next }
  in_pkg && /^version[[:space:]]*=/ { gsub(/^[^"]*"|".*$/, ""); print; exit }
' "$ROOT/Cargo.toml")"
if [[ -z "$VERSION" ]]; then
  echo "Could not read [workspace.package] version from $ROOT/Cargo.toml" >&2
  exit 1
fi

if [[ ! -f "$ROOT/target/release/tempa" ]]; then
  echo "Release binary missing; run: cargo build --release --locked --bin tempa --bin tempa-mock-agent" >&2
  exit 1
fi

rm -rf "$APP_DIR"
mkdir -p "$MACOS" "$RESOURCES"

cp "$ROOT/target/release/tempa" "$MACOS/tempa"
if [[ -f "$ROOT/target/release/tempa-mock-agent" ]]; then
  cp "$ROOT/target/release/tempa-mock-agent" "$MACOS/tempa-mock-agent"
fi
cp "$ROOT/crates/tempa-desktop/assets/AppIcon.icns" "$RESOURCES/AppIcon.icns"

cat > "$CONTENTS/Info.plist" << EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>Tempa</string>
    <key>CFBundleExecutable</key>
    <string>tempa</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>CFBundleIdentifier</key>
    <string>dev.tempa.desktop</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>Tempa</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>${VERSION}</string>
    <key>CFBundleVersion</key>
    <string>1</string>
    <key>LSMinimumSystemVersion</key>
    <string>13.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
EOF

plutil -lint "$CONTENTS/Info.plist"

if [[ -n "${CODESIGN_IDENTITY:-}" ]]; then
  codesign --force --deep --options runtime --sign "$CODESIGN_IDENTITY" "$APP_DIR"
  echo "Signed $APP_DIR"
fi

echo "Bundled $APP_DIR (v$VERSION, $ARCH)"

BUILD_DMG=0
case "$DMG_MODE" in
  on)
    command -v hdiutil > /dev/null || { echo "hdiutil not found; cannot build DMG" >&2; exit 1; }
    BUILD_DMG=1 ;;
  auto)
    command -v hdiutil > /dev/null && BUILD_DMG=1 ;;
esac

if [[ "$BUILD_DMG" -eq 1 ]]; then
  DMG_NAME="Tempa-${VERSION}-${ARCH}.dmg"
  DMG_PATH="$BUNDLE_DIR/$DMG_NAME"
  STAGING="$(mktemp -d "${TMPDIR:-/tmp}/tempa-dmg.XXXXXX")"
  trap 'rm -rf "$STAGING"' EXIT

  cp -R "$APP_DIR" "$STAGING/Tempa.app"
  ln -s /Applications "$STAGING/Applications"

  rm -f "$DMG_PATH" "$DMG_PATH.sha256"
  hdiutil create -volname "Tempa" -srcfolder "$STAGING" -ov -format UDZO "$DMG_PATH"

  # Checksum file holds the bare file name so `shasum -c` works from the bundle dir.
  (cd "$BUNDLE_DIR" && shasum -a 256 "$DMG_NAME" > "$DMG_NAME.sha256")
  echo "Created $DMG_PATH"
  echo "Created $DMG_PATH.sha256"
fi
