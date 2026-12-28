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
output="$(mktemp)"
trap 'rm -rf "$staging" "$output"' EXIT
ditto "$app" "$staging/Flectar Mail.app"
ln -s /Applications "$staging/Applications"

# macOS can still hold a disk image or its volume for a moment, for example to
# scan it. hdiutil(1) then fails with EBUSY, or with EAGAIN when it can't get
# its lock on the image file. Try again for those two alone. Ten attempts three
# seconds apart are what OpenJDK's jpackage uses for hdiutil (JDK-8269036).
attempts=10
delay=3
run_hdiutil() {
  local attempt status
  for ((attempt = 1; ; attempt++)); do
    status=0
    # A file and not a pipe, which a helper that outlives hdiutil could hold open.
    hdiutil "$@" >"$output" 2>&1 || status=$?
    cat "$output" >&2
    if ((status == 0)); then
      return 0
    fi
    # The exit status doesn't tell the reason, so the message decides.
    if ((attempt == attempts)) ||
      ! grep -q -e 'Resource busy' -e 'Resource temporarily unavailable' "$output"; then
      return "$status"
    fi
    printf 'The disk image is in use. Trying hdiutil %s again in %s seconds (attempt %s of %s).\n' \
      "$1" "$delay" "$((attempt + 1))" "$attempts" >&2
    sleep "$delay"
  done
}

# ULMO packs with LZMA, smaller than the usual zlib. macOS 10.15 and later open it.
run_hdiutil create -volname "Flectar Mail" -srcfolder "$staging" -ov -format ULMO "$dmg"
run_hdiutil verify "$dmg"
