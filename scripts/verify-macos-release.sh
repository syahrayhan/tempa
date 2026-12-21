#!/usr/bin/env bash
# Protected hosted release job ONLY. Never modifies /Applications or the login keychain.
set -eu -o pipefail
set +x
umask 077

fail() { printf '%s\n' "$*" >&2; exit 1; }
require_config() {
  [[ ${MACOS_SIGNING_APPROVED:-} == yes ]] || fail "Release not enabled for this protected environment."
  local key
  for key in APPLE_TEAM_ID MACOS_CERT_P12_BASE64 MACOS_CERT_PASSWORD NOTARY_KEY_P8_BASE64 NOTARY_KEY_ID NOTARY_ISSUER_ID; do
    [[ -n ${!key:-} ]] || fail "Missing protected setting: $key"
  done
  [[ $APPLE_TEAM_ID =~ ^[A-Z0-9]{10}$ ]] || fail "Invalid Team ID format"
}
build_number() {
  local n=$1 a=$2
  [[ $n =~ ^[1-9][0-9]{0,5}$ && $a =~ ^[1-9][0-9]?$ ]] || fail "Invalid run number or attempt"
  (( 10#$n <= 999900 )) || fail "Bundle version capacity exceeded"
  printf '%d.%d.%d\n' "$(( (10#$n - 1) / 100 + 1 ))" "$(( (10#$n - 1) % 100 ))" "$a"
}

if [[ ${1:-} == --check-config ]]; then require_config; exit 0; fi
if [[ ${1:-} == --build-number && $# -eq 3 ]]; then build_number "$2" "$3"; exit 0; fi
[[ $# -eq 2 ]] || fail "Expected staging app and a new output directory"
require_config
[[ ${GITHUB_ACTIONS:-} == true && ${GITHUB_EVENT_NAME:-} == workflow_dispatch && ${GITHUB_REF_PROTECTED:-} == true ]] || fail "Manual protected hosted run required"
[[ ${GITHUB_REF:-} == refs/heads/develop || ${GITHUB_REF:-} == refs/heads/main ]] || fail "Not a release branch"
[[ ${GITHUB_SHA:-} =~ ^[0-9a-f]{40}$ && $(git rev-parse --verify HEAD) == "$GITHUB_SHA" ]] || fail "Release checkout mismatch"
[[ $(uname -s) == Darwin ]] || fail "A macOS runner is required"
[[ $(LC_ALL=C /usr/sbin/spctl --status) == "assessments enabled" ]] || fail "Gatekeeper assessment is disabled on this runner"
app=$1
out=$2
[[ "$app" == "$RUNNER_TEMP/signing-stage/Tempa.app" && "$out" == "$RUNNER_TEMP/verified-installer" && ! -e "$out" ]] || fail "Unexpected staging paths"
helper="$app/Contents/MacOS/tempa-mock-agent"
main="$app/Contents/MacOS/tempa"
plist="$app/Contents/Info.plist"
for bin in "$helper" "$main"; do [[ -f "$bin" && -x "$bin" && ! -L "$bin" ]] || fail "Missing executable"; done
# Do not silently sign newly introduced code. Extend this inventory when the app changes.
[[ -z $(find "$app" -type l -print) ]] || fail "Unexpected symlink in app"
while IFS= read -r -d '' file; do
  if [[ "$file" != "$main" && "$file" != "$helper" ]]; then
    case "$(/usr/bin/file -b "$file")" in *Mach-O*) fail "Unexpected bundled executable";; esac
  fi
done < <(find "$app" -type f -print0)
pb=/usr/libexec/PlistBuddy
[[ $("$pb" -c 'Print :CFBundleIdentifier' "$plist") == dev.tempa.desktop && $("$pb" -c 'Print :CFBundleExecutable' "$plist") == tempa ]] || fail "Unexpected app identity"
version=$("$pb" -c 'Print :CFBundleShortVersionString' "$plist")
[[ "$version" =~ ^[0-9]+(\.[0-9]+){1,2}$ ]] || fail "Invalid marketing version"
build=$(build_number "$GITHUB_RUN_NUMBER" "$GITHUB_RUN_ATTEMPT")
arch=$(uname -m)
[[ $(/usr/bin/lipo -archs "$main") == "$arch" && $(/usr/bin/lipo -archs "$helper") == "$arch" ]] || fail "Unexpected binary architecture"
"$pb" -c "Set :CFBundleVersion $build" "$plist"
"$pb" -c "Add :TempaSourceRevision string $GITHUB_SHA" "$plist"

tmp=$(mktemp -d "$RUNNER_TEMP/tempa-sign.XXXXXX")
kc="$tmp/tempa.keychain-db"
mount="$tmp/mount"
cleanup() {
  if [[ -d "$mount/Tempa.app" ]]; then hdiutil detach "$mount" >/dev/null || true; fi
  if [[ -f "$kc" ]]; then security delete-keychain "$kc" >/dev/null || true; fi
  rm -rf "$tmp"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
pw=$(openssl rand -base64 32)
printf '%s' "$MACOS_CERT_P12_BASE64" | /usr/bin/base64 -D > "$tmp/identity.p12"
printf '%s' "$NOTARY_KEY_P8_BASE64" | /usr/bin/base64 -D > "$tmp/notary.p8"
security create-keychain -p "$pw" "$kc"
security set-keychain-settings -lut 7200 "$kc"
security unlock-keychain -p "$pw" "$kc"
security import "$tmp/identity.p12" -k "$kc" -P "$MACOS_CERT_PASSWORD" -T /usr/bin/codesign >/dev/null
security set-key-partition-list -S apple-tool:,apple: -s -k "$pw" "$kc" >/dev/null
unset MACOS_CERT_P12_BASE64 MACOS_CERT_PASSWORD NOTARY_KEY_P8_BASE64 pw
rm -f "$tmp/identity.p12"
# Only a valid Developer ID Application identity for the configured team; reject ambiguity.
ids=$(security find-identity -v -p codesigning "$kc" | awk -v team="$APPLE_TEAM_ID" 'index($0, "\"Developer ID Application: ") && index($0, "(" team ")\"") {print $2}')
[[ $ids =~ ^[A-Fa-f0-9]{40}$ ]] || fail "Expected exactly one matching Developer ID Application identity"

cs=(--force --timestamp --sign "$ids" --keychain "$kc")
codesign "${cs[@]}" --options runtime "$helper"
# Bundle signing signs its main executable AND seals resources, after nested code.
codesign "${cs[@]}" --options runtime "$app"
requirement="anchor apple generic and certificate leaf[subject.OU] = \"$APPLE_TEAM_ID\" and certificate leaf[field.1.2.840.113635.100.6.1.13] exists"
verify_app() {
  codesign --verify --deep --strict --verbose=2 -R "=$requirement" "$1"
  codesign --verify --strict -R "=$requirement" "$1/Contents/MacOS/tempa-mock-agent"
}
verify_app "$app"
notarize() {
  local file=$1 receipt=$2
  xcrun notarytool submit "$file" --key "$tmp/notary.p8" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER_ID" --wait --timeout 35m --output-format json > "$receipt"
  jq -e '.status == "Accepted" and (.id | type == "string" and length > 0)' "$receipt" >/dev/null || fail "Notary did not accept artifact"
}
# Staple the app as well as the disk image so copying the app off the image
# doesn't leave an online ticket lookup as the only assessment path.
ditto -c -k --keepParent "$app" "$tmp/Tempa.zip"
notarize "$tmp/Tempa.zip" "$tmp/app-receipt.json"
xcrun stapler staple "$app"
xcrun stapler validate "$app"
mkdir "$tmp/image" "$mount" "$out"
ditto "$app" "$tmp/image/Tempa.app"
ln -s /Applications "$tmp/image/Applications"
name="Tempa-$version-$build-${GITHUB_SHA:0:12}-$arch.dmg"
dmg="$out/$name"
hdiutil create -volname Tempa -srcfolder "$tmp/image" -format UDZO "$dmg"
codesign "${cs[@]}" --identifier dev.tempa.desktop.dmg "$dmg"
notarize "$dmg" "$tmp/dmg-receipt.json"
xcrun stapler staple "$dmg"
xcrun stapler validate "$dmg"
codesign --verify --strict -R "=$requirement" "$dmg"
spctl --assess --type open --context context:primary-signature --verbose=2 "$dmg"
hdiutil attach -readonly -nobrowse -mountpoint "$mount" "$dmg" >/dev/null
verify_app "$mount/Tempa.app"
xcrun stapler validate "$mount/Tempa.app"
spctl --assess --type execute --verbose=2 "$mount/Tempa.app"
[[ $("$pb" -c 'Print :TempaSourceRevision' "$mount/Tempa.app/Contents/Info.plist") == "$GITHUB_SHA" ]] || fail "Mounted revision mismatch"
[[ $("$pb" -c 'Print :CFBundleVersion' "$mount/Tempa.app/Contents/Info.plist") == "$build" ]] || fail "Mounted build number mismatch"
hdiutil detach "$mount"
(cd "$out" && shasum -a 256 "$name" > "$name.sha256" && shasum -a 256 -c "$name.sha256")
jq -n --arg revision "$GITHUB_SHA" --arg version "$version" --arg build "$build" --arg arch "$arch" --arg team "$APPLE_TEAM_ID" --arg file "$name" --arg sha256 "$(cut -d' ' -f1 "$dmg.sha256")" \
  --arg app_ticket "$(jq -er .id "$tmp/app-receipt.json")" --arg dmg_ticket "$(jq -er .id "$tmp/dmg-receipt.json")" \
  --arg run "$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID/attempts/$GITHUB_RUN_ATTEMPT" \
  '{revision:$revision, version:$version, build:$build, architecture:$arch, team:$team, file:$file, sha256:$sha256, app_ticket:$app_ticket, dmg_ticket:$dmg_ticket, run:$run}' > "$out/metadata.json"
