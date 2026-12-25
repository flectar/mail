#!/bin/bash
# The entry for plain text in UIKit's edit menu, in five ways.
set -u
[ -n "${DEVELOPER_DIR:-}" ] || unset DEVELOPER_DIR
out="$PWD/out"
newest() {
  type=$(xcrun simctl list devicetypes | sed -nE "s/.*\((com\.apple\.CoreSimulator\.SimDeviceType\.$1)\)\$/\1/p" | tail -1)
  runtime=$(xcrun simctl list runtimes -j | TYPE="$type" python3 -I -c 'import json,os,sys; r=[x for x in json.load(sys.stdin)["runtimes"] if x["isAvailable"] and x["name"].startswith("iOS") and any(d["identifier"]==os.environ["TYPE"] for d in x["supportedDeviceTypes"])]; r.sort(key=lambda x:[int(n) for n in x["version"].split(".")]); print(r[-1]["identifier"] if r else "")')
  [ -n "$type" ] && [ -n "$runtime" ]
}
archive="$RUNNER_TEMP/xcodegen.zip"
curl --fail --location --silent --show-error https://github.com/yonaskolb/XcodeGen/releases/download/2.46.0/xcodegen.zip --output "$archive" || exit 1
echo "4d9e34b62172d645eed6457cac13fc222569974098ef4ee9c3368bedf0196806  $archive" | shasum -a 256 --check || exit 1
unzip -q "$archive" -d "$RUNNER_TEMP"
cd plain && "$RUNNER_TEMP/xcodegen/bin/xcodegen" generate --quiet || exit 1
for wanted in 'normal:iPhone-1[67]'; do
  name="${wanted%%:*}"; mkdir -p "$out/$name"; chmod -R 777 "$out"
  newest "${wanted#*:}" || { echo "no device for $name"; continue; }
  echo "$name: $runtime $type $(uname -m) $(xcodebuild -version | head -1)" | tee "$out/$name/machine.txt"
  device=$(xcrun simctl create "$name" "$type" "$runtime") || continue
  xcrun simctl boot "$device"; xcrun simctl bootstatus "$device" -b | tail -1
  for key in DidShowContinuousPathIntroduction DidShowGestureKeyboardIntroduction UIKeyboardDidShowInternationalInfoIntroduction; do xcrun simctl spawn "$device" defaults write com.apple.keyboard.preferences "$key" -bool true; done
  export TEST_RUNNER_OUT="$out/$name"
  run() { xcodebuild "$@" -quiet -project Own.xcodeproj -scheme Own -destination "id=$device" -derivedDataPath "$RUNNER_TEMP/dd" 2>&1 | tail -30; }
  run build-for-testing; ls "$RUNNER_TEMP"/dd/Build/Products/*.xctestrun || exit 1
  printf 'from another app' | xcrun simctl pbcopy "$device"
  run test-without-building
  xcrun simctl shutdown "$device"; echo "=== $name"; cat "$out/$name/log.txt"
done
