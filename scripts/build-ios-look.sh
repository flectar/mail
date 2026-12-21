#!/usr/bin/env bash
# Build the Apple-style look for the iOS app: the app built again in that
# look, as the framework the program loads when Settings chose it
# (src/system_look.rs). scripts/package-ios.sh --look puts it into the app.
#
# Usage: scripts/build-ios-look.sh OUTPUT_DIR [--simulator]
#
# Leaves FlectarMailLook.framework and FlectarMailLook.framework.dSYM in
# OUTPUT_DIR. --simulator builds for the simulator of an Apple silicon Mac,
# to go into a copy of the app that Xcode built for one.
set -euo pipefail

usage='Usage: build-ios-look.sh OUTPUT_DIR [--simulator]'
output_dir="${1:?$usage}"
shift
target=aarch64-apple-ios
simulator=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --simulator)
      target=aarch64-apple-ios-sim
      simulator=--simulator
      shift
      ;;
    *)
      printf '%s\n' "$usage" >&2
      exit 2
      ;;
  esac
done
project_dir="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
mkdir -p "$output_dir"
output_dir="$(CDPATH='' cd -- "$output_dir" && pwd)"
cd "$project_dir"

# The versions scripts/package-ios.sh stamps the app with.
version="$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -1)"
short_version="${version%%-*}"
build_version="$(python3 scripts/android-version-code.py "$version")"

# What the app's own build gets from Xcode and platform/ios/build-with-cargo.sh:
# the iOS version the project is for, and line tables for crash reports.
IPHONEOS_DEPLOYMENT_TARGET="$(python3 scripts/ios-look-framework.py deployment-target)"
export IPHONEOS_DEPLOYMENT_TARGET
export CARGO_PROFILE_RELEASE_DEBUG="${CARGO_PROFILE_RELEASE_DEBUG:-line-tables-only}"
# The release profile strips what it links. Packed, rustc writes the dSYM
# first, from the same link.
export CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=packed

# No crate of its own builds the look: the workspace's checks and tests would
# then build the app in that look too. The library is named by its place in
# the app, not by where this build leaves it.
install_name="$(python3 scripts/ios-look-framework.py install-name)"
cargo rustc --locked --release --target "$target" --lib --crate-type cdylib \
  --no-default-features --features remote-content,ios,look-apple \
  -- -C "link-arg=-Wl,-install_name,$install_name"

library="${CARGO_TARGET_DIR:-target}/$target/release/libflectar_mail.dylib"
framework="$output_dir/FlectarMailLook.framework"
python3 scripts/ios-look-framework.py assemble "$library" "$framework" \
  --short-version "$short_version" --build-version "$build_version" $simulator

# Crash reports find the library's names and lines by the build's UUID, which
# its dSYM must therefore share.
dsym="$framework.dSYM"
rm -rf "$dsym"
cp -RL "$library.dSYM" "$dsym"
built="$(dwarfdump --uuid "$framework/FlectarMailLook" | awk '{print $2}' | sort)"
described="$(dwarfdump --uuid "$dsym" | awk '{print $2}' | sort)"
if [[ -z "$built" || "$built" != "$described" ]]; then
  printf 'The dSYM describes another build than the library (%s, not %s).\n' \
    "${described:-nothing}" "${built:-nothing}" >&2
  exit 1
fi
printf 'Built %s (%s, build %s) for %s\n' "$framework" "$version" "$build_version" "$target"
