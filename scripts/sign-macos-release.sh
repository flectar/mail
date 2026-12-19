#!/usr/bin/env bash
# Sign the macOS app with the Developer ID, notarize it, staple the tickets,
# and rebuild the ZIP and disk image from it.
#
# Usage: scripts/sign-macos-release.sh ADHOC_ZIP OUTPUT_DIR ARCHITECTURE
#
# ADHOC_ZIP is the ZIP that package-macos.sh built. OUTPUT_DIR receives
# flectar-mail-macos-ARCHITECTURE.zip and .dmg, and macos-signing.txt, which
# names the signing for the release notes.
#
# Environment, from the macos-release environment (docs/macos-signing.md):
#   FLECTAR_MACOS_CERTIFICATE_BASE64    the Developer ID Application .p12
#   FLECTAR_MACOS_CERTIFICATE_PASSWORD  its password
#   FLECTAR_MACOS_TEAM_ID               the Team ID the certificate must carry
#   FLECTAR_MACOS_NOTARY_KEY_ID         App Store Connect team API key ID
#   FLECTAR_MACOS_NOTARY_ISSUER_ID      its issuer ID
#   FLECTAR_MACOS_NOTARY_KEY_BASE64     its .p8 private key
#
# With FLECTAR_MACOS_THROWAWAY_IDENTITY=1 the certificate may be any identity,
# such as a self-signed one in CI tests. Apple's notary service and Gatekeeper
# reject those, so notarization, stapling and the Gatekeeper checks are
# skipped, and nothing else is.
#
# The script never runs the app it signs.
set -euo pipefail
trap 'printf "macOS signing failed at line %s: %s\n" "$LINENO" "$BASH_COMMAND" >&2' ERR

adhoc_zip="${1:?Usage: sign-macos-release.sh ADHOC_ZIP OUTPUT_DIR ARCHITECTURE}"
output_dir="${2:?Usage: sign-macos-release.sh ADHOC_ZIP OUTPUT_DIR ARCHITECTURE}"
architecture="${3:?Usage: sign-macos-release.sh ADHOC_ZIP OUTPUT_DIR ARCHITECTURE}"
project_dir="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
scripts="$project_dir/scripts"
throwaway="${FLECTAR_MACOS_THROWAWAY_IDENTITY:-}"

if [[ "$throwaway" != 1 ]]; then
  for name in FLECTAR_MACOS_TEAM_ID FLECTAR_MACOS_NOTARY_KEY_ID \
    FLECTAR_MACOS_NOTARY_ISSUER_ID FLECTAR_MACOS_NOTARY_KEY_BASE64; do
    if [[ -z "${!name:-}" ]]; then
      printf '%s is not set.\n' "$name" >&2
      exit 1
    fi
  done
fi

work="$(mktemp -d)"
chmod 700 "$work"
keychain="$work/signing.keychain-db"
cleanup() {
  bash "$scripts/macos-signing-keychain.sh" delete "$keychain" || true
  rm -rf "$work"
}
trap cleanup EXIT

if [[ "$throwaway" == 1 ]]; then
  read -r identity team_id < <(bash "$scripts/macos-signing-keychain.sh" import "$keychain" --throwaway)
  team_id=""
else
  read -r identity team_id < <(bash "$scripts/macos-signing-keychain.sh" import "$keychain")
  if [[ "$team_id" != "$FLECTAR_MACOS_TEAM_ID" ]]; then
    printf 'The certificate belongs to team %s, not %s.\n' "$team_id" "$FLECTAR_MACOS_TEAM_ID" >&2
    exit 1
  fi
fi
if [[ -z "${identity:-}" ]]; then
  printf 'No signing identity was imported.\n' >&2
  exit 1
fi

mkdir "$work/unpacked"
# The ZIP comes from a job that compiled every dependency, and it is unpacked
# here next to this job's keys and scripts. The app holds only files and
# folders, so refuse links and paths out of the folder before ditto runs.
python3 -I "$scripts/check-macos-app-zip.py" "$adhoc_zip"
ditto -x -k "$adhoc_zip" "$work/unpacked"
app="$work/unpacked/Flectar Mail.app"
bash "$scripts/sign-macos-app.sh" "$app" "$identity" "$team_id"
# Nothing here runs the app: it comes from a job that compiled every
# dependency, and this job holds the signing secrets. The macos-release-check
# job runs the PDF test on the signed app, without any secret.

notary_key="$work/notary-key.p8"
notarize() {
  local file="$1" result submission status
  printf 'Submitting %s to the notary service.\n' "$(basename "$file")"
  # notarytool exits nonzero for some failures and zero for an Invalid
  # submission, so the status in its output decides.
  result="$(xcrun notarytool submit "$file" \
    --key "$notary_key" --key-id "$FLECTAR_MACOS_NOTARY_KEY_ID" \
    --issuer "$FLECTAR_MACOS_NOTARY_ISSUER_ID" \
    --wait --timeout 45m --output-format json)" || true
  read -r submission status < <(
    python3 -c 'import json, sys
try:
    data = json.loads(sys.stdin.read())
except ValueError:
    data = {}
print(data.get("id") or "-", data.get("status") or "-")' <<<"$result"
  )
  printf 'Submission %s: %s\n' "$submission" "$status"
  if [[ "$submission" != - ]]; then
    # Apple advises reading the log even after a success, for warnings.
    if xcrun notarytool log "$submission" \
      --key "$notary_key" --key-id "$FLECTAR_MACOS_NOTARY_KEY_ID" \
      --issuer "$FLECTAR_MACOS_NOTARY_ISSUER_ID" "$work/notary-log.json" >/dev/null; then
      python3 -m json.tool "$work/notary-log.json"
    else
      printf 'Could not fetch the notary log for %s.\n' "$submission" >&2
    fi
  fi
  if [[ "$status" != Accepted ]]; then
    printf 'Notarization of %s failed:\n%s\n' "$(basename "$file")" "$result" >&2
    exit 1
  fi
}

if [[ "$throwaway" != 1 ]]; then
  (umask 077 && printf '%s' "$FLECTAR_MACOS_NOTARY_KEY_BASE64" | base64 --decode > "$notary_key")
  # A ZIP can't hold a stapled ticket, so notarize the app in a ZIP of its
  # own, staple the app, and only then build the downloads from it.
  ditto -c -k --keepParent "$app" "$work/notarize.zip"
  notarize "$work/notarize.zip"
  xcrun stapler staple "$app"
  xcrun stapler validate "$app"
fi

mkdir -p "$output_dir"
archive="$output_dir/flectar-mail-macos-$architecture"
rm -f "$archive.zip" "$archive.dmg"
ditto -c -k --sequesterRsrc --keepParent "$app" "$archive.zip"
bash "$scripts/macos-disk-image.sh" "$app" "$archive.dmg"
codesign --force --sign "$identity" --timestamp "$archive.dmg"
codesign --verify --strict --verbose=2 "$archive.dmg"

if [[ "$throwaway" != 1 ]]; then
  notarize "$archive.dmg"
  xcrun stapler staple "$archive.dmg"

  # Check the downloads as people get them: the app from the ZIP and the
  # disk image itself.
  mkdir "$work/check"
  ditto -x -k "$archive.zip" "$work/check"
  checked="$work/check/Flectar Mail.app"
  codesign --verify --deep --strict --verbose=2 "$checked"
  xcrun stapler validate "$checked"
  xcrun stapler validate "$archive.dmg"
  app_assessment="$(spctl --assess --type execute --verbose=4 "$checked" 2>&1)"
  dmg_assessment="$(spctl --assess --type open --context context:primary-signature --verbose=4 "$archive.dmg" 2>&1)"
  printf '%s\n%s\n' "$app_assessment" "$dmg_assessment"
  for assessment in "$app_assessment" "$dmg_assessment"; do
    if [[ "$assessment" != *"accepted"* || "$assessment" != *"source=Notarized Developer ID"* ]]; then
      printf 'Gatekeeper does not accept the download as notarized.\n' >&2
      exit 1
    fi
  done
  printf 'developer-id\n' > "$output_dir/macos-signing.txt"
else
  printf 'throwaway\n' > "$output_dir/macos-signing.txt"
fi
printf 'Built %s.zip and %s.dmg\n' "$archive" "$archive"
