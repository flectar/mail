#!/usr/bin/env bash
# Build the unsigned iOS app and package it as an IPA for sideloading.
# AltStore, SideStore and Sideloadly sign it with the user's own Apple ID.
#
# Usage: scripts/package-ios.sh OUTPUT_DIR [--archive-only | --archive XCARCHIVE] [--look LOOK_DIR]
#
# Builds the app into OUTPUT_DIR/FlectarMail.xcarchive and packages that.
# --look names the folder scripts/build-ios-look.sh left the Apple-style look
# in, which goes into the app for Settings to choose (src/system_look.rs).
#
# Each of the two builds takes hours, so a release runs them as two jobs at
# once: one stops after the archive (--archive-only), the other builds the
# look, and a third packages what they made (--archive with --look).
set -euo pipefail

usage='Usage: package-ios.sh OUTPUT_DIR [--archive-only | --archive XCARCHIVE] [--look LOOK_DIR]'
output_dir="${1:?$usage}"
shift
archive=""
archive_only=0
look_dir=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --archive-only)
      archive_only=1
      shift
      ;;
    --archive)
      archive="${2:?$usage}"
      shift 2
      ;;
    --look)
      look_dir="${2:?$usage}"
      shift 2
      ;;
    *)
      printf '%s\n' "$usage" >&2
      exit 2
      ;;
  esac
done
if [[ "$archive_only" -eq 1 && ( -n "$archive" || -n "$look_dir" ) ]]; then
  printf '%s\n' "$usage" >&2
  exit 2
fi
project_dir="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
[[ -z "${FLECTAR_OUTLOOK_WEB_TRIAL:-}" ]] || { echo "FLECTAR_OUTLOOK_WEB_TRIAL is set. A build for a trial never becomes a package." >&2; exit 1; }
mkdir -p "$output_dir"
output_dir="$(CDPATH='' cd -- "$output_dir" && pwd)"

version="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$project_dir/Cargo.toml" | head -1)"
# CFBundleShortVersionString takes only numbers, so prereleases share it.
# CFBundleVersion follows the Android version sequence (alpha < beta < rc <
# release), which AltStore and SideStore compare to offer updates.
short_version="${version%%-*}"
build_version="$(python3 "$project_dir/scripts/android-version-code.py" "$version")"

if [[ -z "$archive" ]]; then
  xcodegen generate --spec "$project_dir/platform/ios/project.yml"
  archive="$output_dir/FlectarMail.xcarchive"
  rm -rf "$archive"
  xcodebuild \
    -project "$project_dir/platform/ios/FlectarMail.xcodeproj" \
    -scheme FlectarMail \
    -configuration Release \
    -sdk iphoneos \
    -destination 'generic/platform=iOS' \
    -archivePath "$archive" \
    CODE_SIGNING_ALLOWED=NO \
    MARKETING_VERSION="$short_version" \
    CURRENT_PROJECT_VERSION="$build_version" \
    archive
  if [[ "$archive_only" -eq 1 ]]; then
    printf 'Built %s (%s, build %s)\n' "$archive" "$version" "$build_version"
    exit 0
  fi
fi

app="$archive/Products/Applications/FlectarMail.app"
if [[ ! -d "$app" ]]; then
  printf '%s holds no FlectarMail.app\n' "$archive" >&2
  exit 1
fi
if [[ -n "$look_dir" ]]; then
  look="$look_dir/FlectarMailLook.framework"
  if [[ ! -d "$look" || ! -d "$look.dSYM" ]]; then
    printf '%s holds no FlectarMailLook.framework with its dSYM\n' "$look_dir" >&2
    exit 1
  fi
  rm -rf "$app/Frameworks/FlectarMailLook.framework" "$archive/dSYMs/FlectarMailLook.framework.dSYM"
  mkdir -p "$app/Frameworks" "$archive/dSYMs"
  cp -R "$look" "$app/Frameworks/"
  # Beside the app's own, for the crash reports of the App Store.
  cp -R "$look.dSYM" "$archive/dSYMs/"
  python3 "$project_dir/scripts/ios-look-framework.py" check "$app"
fi

# A signature would only be replaced, and entitlements would have to be
# declared in the AltStore source.
for code in "$app" "$app"/Frameworks/*.framework; do
  if codesign --display "$code" 2>/dev/null; then
    printf '%s is signed; the IPA must be unsigned.\n' "$code" >&2
    exit 1
  fi
done
python3 "$project_dir/scripts/check-ios-privacy-manifest.py" "$app"

python3 "$project_dir/scripts/ios-release.py" ipa "$app" "$output_dir/flectar-mail-ios-arm64.ipa" \
  --short-version "$short_version" --build-version "$build_version"
printf 'Built %s (%s, build %s)\n' "$output_dir/flectar-mail-ios-arm64.ipa" "$version" "$build_version"

# The same archive, unsigned, for the App Store job to sign and upload
# (scripts/upload-ios-app-store.sh), so the app is built only once.
ditto -c -k --sequesterRsrc --keepParent "$archive" "$output_dir/flectar-mail-ios-archive.zip"
printf 'Kept %s for the App Store\n' "$output_dir/flectar-mail-ios-archive.zip"
