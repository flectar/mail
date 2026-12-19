#!/usr/bin/env bash
# Build the disk image for an app bundle: the app and the usual Applications
# shortcut, nothing else.
#
# Usage: scripts/macos-disk-image.sh APP DMG
set -euo pipefail

app="${1:?Usage: macos-disk-image.sh APP DMG}"
dmg="${2:?Usage: macos-disk-image.sh APP DMG}"

# Use a separate source folder so the disk image contains only the app and the
# shortcut, not the ZIP or a previous disk image next to it.
staging="$(mktemp -d)"
trap 'rm -rf "$staging"' EXIT
ditto "$app" "$staging/Flectar Mail.app"
ln -s /Applications "$staging/Applications"
hdiutil create -volname "Flectar Mail" -srcfolder "$staging" -ov -format UDZO "$dmg"
hdiutil verify "$dmg"
