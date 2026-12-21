# Verified macOS installer

The only distributable output of this workflow is the **verified-Tempa-macOS** artifact. Tag pushes no longer publish a DMG. A green build, local `bundle-macos.sh` output, and the short-lived **signing-input-NOT-AN-INSTALLER** artifact are not install approvals. Local `--dmg` is explicitly unsigned QA; do not distribute it to users.

## One-time setup (maintainer)

Configure a GitHub Environment named `macos-release` with required reviewers, prevent self-review, and restrict deployment to the protected release branches. Protect `main`/`develop`, including changes to these scripts and workflow, with trusted reviewers. The workflow refuses an unprotected ref. Configure the following **only in the protected environment**. Never commit, paste in chat, or log their values.

| Name | Type | Purpose |
| --- | --- | --- |
| `MACOS_SIGNING_APPROVED` | variable | Set to `yes` only after the protection and approvals above are in effect. |
| `APPLE_TEAM_ID` | variable | Expected Apple signing team. |
| `MACOS_CERT_P12_BASE64` | secret | Base64-encoded Developer ID **Application** certificate and private key export. |
| `MACOS_CERT_PASSWORD` | secret | Passphrase protecting the export. |
| `NOTARY_KEY_P8_BASE64` | secret | Base64-encoded private key for a team App Store Connect API key authorized for notarization. |
| `NOTARY_KEY_ID`, `NOTARY_ISSUER_ID` | secrets | ID and issuer for that key. |

If credentials or enrollment are unavailable, stop. There is no ad-hoc or unsigned fallback. No signing assets are needed for normal PR CI.

## Prepare and inspect

1. After merge, wait for the **push** CI for the exact revision. Dispatch **Verified macOS installer** manually on that protected branch. GitHub only offers dispatch once the workflow exists on the repository's default branch. A clean hosted macOS runner packages unsigned binaries without access to release credentials.
2. A separate job awaits environment approval. It signs nested code and the app with timestamped hardened runtime, notarizes and staples the app, then signs/notarizes/staples the final DMG. It mounts the finished image read-only, checks its nested and bundle signatures, team, Gatekeeper assessments, ticket, build and revision, then computes the DMG checksum. No live profile or application is started.
3. Download the **verified** artifact. Compare the full revision in `metadata.json` with the intended green commit, check the runner architecture, and run `shasum -a 256 -c *.dmg.sha256` from the extracted directory. The manifest includes both notarization submission IDs and the workflow run. The version is the Cargo marketing version plus a distinct bundle build from CI run number and attempt. A rerun may therefore produce different bytes. A checksum by itself is **not** an approval.
4. This workflow stages artifacts only. It has no release-write token, does not publish to GitHub Releases, install on any machine, or enroll with Apple. Publishing is an independent maintainer decision. Older public artifacts are unaffected; do not assume they were signed by this workflow.

## Install and rollback

Quit Tempa normally after saving work. Back up the previous app and, **while the app is stopped**, the entire active data directory (the `TEMPA_DATA_DIR` override or `~/Library/Application Support/Tempa`). Keep these together in a private, access-controlled location; the directory can include sensitive local state. A text history export omits settings, tool events, attachments and other data and cannot substitute for this backup. Do not export/copy Keychain entries or provider credentials for this procedure.

Install the verified app from the image. If macOS rejects the installer or app, stop; don't bypass its security assessment. For rollback: quit Tempa, retain a separate copy of the new profile if it contains work you need, then restore the previous app with its matching stopped-profile snapshot. Do not point an older executable at a migrated live profile. External worktrees and provider-managed state are outside this backup.

Apple references: [distribution signing](https://developer.apple.com/documentation/xcode/creating-distribution-signed-code-for-the-mac), [notarizing software](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution).
