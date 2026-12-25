#!/bin/bash
# Beta 2's app, built for the simulator, put together as Xcode does it and photographed in an iPhone.
set -u
here="$(cd "$(dirname "$0")" && pwd)"; root="$PWD"; out="$root/results"; mkdir -p "$out"
type=$(xcrun simctl list devicetypes | sed -nE 's/.*\((com\.apple\.CoreSimulator\.SimDeviceType\.iPhone-1[78](-Pro)?)\)$/\1/p' | tail -1)
runtime=$(xcrun simctl list runtimes -j | TYPE="$type" python3 -I -c 'import json,os,sys; r=[x for x in json.load(sys.stdin)["runtimes"] if x["isAvailable"] and x["name"].startswith("iOS") and any(d["identifier"]==os.environ["TYPE"] for d in x["supportedDeviceTypes"])]; r.sort(key=lambda x:[int(n) for n in x["version"].split(".")]); print(r[-1]["identifier"] if r else "")')
{ sw_vers; xcodebuild -version; echo "$runtime $type"; } | tee "$out/machine.txt"
device=$(xcrun simctl create photo "$type" "$runtime") || exit 1
xcrun simctl boot "$device" &
curl -fsSL https://github.com/yonaskolb/XcodeGen/releases/download/2.46.0/xcodegen.zip -o "$RUNNER_TEMP/g.zip" || exit 1
echo "4d9e34b62172d645eed6457cac13fc222569974098ef4ee9c3368bedf0196806  $RUNNER_TEMP/g.zip" | shasum -a 256 --check || exit 1
unzip -q "$RUNNER_TEMP/g.zip" -d "$RUNNER_TEMP"; generate="$RUNNER_TEMP/xcodegen/bin/xcodegen"
for part in program look; do tar -C built -xf "built/$part.tar"; done
# Stands in for cargo in platform/ios/build-with-cargo.sh, with the program built before.
sudo mkdir -p /usr/local/bin
sudo tee /usr/local/bin/cargo > /dev/null <<STUB
#!/bin/bash
mkdir -p "\$CARGO_TARGET_DIR/aarch64-apple-ios-sim/debug"
exec cp "$root/built/flectar-mail" "\$CARGO_TARGET_DIR/aarch64-apple-ios-sim/debug/flectar-mail"
STUB
sudo chmod 755 /usr/local/bin/cargo; rm -f ~/.cargo/bin/cargo
version=$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -1)
"$generate" generate --quiet --spec platform/ios/project.yml || exit 1
xcodebuild build -quiet -project platform/ios/FlectarMail.xcodeproj -scheme FlectarMail -configuration Debug \
  -destination "id=$device" -derivedDataPath "$RUNNER_TEMP/app" ENABLE_DEBUG_DYLIB=NO CODE_SIGN_IDENTITY=- \
  MARKETING_VERSION="${version%%-*}" CURRENT_PROJECT_VERSION="$(python3 scripts/android-version-code.py "$version")" 2>&1 | tail -40
app="$RUNNER_TEMP/app/Build/Products/Debug-iphonesimulator/FlectarMail.app"
[ -f "$app/FlectarMail" ] || { echo "no app"; exit 1; }
rm -rf "$app/Frameworks/FlectarMailLook.framework"; cp -R built/FlectarMailLook.framework "$app/Frameworks/"
codesign --force --sign - "$app/Frameworks/FlectarMailLook.framework" && codesign --force --sign - "$app" && codesign --verify --deep --strict "$app" || exit 1
(cd "$here" && "$generate" generate --quiet) || exit 1
xcodebuild build -quiet -project "$here/Seed.xcodeproj" -scheme Seed -destination "id=$device" -derivedDataPath "$RUNNER_TEMP/seed" 2>&1 | tail -20
seed="$RUNNER_TEMP/seed/Build/Products/Debug-iphonesimulator/Seed.app"
xcrun simctl bootstatus "$device" -b | tail -1
cd "$(dirname "$here")" || exit 1
python3 -u phone/photograph_phone.py "$device" "$app" "$seed" pictures "$out" 2>&1 | tee "$out/log.txt"
exit "${PIPESTATUS[0]}"
