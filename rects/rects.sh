#!/bin/bash
# Where UIKit's edit menu lands for each target.
set -u
[ -n "${DEVELOPER_DIR:-}" ] || unset DEVELOPER_DIR
here="$(cd "$(dirname "$0")" && pwd)"; out="$PWD/out"; mkdir -p "$out"; chmod 777 "$out"
type=$(xcrun simctl list devicetypes | sed -nE 's/.*\((com\.apple\.CoreSimulator\.SimDeviceType\.iPhone-1[67])\)$/\1/p' | tail -1)
runtime=$(xcrun simctl list runtimes -j | TYPE="$type" python3 -I -c 'import json,os,sys; r=[x for x in json.load(sys.stdin)["runtimes"] if x["isAvailable"] and x["name"].startswith("iOS") and any(d["identifier"]==os.environ["TYPE"] for d in x["supportedDeviceTypes"])]; r.sort(key=lambda x:[int(n) for n in x["version"].split(".")]); print(r[-1]["identifier"] if r else "")')
echo "$runtime $type $(uname -m) $(xcodebuild -version | head -1)" | tee "$out/machine.txt"
app="$RUNNER_TEMP/Rects.app"; mkdir -p "$app"
xcrun --sdk iphonesimulator swiftc -swift-version 5 -parse-as-library -target "$(uname -m)-apple-ios17.4-simulator" "$here/App.swift" -o "$app/rects" || exit 1
cp "$here/Info.plist" "$app/"; codesign --force --sign - "$app" || exit 1
device=$(xcrun simctl create rects "$type" "$runtime") || exit 1
xcrun simctl boot "$device"; xcrun simctl bootstatus "$device" -b | tail -1
xcrun simctl install "$device" "$app" || exit 1
SIMCTL_CHILD_OUT="$out" xcrun simctl launch "$device" test.rects || exit 1
for n in $(seq 1 400); do
  grep -q '^done' "$out/log.txt" 2>/dev/null && break
  [ $((n % 25)) -eq 3 ] && xcrun simctl io "$device" screenshot "$out/at-$n.png" > /dev/null 2>&1
  sleep 2
done
xcrun simctl shutdown "$device"; cat "$out/log.txt"
