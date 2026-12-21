#!/usr/bin/env bash
# Offline regression checks. These branches exit before invoking any Apple tool.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
release="$root/scripts/verify-macos-release.sh"
bundle="$root/scripts/bundle-macos.sh"
bash -n "$release"
bash -n "$bundle"
expect_failure() {
  local needle=$1 output; shift
  if output=$("$@" 2>&1); then echo "Unexpected success: $needle" >&2; exit 1; fi
  [[ "$output" == *"$needle"* ]] || { echo "Wrong failure (expected $needle)" >&2; exit 1; }
}

expect_failure 'Release not enabled' env -i PATH="$PATH" bash "$release" --check-config
fixture=(MACOS_SIGNING_APPROVED=yes APPLE_TEAM_ID=AAAAAAAAAA MACOS_CERT_P12_BASE64=fixture MACOS_CERT_PASSWORD=fixture NOTARY_KEY_P8_BASE64=fixture NOTARY_KEY_ID=fixture NOTARY_ISSUER_ID=fixture)
for key in APPLE_TEAM_ID MACOS_CERT_P12_BASE64 MACOS_CERT_PASSWORD NOTARY_KEY_P8_BASE64 NOTARY_KEY_ID NOTARY_ISSUER_ID; do
  expect_failure "Missing protected setting: $key" env -i PATH="$PATH" "${fixture[@]}" "$key=" bash "$release" --check-config
done
expect_failure 'Invalid Team ID' env -i PATH="$PATH" "${fixture[@]}" APPLE_TEAM_ID=invalid bash "$release" --check-config
env -i PATH="$PATH" "${fixture[@]}" bash "$release" --check-config
expect_failure 'Manual protected hosted run required' env -i PATH="$PATH" "${fixture[@]}" bash "$release" /unused /unused
expect_failure 'Not a release branch' env -i PATH="$PATH" "${fixture[@]}" GITHUB_ACTIONS=true GITHUB_EVENT_NAME=workflow_dispatch GITHUB_REF_PROTECTED=true GITHUB_REF=refs/heads/untrusted bash "$release" /unused /unused

[[ $(bash "$release" --build-number 1 1) == 1.0.1 ]]
[[ $(bash "$release" --build-number 100 2) == 1.99.2 ]]
[[ $(bash "$release" --build-number 101 1) == 2.0.1 ]]
[[ $(bash "$release" --build-number 999900 99) == 9999.99.99 ]]
expect_failure 'capacity exceeded' bash "$release" --build-number 999901 1
expect_failure 'Invalid run number' bash "$release" --build-number 1 100
expect_failure 'Invalid run number' bash "$release" --build-number unknown 1
expect_failure 'protected verified' env CODESIGN_IDENTITY=- bash "$bundle" --no-dmg
expect_failure 'Debug bundles do not support' env -u CODESIGN_IDENTITY bash "$bundle" --debug --dmg
echo "Offline macOS release guards passed."
