#!/usr/bin/env bash
# Put the app of a release together for Apple's simulator, for iphone.py:
#
#   scripts/photographs/iphone-app.sh RELEASE BUILT OUT
#
# RELEASE is a checkout of the release's tag. BUILT holds what was compiled from
# it for the simulator of an Apple silicon or an Intel Mac: the program
# `flectar-mail` and, for pictures of the Apple-style look, `FlectarMailLook.framework`.
# OUT gets FlectarMail.app and Helper.app (iphone-helper.swift).
#
# Xcode builds the app as for anybody who runs it in the simulator. Only where
# it would call cargo, a stand-in hands it the program compiled before, since
# that takes hours.
set -euo pipefail

[[ $# -eq 3 ]] || {
  sed -n '4s/^# *//p' "$0" >&2
  exit 2
}
# The stand-in takes cargo's place on the machine.
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted ]] || {
  echo "This replaces the machine's cargo, so it runs only on GitHub's machines" >&2
  exit 1
}
here="$(cd "$(dirname "$0")" && pwd)"
release="$(cd "$1" && pwd)"
built="$(cd "$2" && pwd)"
mkdir -p "$3"
out="$(cd "$3" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

architecture="$(lipo -archs "$built/flectar-mail")"
case "$architecture" in
  arm64) target=aarch64-apple-ios-sim ;;
  x86_64) target=x86_64-apple-ios ;;
  *)
    echo "The program is built for $architecture, not for a simulator" >&2
    exit 1
    ;;
esac

archive="$work/xcodegen.zip"
curl -fsSL https://github.com/yonaskolb/XcodeGen/releases/download/2.46.0/xcodegen.zip --output "$archive"
echo "4d9e34b62172d645eed6457cac13fc222569974098ef4ee9c3368bedf0196806  $archive" | shasum -a 256 --check
unzip -q "$archive" -d "$work"
xcodegen="$work/xcodegen/bin/xcodegen"

# platform/ios/build-with-cargo.sh looks in this folder first.
mkdir -p "$HOME/.cargo/bin"
rm -f "$HOME/.cargo/bin/cargo"
cat > "$HOME/.cargo/bin/cargo" <<STAND_IN
#!/bin/bash
mkdir -p "\$CARGO_TARGET_DIR/$target/debug"
exec cp "$built/flectar-mail" "\$CARGO_TARGET_DIR/$target/debug/flectar-mail"
STAND_IN
chmod 755 "$HOME/.cargo/bin/cargo"

build() { # PROJECT SCHEME [SETTING...]
  local project="$1" scheme="$2"
  shift 2
  xcodebuild build -quiet -project "$project" -scheme "$scheme" -configuration Debug \
    -destination 'generic/platform=iOS Simulator' -derivedDataPath "$work/built-$scheme" \
    ARCHS="$architecture" CODE_SIGN_IDENTITY=- "$@"
  cp -R "$work/built-$scheme/Build/Products/Debug-iphonesimulator/$scheme.app" "$out/"
}

# The version as in scripts/package-ios.sh.
version="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$release/Cargo.toml" | head -1)"
"$xcodegen" generate --quiet --spec "$release/platform/ios/project.yml"
# Without the debug library Xcode would put the program's code in.
build "$release/platform/ios/FlectarMail.xcodeproj" FlectarMail ENABLE_DEBUG_DYLIB=NO \
  MARKETING_VERSION="${version%%-*}" \
  CURRENT_PROJECT_VERSION="$(python3 "$release/scripts/android-version-code.py" "$version")"
app="$out/FlectarMail.app"
rm -rf "$app/Frameworks/FlectarMailLook.framework"
if [[ -d "$built/FlectarMailLook.framework" ]]; then
  cp -R "$built/FlectarMailLook.framework" "$app/Frameworks/"
  codesign --force --sign - "$app/Frameworks/FlectarMailLook.framework"
fi
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"

mkdir "$work/helper"
cp "$here"/iphone-helper.{swift,yml} "$work/helper/"
"$xcodegen" generate --quiet --spec "$work/helper/iphone-helper.yml"
build "$work/helper/Helper.xcodeproj" Helper

for one in FlectarMail Helper; do
  [[ "$(plutil -extract CFBundleIdentifier raw "$out/$one.app/Info.plist")" == com.flectar.mail ]] || {
    echo "$one.app isn't whole" >&2
    exit 1
  }
done
