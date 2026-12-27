#!/usr/bin/env bash
# Sign the iOS app archive for the App Store and upload it to App Store
# Connect, from where TestFlight and App Review take it.
#
# Usage: scripts/upload-ios-app-store.sh ARCHIVE_ZIP OUTPUT_DIR BUILD_VERSION
#
# ARCHIVE_ZIP is the unsigned archive that package-ios.sh built for the
# sideloading IPA; the app isn't built again. BUILD_VERSION is the upload's
# CFBundleVersion (scripts/ios-app-store.py build-number). OUTPUT_DIR
# receives the signed IPA as uploaded and app-store-upload.txt.
#
# Environment, from the app-store-release environment (docs/ios-app-store.md):
#   FLECTAR_APP_STORE_CERTIFICATE_BASE64    the Apple Distribution .p12
#   FLECTAR_APP_STORE_CERTIFICATE_PASSWORD  its password
#   FLECTAR_APP_STORE_PROFILE_BASE64        the App Store Connect profile
#   FLECTAR_APP_STORE_API_KEY_ID            team API key ID (Developer role)
#   FLECTAR_APP_STORE_API_ISSUER_ID         its issuer ID
#   FLECTAR_APP_STORE_API_KEY_BASE64        its .p8 private key
#   FLECTAR_APP_STORE_TEAM_ID               the Team ID all of them carry
#   FLECTAR_APP_STORE_INTERNAL_ONLY         "true" keeps the build to internal
#                                           TestFlight testers
#
# The script never runs the app it signs.
set -euo pipefail
trap 'printf "App Store upload failed at line %s: %s\n" "$LINENO" "$BASH_COMMAND" >&2' ERR

usage='Usage: upload-ios-app-store.sh ARCHIVE_ZIP OUTPUT_DIR BUILD_VERSION'
archive_zip="${1:?$usage}"
output_dir="${2:?$usage}"
build_version="${3:?$usage}"
project_dir="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
scripts="$project_dir/scripts"
internal_only="${FLECTAR_APP_STORE_INTERNAL_ONLY:-true}"

for name in FLECTAR_APP_STORE_PROFILE_BASE64 FLECTAR_APP_STORE_API_KEY_ID FLECTAR_APP_STORE_API_ISSUER_ID \
  FLECTAR_APP_STORE_API_KEY_BASE64 FLECTAR_APP_STORE_TEAM_ID; do
  if [[ -z "${!name:-}" ]]; then
    printf '%s is not set.\n' "$name" >&2
    exit 1
  fi
done
if [[ ! "$FLECTAR_APP_STORE_API_KEY_ID" =~ ^[A-Z0-9]{10}$ ]]; then
  printf 'The API key ID should be 10 letters and digits.\n' >&2
  exit 1
fi

work="$(mktemp -d)"
chmod 700 "$work"
keychain="$work/signing.keychain-db"
installed_profiles=()
cleanup() {
  bash "$scripts/macos-signing-keychain.sh" delete "$keychain" || true
  for profile in ${installed_profiles[@]+"${installed_profiles[@]}"}; do
    rm -f "$profile"
  done
  rm -rf "$work"
}
trap cleanup EXIT

read -r identity team_id < <(bash "$scripts/macos-signing-keychain.sh" import "$keychain" --distribution)
if [[ -z "${identity:-}" ]]; then
  printf 'No signing identity was imported.\n' >&2
  exit 1
fi
if [[ "$team_id" != "$FLECTAR_APP_STORE_TEAM_ID" ]]; then
  printf 'The certificate belongs to team %s, not %s.\n' "$team_id" "$FLECTAR_APP_STORE_TEAM_ID" >&2
  exit 1
fi

# The profile, where Xcode looks for profiles. Xcode 16 and later read
# ~/Library/Developer/Xcode/UserData/Provisioning Profiles; earlier ones
# ~/Library/MobileDevice/Provisioning Profiles. Both get it, and lose it when
# the job ends.
profile="$work/app-store.mobileprovision"
(umask 077 && printf '%s' "$FLECTAR_APP_STORE_PROFILE_BASE64" | base64 --decode > "$profile")
security cms -D -i "$profile" > "$work/profile.plist"
profile_uuid="$(plutil -extract UUID raw -o - "$work/profile.plist")"
profile_team="$(plutil -extract TeamIdentifier.0 raw -o - "$work/profile.plist")"
if [[ ! "$profile_uuid" =~ ^[0-9A-Fa-f-]{36}$ || "$profile_team" != "$FLECTAR_APP_STORE_TEAM_ID" ]]; then
  printf 'The profile %s of team %s is not for team %s.\n' "$profile_uuid" "$profile_team" \
    "$FLECTAR_APP_STORE_TEAM_ID" >&2
  exit 1
fi
for folder in "$HOME/Library/Developer/Xcode/UserData/Provisioning Profiles" \
  "$HOME/Library/MobileDevice/Provisioning Profiles"; do
  mkdir -p "$folder"
  cp "$profile" "$folder/$profile_uuid.mobileprovision"
  installed_profiles+=("$folder/$profile_uuid.mobileprovision")
done

# The archive comes from a job that compiled every dependency, and it is
# unpacked here next to this job's keys. It holds only files and folders, so
# refuse links and paths out of the folder before ditto runs.
python3 -I "$scripts/check-macos-app-zip.py" "$archive_zip"
mkdir "$work/unpacked"
ditto -x -k "$archive_zip" "$work/unpacked"
archive="$work/unpacked/FlectarMail.xcarchive"
python3 -I "$scripts/ios-app-store.py" prepare-archive "$archive" --build-version "$build_version"

options=()
if [[ "$internal_only" == true ]]; then
  options+=(--internal-only)
fi
# First a local export, to check what Apple will get.
python3 -I "$scripts/ios-app-store.py" export-options "$work/export.plist" --team "$team_id" \
  --profile "$profile_uuid" --destination export ${options[@]+"${options[@]}"}
xcodebuild -exportArchive -archivePath "$archive" -exportPath "$work/export" \
  -exportOptionsPlist "$work/export.plist"
ipa="$(find "$work/export" -maxdepth 1 -name '*.ipa' -print -quit)"
if [[ -z "$ipa" ]]; then
  printf 'xcodebuild exported no IPA.\n' >&2
  exit 1
fi
mkdir "$work/check"
ditto -x -k "$ipa" "$work/check"
app="$work/check/Payload/FlectarMail.app"
codesign --verify --strict --deep --verbose=2 "$app"
codesign --display --entitlements - --xml "$app" > "$work/entitlements.plist" 2>/dev/null
python3 -I "$scripts/ios-app-store.py" check-app "$app" --team "$team_id" --build-version "$build_version" \
  --entitlements "$work/entitlements.plist" --profile-uuid "$profile_uuid"
for framework in "$app"/Frameworks/*.framework; do
  [[ -e "$framework" ]] || continue
  signature="$(codesign --display --verbose=2 "$framework" 2>&1)"
  if ! grep -qx "TeamIdentifier=$team_id" <<<"$signature"; then
    printf '%s is not signed by team %s.\n' "${framework##*/}" "$team_id" >&2
    exit 1
  fi
done

# Then the same export, uploaded. Xcode validates it with App Store Connect
# first, and sends the dSYMs with it.
key="$work/AuthKey_$FLECTAR_APP_STORE_API_KEY_ID.p8"
(umask 077 && printf '%s' "$FLECTAR_APP_STORE_API_KEY_BASE64" | base64 --decode > "$key")
python3 -I "$scripts/ios-app-store.py" export-options "$work/upload.plist" --team "$team_id" \
  --profile "$profile_uuid" --destination upload ${options[@]+"${options[@]}"}
xcodebuild -exportArchive -archivePath "$archive" -exportPath "$work/upload" \
  -exportOptionsPlist "$work/upload.plist" \
  -authenticationKeyPath "$key" -authenticationKeyID "$FLECTAR_APP_STORE_API_KEY_ID" \
  -authenticationKeyIssuerID "$FLECTAR_APP_STORE_API_ISSUER_ID"

mkdir -p "$output_dir"
cp "$ipa" "$output_dir/flectar-mail-ios-app-store.ipa"
short_version="$(plutil -extract CFBundleShortVersionString raw -o - "$app/Info.plist")"
{
  printf 'Uploaded Flectar Mail %s (%s) to App Store Connect, team %s, profile %s.\n' \
    "$short_version" "$build_version" "$team_id" "$profile_uuid"
  if [[ "$internal_only" == true ]]; then
    printf 'TestFlight: internal testers only.\n'
  else
    printf 'TestFlight: internal testers now; external testers and App Review once added in App Store Connect.\n'
  fi
} | tee "$output_dir/app-store-upload.txt"
