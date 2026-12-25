#!/usr/bin/env bash
# Bundle Perihelion.app and (by default) a DMG installer + SHA-256 checksum.
# Usage: scripts/bundle-macos.sh [--dmg | --no-dmg] [--debug (unsigned .app only)]
# Env:   CODESIGN_IDENTITY  signing identity; when non-empty the app is signed.
set -euo pipefail

DMG_MODE="auto"
PROFILE="release"
for arg in "$@"; do
  case "$arg" in
    --dmg) DMG_MODE="on" ;;
    --no-dmg) DMG_MODE="off" ;;
    --debug) PROFILE="debug" ;;
    *) echo "Unknown argument: $arg (use --dmg or --no-dmg)" >&2; exit 2 ;;
  esac
done

if [[ "$PROFILE" == "debug" ]]; then
  if [[ "$DMG_MODE" == "on" || -n "${CODESIGN_IDENTITY:-}" ]]; then
    echo "Debug bundles do not support DMG packaging or signing" >&2
    exit 2
  fi
  DMG_MODE="off"
fi

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN_DIR="$ROOT/target/$PROFILE"
BUNDLE_DIR="$BIN_DIR/bundle"
APP_DIR="$BUNDLE_DIR/Perihelion.app"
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

if [[ ! -f "$BIN_DIR/perihelion" ]]; then
  if [[ "$PROFILE" == "release" ]]; then
    echo "Release binary missing; run: cargo build --release --locked --bin perihelion --bin perihelion-mock-agent" >&2
  else
    echo "Debug binary missing; run: cargo build --locked --bin perihelion --bin perihelion-mock-agent" >&2
  fi
  exit 1
fi

rm -rf "$APP_DIR"
mkdir -p "$MACOS" "$RESOURCES"

cp "$BIN_DIR/perihelion" "$MACOS/perihelion"
if [[ -f "$BIN_DIR/perihelion-mock-agent" ]]; then
  cp "$BIN_DIR/perihelion-mock-agent" "$MACOS/perihelion-mock-agent"
fi
cp "$ROOT/crates/perihelion-desktop/assets/AppIcon.icns" "$RESOURCES/AppIcon.icns"

cat > "$CONTENTS/Info.plist" << EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>Perihelion</string>
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeName</key>
            <string>Web page</string>
            <key>CFBundleTypeRole</key>
            <string>Viewer</string>
            <key>LSHandlerRank</key>
            <string>Alternate</string>
            <key>LSItemContentTypes</key>
            <array>
                <string>public.html</string>
                <string>public.xhtml</string>
            </array>
        </dict>
    </array>
    <key>CFBundleExecutable</key>
    <string>perihelion</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>CFBundleIdentifier</key>
    <string>io.github.syahrayhan.perihelion</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>Perihelion</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>${VERSION}</string>
    <key>CFBundleURLTypes</key>
    <array>
        <dict>
            <key>CFBundleURLName</key>
            <string>io.github.syahrayhan.perihelion</string>
            <key>CFBundleTypeRole</key>
            <string>Viewer</string>
            <key>CFBundleURLSchemes</key>
            <array>
                <string>perihelion</string>
            </array>
        </dict>
        <dict>
            <key>CFBundleURLName</key>
            <string>Web page</string>
            <key>CFBundleTypeRole</key>
            <string>Viewer</string>
            <key>CFBundleURLSchemes</key>
            <array>
                <string>http</string>
                <string>https</string>
            </array>
        </dict>
    </array>
    <key>CFBundleVersion</key>
    <string>1</string>
    <key>LSMinimumSystemVersion</key>
    <string>13.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSMicrophoneUsageDescription</key>
    <string>Perihelion records your voice only while you dictate or test a microphone.</string>
    <key>NSSpeechRecognitionUsageDescription</key>
    <string>Perihelion turns your dictation into text on this Mac.</string>
</dict>
</plist>
EOF

plutil -lint "$CONTENTS/Info.plist"

if [[ -n "${CODESIGN_IDENTITY:-}" ]]; then
  # Hardened runtime refuses the microphone without this entitlement.
  codesign --force --deep --options runtime --entitlements "$ROOT/scripts/entitlements.plist" \
    --sign "$CODESIGN_IDENTITY" "$APP_DIR"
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
  DMG_NAME="Perihelion-${VERSION}-${ARCH}.dmg"
  DMG_PATH="$BUNDLE_DIR/$DMG_NAME"
  STAGING="$(mktemp -d "${TMPDIR:-/tmp}/perihelion-dmg.XXXXXX")"
  trap 'rm -rf "$STAGING"' EXIT

  cp -R "$APP_DIR" "$STAGING/Perihelion.app"
  ln -s /Applications "$STAGING/Applications"

  rm -f "$DMG_PATH" "$DMG_PATH.sha256"
  hdiutil create -volname "Perihelion" -srcfolder "$STAGING" -ov -format UDZO "$DMG_PATH"

  # Checksum file holds the bare file name so `shasum -c` works from the bundle dir.
  (cd "$BUNDLE_DIR" && shasum -a 256 "$DMG_NAME" > "$DMG_NAME.sha256")
  echo "Created $DMG_PATH"
  echo "Created $DMG_PATH.sha256"
fi
